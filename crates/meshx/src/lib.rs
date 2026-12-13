#![doc = include_str!("../README.md")]

/// The current version of the meshx package, set at build time
pub const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Command line interface implementations for meshx
pub mod cli;
pub mod config;
pub(crate) mod dev_catalog;
pub(crate) mod dev_files;
pub(crate) mod dev_host;
pub(crate) mod dev_render;
pub(crate) mod dev_router;
pub(crate) mod dev_secrets;
/// Development utilities for meshx
pub(crate) mod dev_utils;
pub mod driver;
pub mod host_control;
pub mod inspect;
pub mod manifest;
pub mod new;
pub mod overrides;
pub mod render;
pub(crate) mod wit;
