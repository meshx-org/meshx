//! Who's signed in on this device (the C++ shell's `identity/accounts.{h,cc}`):
//! their identities and workspaces in `accounts.json`, their tokens in the
//! secret store, never in the file. The same file and items as the C++ shell.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::directory::{Workspace, parse_workspace, workspace_json};
use crate::discovery::{Branding, RouteKind};
use crate::oidc::Tokens;
use crate::secrets::SecretStore;
use crate::web::{number_at, string_at};

const FILE_VERSION: u64 = 1;
const TOKENS_PREFIX: &str = "tokens|";

pub(crate) fn tokens_key(identity: &str) -> String {
    format!("{TOKENS_PREFIX}{identity}")
}

/// Who you are somewhere: an account at one OpenID provider, and the
/// workspaces it gave you. The same email at two providers is two identities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub kind: RouteKind,
    /// The provider's id for you.
    pub subject: String,
    pub email: String,
    pub name: String,
    pub picture: String,
    /// Where, as shown.
    pub host: String,
    pub issuer: String,
    pub client: String,
    pub token_endpoint: String,
    /// A self-hosted server's base URL.
    pub server: String,
    pub secure: bool,
    pub branding: Branding,
    pub workspaces: Vec<Workspace>,
}

impl Identity {
    /// Unique per provider, person and server: `issuer#subject`, and a
    /// self-hosted server's base URL (two servers naming one provider stay two).
    pub fn id(&self) -> String {
        if self.server.is_empty() {
            format!("{}#{}", self.issuer, self.subject)
        } else {
            format!("{}#{}#{}", self.issuer, self.subject, self.server)
        }
    }

    pub fn find_workspace(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|workspace| workspace.id == id)
    }
}

fn identity_json(identity: &Identity) -> Value {
    json!({
        "kind": identity.kind.name(),
        "subject": identity.subject,
        "email": identity.email,
        "name": identity.name,
        "picture": identity.picture,
        "host": identity.host,
        "issuer": identity.issuer,
        "client": identity.client,
        "tokenEndpoint": identity.token_endpoint,
        "server": identity.server,
        "secure": identity.secure,
        "branding": {
            "name": identity.branding.name,
            "logo": identity.branding.logo,
            "color": identity.branding.color,
            "provider": identity.branding.provider,
        },
        "workspaces": identity.workspaces.iter().map(workspace_json).collect::<Vec<_>>(),
    })
}

fn parse_identity(json: &Value) -> Option<Identity> {
    let branding = json.get("branding").cloned().unwrap_or(Value::Null);
    let identity = Identity {
        kind: RouteKind::parse(&string_at(json, "kind")),
        subject: string_at(json, "subject"),
        email: string_at(json, "email"),
        name: string_at(json, "name"),
        picture: string_at(json, "picture"),
        host: string_at(json, "host"),
        issuer: string_at(json, "issuer"),
        client: string_at(json, "client"),
        token_endpoint: string_at(json, "tokenEndpoint"),
        server: string_at(json, "server"),
        secure: json.get("secure").and_then(Value::as_bool).unwrap_or(true),
        branding: Branding {
            name: string_at(&branding, "name"),
            logo: string_at(&branding, "logo"),
            color: string_at(&branding, "color"),
            provider: string_at(&branding, "provider"),
        },
        workspaces: json
            .get("workspaces")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(parse_workspace).collect())
            .unwrap_or_default(),
    };
    (!identity.subject.is_empty() && !identity.issuer.is_empty() && !identity.workspaces.is_empty()).then_some(identity)
}

/// What the secret store keeps for an identity: its tokens, and where they
/// came from and may go back to. Those are kept with the tokens, not taken
/// from the accounts file: a process that can edit the file can't point a
/// refresh (and so the refresh token) at a server of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Secret {
    pub tokens: Tokens,
    pub issuer: String,
    pub client: String,
    pub token_endpoint: String,
}

pub(crate) fn secret_json(issuer: &str, client: &str, token_endpoint: &str, tokens: &Tokens) -> String {
    let expires = tokens.expires.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    json!({
        "access": tokens.access,
        "refresh": tokens.refresh,
        "expires": expires,
        "issuer": issuer,
        "client": client,
        "tokenEndpoint": token_endpoint,
    })
    .to_string()
}

fn read_secret(text: &str) -> Option<Secret> {
    let json: Value = serde_json::from_str(text).ok()?;
    let secret = Secret {
        tokens: Tokens {
            access: string_at(&json, "access"),
            refresh: string_at(&json, "refresh"),
            expires: SystemTime::UNIX_EPOCH
                + Duration::from_secs(number_at(&json, "expires", 0., 1e11).unwrap_or(0.) as u64),
        },
        issuer: string_at(&json, "issuer"),
        client: string_at(&json, "client"),
        token_endpoint: string_at(&json, "tokenEndpoint"),
    };
    let empty = secret.tokens.access.is_empty() && secret.tokens.refresh.is_empty();
    (!empty && !secret.issuer.is_empty()).then_some(secret)
}

