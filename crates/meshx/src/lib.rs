#![doc = include_str!("../../../README.md")]

/// The current version of the meshx package, set at build time
pub const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Command line interface implementations for meshx
pub mod cli;
/// Configuration management for meshx
pub mod config;
/// The host `meshx dev` runs workloads on, with its local plugins
pub(crate) mod dev_host;
/// The HTTP router `meshx dev` serves workloads through
pub(crate) mod dev_router;
/// Workload secrets sent by placeholder in `meshx dev`
pub(crate) mod dev_secrets;
/// Development utilities for meshx
pub(crate) mod dev_utils;
/// `meshx host`'s control channel: transports, envelope and control core.
/// Unix only: it talks over Unix sockets and vsock.
#[cfg(unix)]
pub mod host_control;
/// Read the WIT a component imports and exports
pub mod inspect;
/// Create new meshx projects
pub mod new;
/// Types for meshx
pub(crate) mod types;
/// Manage WebAssembly Interface Types (WIT) for meshx components
pub(crate) mod wit;
