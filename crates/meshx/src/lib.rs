#![doc = include_str!("../../../README.md")]

/// The current version of the meshx package, set at build time
pub const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Command line interface implementations for meshx
pub mod cli;
pub mod config;
pub(crate) mod dev_host;
pub(crate) mod dev_router;
pub(crate) mod dev_secrets;
/// Development utilities for meshx
pub(crate) mod dev_utils;
pub mod host_control;
pub mod inspect;
pub mod new;
/// Types for meshx
pub(crate) mod types;
pub(crate) mod wit;