/// The identities signed in on this device, their workspaces, and the one
/// that's open. The UI thread's.
pub struct Accounts {
    file: PathBuf,
    secrets: Arc<dyn SecretStore>,
    identities: Vec<Identity>,
    current_identity: String,
    current_workspace: String,
}

impl Accounts {
    pub fn new(file: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            file,
            secrets,
            identities: Vec::new(),
            current_identity: String::new(),
            current_workspace: String::new(),
        }
    }

    /// `accounts.json` in the shell's data folder, as the C++ shell's.
    pub fn default_file() -> PathBuf {
        crate::data_dir().join("accounts.json")
    }

    /// The file this reads and writes.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Reads the file. An identity whose tokens are gone (the store was wiped,
    /// or it's another device's backup) is dropped: it must sign in again.
    pub fn load(&mut self) {
        self.identities.clear();
        self.current_identity.clear();
        self.current_workspace.clear();
        // No file: nothing's touched. (The C++ shell purges then; here a shell
        // run with another data folder mustn't wipe the other's sign-ins.)
        let Ok(text) = std::fs::read_to_string(&self.file) else {
            return;
        };
        let json: Option<Value> = serde_json::from_str(&text).ok();
        let Some(json) = json.filter(|json| json.get("version").and_then(Value::as_u64) == Some(FILE_VERSION)) else {
            log::warn!("identity: {} isn't an accounts file this shell reads; ignored", self.file.display());
            return;
        };
        for item in json.get("identities").and_then(Value::as_array).into_iter().flatten() {
            let Some(mut identity) = parse_identity(item) else {
                continue;
            };
            let Some(secret) = self.secrets.load(&tokens_key(&identity.id())).and_then(|text| read_secret(&text)) else {
                log::info!("identity: {}'s tokens are gone; it signs in again", identity.host);
                continue;
            };
            // Where its tokens go is the secret's word, not the file's.
            if secret.issuer != identity.issuer || secret.client != identity.client {
                log::warn!("identity: {}'s entry doesn't match its tokens; dropped", identity.host);
                continue;
            }
            identity.token_endpoint = secret.token_endpoint;
            self.identities.push(identity);
        }
        if let Some(current) = json.get("current") {
            let (identity, workspace) = (string_at(current, "identity"), string_at(current, "workspace"));
            if self.find(&identity).is_some_and(|who| who.find_workspace(&workspace).is_some()) {
                self.current_identity = identity;
                self.current_workspace = workspace;
            }
        }
        if self.current_identity.is_empty()
            && let Some(first) = self.identities.first()
        {
            self.current_identity = first.id();
            self.current_workspace = first.workspaces[0].id.clone();
        }
        self.purge_orphans();
    }

    /// Tokens no identity here owns (dropped, or left by an uninstall) are
    /// live credentials for no one: gone.
    fn purge_orphans(&self) {
        for key in self.secrets.keys() {
            if let Some(id) = key.strip_prefix(TOKENS_PREFIX)
                && self.find(id).is_none()
            {
                self.secrets.delete(&key);
            }
        }
    }

    pub fn identities(&self) -> &[Identity] {
        &self.identities
    }

    pub fn find(&self, identity: &str) -> Option<&Identity> {
        self.identities.iter().find(|one| one.id() == identity)
    }

    /// The open workspace's identity; none when there's none (signed out).
    pub fn current_identity(&self) -> Option<&Identity> {
        self.find(&self.current_identity)
    }

    pub fn current_workspace(&self) -> Option<&Workspace> {
        self.current_identity()?.find_workspace(&self.current_workspace)
    }

    /// Signed in: `identity` (replacing the one with its id, if it's here
    /// again), with `tokens`; opens its `workspace`. False if the secret store
    /// wouldn't keep the tokens (then nothing's added).
    pub fn add(&mut self, identity: Identity, tokens: &Tokens, workspace: &str) -> bool {
        if identity.workspaces.is_empty() {
            return false;
        }
        let id = identity.id();
        let secret = secret_json(&identity.issuer, &identity.client, &identity.token_endpoint, tokens);
        if !self.secrets.save(&tokens_key(&id), &secret) {
            return false; // (not kept: it'd be gone at the next launch)
        }
        match self.identities.iter_mut().find(|one| one.id() == id) {
            Some(one) => *one = identity,
            None => self.identities.push(identity),
        }
        let added = self.find(&id).expect("just added");
        self.current_workspace = match added.find_workspace(workspace) {
            Some(_) => workspace.into(),
            None => added.workspaces[0].id.clone(),
        };
        self.current_identity = id;
        self.save();
        true
    }

    /// Opens `identity`'s `workspace`. False if there's no such.
    pub fn choose(&mut self, identity: &str, workspace: &str) -> bool {
        if !self.find(identity).is_some_and(|who| who.find_workspace(workspace).is_some()) {
            return false;
        }
        self.current_identity = identity.into();
        self.current_workspace = workspace.into();
        self.save();
        true
    }

    /// `identity`'s workspaces as its directory has them now. The open one
    /// stays open while it's there; gone, the identity's first opens. An empty
    /// list changes nothing. Whether anything changed.
    pub fn refresh(&mut self, identity: &str, workspaces: Vec<Workspace>) -> bool {
        let Some(who) = self.identities.iter_mut().find(|one| one.id() == identity) else {
            return false;
        };
        if workspaces.is_empty() || who.workspaces == workspaces {
            return false;
        }
        who.workspaces = workspaces;
        if self.current_identity == identity && who.find_workspace(&self.current_workspace).is_none() {
            self.current_workspace = who.workspaces[0].id.clone();
        }
        self.save();
        true
    }

    /// Forgets `identity`: its tokens, its workspaces. Another's opens, if any.
    pub fn sign_out(&mut self, identity: &str) {
        self.secrets.delete(&tokens_key(identity));
        self.identities.retain(|one| one.id() != identity);
        if self.current_identity == identity {
            self.current_identity.clear();
            self.current_workspace.clear();
            if let Some(first) = self.identities.first() {
                self.current_identity = first.id();
                self.current_workspace = first.workspaces[0].id.clone();
            }
        }
        self.save();
    }

    pub fn load_tokens(&self, identity: &str) -> Option<Tokens> {
        let who = self.find(identity)?;
        let secret = read_secret(&self.secrets.load(&tokens_key(identity))?)?;
        (secret.issuer == who.issuer).then_some(secret.tokens)
    }

    pub fn save_tokens(&self, identity: &str, tokens: &Tokens) {
        if let Some(who) = self.find(identity) {
            self.secrets
                .save(&tokens_key(identity), &secret_json(&who.issuer, &who.client, &who.token_endpoint, tokens));
        }
    }

    fn save(&self) {
        let text = json!({
            "version": FILE_VERSION,
            "current": {"identity": self.current_identity, "workspace": self.current_workspace},
            "identities": self.identities.iter().map(identity_json).collect::<Vec<_>>(),
        })
        .to_string();
        if let Err(error) = write_private(&self.file, &text) {
            log::warn!("identity: couldn't save {}: {error}", self.file.display());
        }
    }
}

