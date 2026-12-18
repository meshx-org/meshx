//! What the shell holds for apps (the C++ shell's `AppContent`): files and
//! bytes that came in from outside an app (a drop from another application),
//! each granted to one app as a token it names it by. The app reaches it
//! through `meshx:data/handles` (`open`, `describe`, `read`); another app's
//! token, or one the grant doesn't allow, is `not-granted`.
//!
//! A token is `h` and 128 random bits in hex. Grants last as long as the
//! shell runs.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::content::{Access, FOLDER_TYPE};

/// What a grant names.
#[derive(Clone, Debug)]
pub enum Source {
    /// A file, or a folder, where it is.
    File { path: PathBuf, folder: bool },
    /// Bytes the shell keeps: what was dropped that isn't a file or text.
    Bytes { name: String, media_type: String, bytes: Arc<[u8]>, modified: SystemTime },
}

/// What `open` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub token: String,
    pub uri: String,
    /// A folder: rows, not one thing.
    pub collection: bool,
    pub access: Access,
}

/// What `describe` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct About {
    pub name: String,
    pub media_type: String,
    pub size: u64,
    /// A UTCDate (`2026-09-09T10:00:00Z`).
    pub modified: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NotGranted,
    NotFound,
    TooLarge,
    Failed(String),
}

struct Grant {
    /// The app it's granted to (its settings scope, `app:<name>`).
    app: String,
    source: Source,
    access: Access,
}

/// The most read at once.
const MOST_READ: u32 = 16 << 20;

#[derive(Default)]
pub struct Grants {
    by_token: Mutex<HashMap<String, Grant>>,
}

static SHARED: LazyLock<Grants> = LazyLock::new(Grants::default);

/// The shell's grants.
pub fn shared() -> &'static Grants {
    &SHARED
}

fn token() -> String {
    let random = std::collections::hash_map::RandomState::new();
    let mut a = random.build_hasher();
    a.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut b = random.build_hasher();
    b.write_u64(a.finish());
    format!("h{:016x}{:016x}", a.finish(), b.finish())
}

/// The media type a file is, by its extension (`application/octet-stream` when
/// it says none).
pub fn media_type_of(path: &Path) -> String {
    mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream").to_string()
}

/// What bytes of `media_type` are called, having no name (`NameFor`): `image.png`.
pub fn name_for(media_type: &str) -> String {
    let base = media_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let kind = base
        .split_once('/')
        .map(|(kind, _)| kind)
        .filter(|kind| matches!(*kind, "image" | "audio" | "video" | "text"))
        .unwrap_or("data");
    let sub = base.split_once('/').map_or("", |(_, sub)| sub);
    let sub = sub.split('+').next().unwrap_or_default();
    let sub = sub.strip_prefix("x-").unwrap_or(sub);
    let sub = sub.rsplit('.').next().unwrap_or_default();
    // Of the type's extensions (alphabetical), the one named for it, else the
    // usual one; a type with none, what its subtype ends with.
    let extension = match mime_guess::get_mime_extensions_str(&base) {
        Some(known) => [sub, "txt", "jpg", "bin"]
            .into_iter()
            .find(|want| known.contains(want))
            .or(known.first().copied())
            .unwrap_or("bin"),
        None if sub.is_empty() => "bin",
        None => sub,
    };
    format!("{kind}.{extension}")
}

