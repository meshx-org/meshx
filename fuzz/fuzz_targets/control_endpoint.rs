//! `meshx host --control <endpoint>`: an endpoint that parses is shown back in
//! logs and messages, and parsing what is shown gives the same endpoint.

#![no_main]

use libfuzzer_sys::fuzz_target;
use meshx::host_control::ControlEndpoint;

fuzz_target!(|s: &str| {
    let Ok(endpoint) = s.parse::<ControlEndpoint>() else {
        return;
    };
    let shown = endpoint.to_string();
    assert_eq!(
        shown.parse::<ControlEndpoint>().ok(),
        Some(endpoint),
        "{s:?} is shown as {shown:?}"
    );
});
