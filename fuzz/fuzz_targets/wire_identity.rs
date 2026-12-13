//! A workload identity from the controller, turned into the grant the host
//! enforces: lease expiry, mTLS destinations, SPIFFE IDs, audiences and hosts.
//!
//! The first input byte is the namespace's length; the namespace follows, and
//! the rest is the identity's protobuf encoding.

#![no_main]

use libfuzzer_sys::fuzz_target;
use meshx::host_control::identity::grant_from_wire;
use prost::Message;

fuzz_target!(|data: &[u8]| {
    let Some((&len, rest)) = data.split_first() else {
        return;
    };
    let (namespace, identity) = rest.split_at(usize::from(len).min(rest.len()));
    let Ok(namespace) = std::str::from_utf8(namespace) else {
        return;
    };
    if let Some(identity) = decode_arg(grant_from_wire, identity) {
        // Refusing a malformed identity is fine; panicking is not.
        let _ = grant_from_wire(namespace, identity);
    }
});

/// Decodes the message `f` takes as its second argument. This keeps the
/// target from naming wash-runtime's type, which would pin wash-runtime's
/// version here a second time.
fn decode_arg<M: Message + Default, R>(_f: fn(&str, M) -> R, bytes: &[u8]) -> Option<M> {
    M::decode(bytes).ok()
}