fn utc(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl Grants {
    /// Grants `source` to `app` (its settings scope), as `access` allows: the token.
    pub fn grant(&self, app: &str, source: Source, access: Access) -> String {
        let token = token();
        self.by_token.lock().insert(token.clone(), Grant { app: app.to_string(), source, access });
        token
    }

    /// The file a token names, whoever it's granted to (a drag out of the
    /// shell carries it as the file).
    pub fn file_of(&self, token: &str) -> Option<(PathBuf, bool)> {
        match &self.by_token.lock().get(token)?.source {
            Source::File { path, folder } => Some((path.clone(), *folder)),
            Source::Bytes { .. } => None,
        }
    }

    fn with<T>(&self, app: &str, token: &str, f: impl FnOnce(&Grant) -> Result<T, Problem>) -> Result<T, Problem> {
        let grants = self.by_token.lock();
        let grant = grants.get(token).filter(|g| g.app == app).ok_or(Problem::NotGranted)?;
        f(grant)
    }

    pub fn open(&self, app: &str, token: &str) -> Result<Opened, Problem> {
        self.with(app, token, |grant| {
            Ok(Opened {
                token: token.to_string(),
                uri: format!("content://device/{token}"),
                collection: matches!(grant.source, Source::File { folder: true, .. }),
                access: grant.access,
            })
        })
    }

    pub fn describe(&self, app: &str, token: &str) -> Result<About, Problem> {
        let source = self.with(app, token, |grant| Ok(grant.source.clone()))?;
        match source {
            Source::File { path, folder } => {
                let meta = std::fs::metadata(&path).map_err(|_| Problem::NotFound)?;
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let nanos = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
                Ok(About {
                    name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    media_type: if folder { FOLDER_TYPE.into() } else { media_type_of(&path) },
                    size: if folder { 0 } else { meta.len() },
                    modified: utc(modified),
                    version: format!("{}-{nanos}", meta.len()),
                })
            }
            Source::Bytes { name, media_type, bytes, modified } => Ok(About {
                name,
                media_type,
                size: bytes.len() as u64,
                modified: utc(modified),
                version: format!("{}", bytes.len()),
            }),
        }
    }

    pub fn read(&self, app: &str, token: &str, offset: u64, length: u32) -> Result<Vec<u8>, Problem> {
        let source = self.with(app, token, |grant| {
            if grant.access < Access::Read {
                return Err(Problem::NotGranted);
            }
            Ok(grant.source.clone())
        })?;
        if length > MOST_READ {
            return Err(Problem::TooLarge);
        }
        match source {
            Source::File { folder: true, .. } => Err(Problem::Failed("a folder has no content".into())),
            Source::File { path, .. } => {
                let mut file = std::fs::File::open(&path).map_err(|_| Problem::NotFound)?;
                file.seek(SeekFrom::Start(offset)).map_err(|e| Problem::Failed(e.to_string()))?;
                let mut out = Vec::with_capacity(length as usize);
                file.take(u64::from(length)).read_to_end(&mut out).map_err(|e| Problem::Failed(e.to_string()))?;
                Ok(out)
            }
            Source::Bytes { bytes, .. } => {
                let start = (offset as usize).min(bytes.len());
                let end = start.saturating_add(length as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_reaches_only_the_app_it_was_granted_to() {
        let grants = Grants::default();
        let bytes: Arc<[u8]> = Arc::from(&b"hello world"[..]);
        let source = Source::Bytes {
            name: "data.bin".into(),
            media_type: "application/octet-stream".into(),
            bytes,
            modified: SystemTime::UNIX_EPOCH,
        };
        let token = grants.grant("app:a", source, Access::Read);
        assert!(token.starts_with('h') && token.len() == 33);
        assert_eq!(grants.read("app:a", &token, 6, 100).unwrap(), b"world");
        assert_eq!(grants.read("app:b", &token, 0, 5), Err(Problem::NotGranted));
        assert_eq!(grants.describe("app:a", &token).unwrap().size, 11);
        assert_eq!(grants.open("app:a", &token).unwrap().uri, format!("content://device/{token}"));
    }

    #[test]
    fn a_grant_short_of_read_isnt_read() {
        let grants = Grants::default();
        let token = grants.grant("app:a", Source::File { path: "/etc/hostname".into(), folder: false }, Access::Send);
        assert_eq!(grants.read("app:a", &token, 0, 1), Err(Problem::NotGranted));
    }

    #[test]
    fn bytes_are_named_for_their_type() {
        assert_eq!(name_for("image/png"), "image.png");
        assert_eq!(name_for("image/svg+xml"), "image.svg");
        assert_eq!(name_for("application/x-parcel"), "data.parcel");
        assert_eq!(name_for("text/plain;charset=utf-8"), "text.txt");
        assert_eq!(name_for("application/octet-stream"), "data.bin");
        assert_eq!(media_type_of(Path::new("/x/notes.md")), "text/markdown");
        assert_eq!(media_type_of(Path::new("/x/a.PNG")), "image/png");
        assert_eq!(media_type_of(Path::new("/x/blob")), "application/octet-stream");
    }
}