/// Yours alone, whole or not at all: written beside it, owner-only, then
/// moved over it, in an owner-only folder.
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let next = file.with_extension("json.next");
    std::fs::write(&next, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(next, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecrets;

    fn workspace(id: &str) -> Workspace {
        Workspace {
            id: id.into(),
            name: id.to_uppercase(),
            apps: vec!["mail".into()],
            ..Default::default()
        }
    }

    fn identity(subject: &str, workspaces: &[&str]) -> Identity {
        Identity {
            subject: subject.into(),
            issuer: "https://id.x".into(),
            client: "meshx-shell".into(),
            token_endpoint: "https://id.x/token".into(),
            host: "id.x".into(),
            secure: true,
            workspaces: workspaces.iter().map(|id| workspace(id)).collect(),
            ..Default::default()
        }
    }

    fn tokens(access: &str) -> Tokens {
        Tokens {
            access: access.into(),
            refresh: "r".into(),
            expires: SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000),
        }
    }

    #[test]
    fn signed_in_survives_a_restart_and_signing_out_forgets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("meshx/accounts.json");
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
        let mut accounts = Accounts::new(file.clone(), secrets.clone());
        accounts.load();
        assert!(accounts.current_identity().is_none());
        assert!(accounts.add(identity("1", &["acme", "design"]), &tokens("a1"), "design"));
        assert!(accounts.add(identity("2", &["lab"]), &tokens("a2"), ""));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("a1"), "no token in the file");

        let mut again = Accounts::new(file, secrets.clone());
        again.load();
        assert_eq!(again.identities().len(), 2);
        assert_eq!(again.current_workspace().unwrap().id, "lab");
        let first = again.identities()[0].id();
        assert!(again.choose(&first, "design"));
        assert_eq!(again.load_tokens(&first).unwrap().access, "a1");

        again.sign_out(&first);
        assert_eq!(again.current_workspace().unwrap().id, "lab");
        assert!(secrets.load(&tokens_key(&first)).is_none());
    }

    #[test]
    fn the_file_cannot_point_tokens_elsewhere_and_orphans_go() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("accounts.json");
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
        let mut accounts = Accounts::new(file.clone(), secrets.clone());
        accounts.add(identity("1", &["acme"]), &tokens("a1"), "acme");
        secrets.save("tokens|nobody", "{}");
        // Someone edits the file's token endpoint: the secret's word stands.
        let edited = std::fs::read_to_string(&file).unwrap().replace("https://id.x/token", "https://evil/token");
        std::fs::write(&file, edited).unwrap();
        let mut again = Accounts::new(file, secrets.clone());
        again.load();
        assert_eq!(again.identities()[0].token_endpoint, "https://id.x/token");
        assert!(secrets.load("tokens|nobody").is_none());
    }
}
