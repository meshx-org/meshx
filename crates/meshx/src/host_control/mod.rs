//! `meshx host`'s control plane, laid out the way Cloud Hypervisor lays out
//! its API:
//!
//! ```text
//!  vsock:<port>       ─┐
//!  unix:<path>        ─┤
//!  listen:<path>      ─┼─ transport ──► CommandBus ──► ControlCore ──► Host
//!  pipe:<name>        ─┤   (framing)     (mpsc +        (the only
//!  listen-pipe:<name> ─┤                  oneshot)       host owner)
//!  in-process         ─┘
//! ```
//!
//! - [`envelope`]: `ControlRequest`/`ControlResponse`, wrapping wash-runtime's
//!   own `wasmcloud.runtime.v2` messages.
//! - [`framing`]: u32 big-endian length-delimited protobuf frames.
//! - [`transport`]: where requests come from; frames them onto the bus.
//! - [`bus`]: the one channel every transport sends into.
//! - [`core`]: drains the bus and carries requests out against the host,
//!   translating them the way wash-runtime's washlet does.
//! - [`identity`]: workload identity grants and lease renewal.
//! - [`link`]: requests the host makes of its controller, on the same
//!   connections; [`issuer`] uses it to have workload credentials issued.

pub mod bus;
pub mod core;
pub mod envelope;
pub mod framing;
pub mod identity;
pub mod issuer;
pub mod link;
pub mod transport;

pub use bus::{CommandBus, CommandReceiver};
pub use core::ControlCore;
pub use envelope::{ControlRequest, ControlResponse};
pub use issuer::ControllerIssuer;
pub use link::ControllerLink;
pub use transport::ControlEndpoint;
