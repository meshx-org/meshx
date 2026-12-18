//! Signing in to MeshX workspaces: the C++ shell's `identity/` (docs/sign-in.md),
//! without UI.
//!
//! - [`discovery`]: where an email or a server's address signs in.
//! - [`oidc`]: OpenID Connect's authorization code with PKCE, as a public
//!   client; refreshing; a scanned code; revoking.
//! - [`loopback`]: where the browser comes back to (RFC 8252 §7.3), as
//!   Linux and Windows have no browser sheet.
//! - [`directory`]: the workspaces signing in gave you, their apps' APIs and
//!   grants.
//! - [`accounts`]: who's signed in on this device (`accounts.json`) and their
//!   tokens (the [`secrets`] store).
//! - [`credentials`]: the open workspace's token, refreshed, for the apps'
//!   `session` endpoints.
//!
//! The formats are the C++ shell's, so both shells read the same accounts file
//! and the same secret store items.

pub mod accounts;
pub mod credentials;
pub mod directory;
pub mod discovery;
pub mod loopback;
pub mod oidc;
pub mod secrets;
pub mod web;

pub use accounts::{Accounts, Identity};
pub use credentials::{AccountCredentials, Session};
pub use directory::{Auth, Directory, EndpointDefinition, EndpointGrant, Workspace};
pub use discovery::{Branding, Discovery, Origins, RouteKind, SignInRoute};
pub use oidc::{Claims, OidcClient, PendingSignIn, ProviderMetadata, Tokens};
pub use secrets::SecretStore;
pub use web::{Failure, FailureKind, Http, Result};

/// Whether this is a shipped build (the `production` feature): no development
/// setting is read, and plain http goes to this machine only.
pub const fn production_build() -> bool {
    cfg!(feature = "production")
}

/// A development setting from the environment; never in a production build,
/// where anything that could redirect the shell is ignored.
pub fn dev_setting(name: &str) -> Option<String> {
    if production_build() {
        return None;
    }
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Where the shell keeps its own files: `$XDG_DATA_HOME/meshx`
/// (`~/.local/share/meshx`), as the C++ shell's `base::DataDir()`.
pub fn data_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("meshx")
}
