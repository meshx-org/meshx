//! The control channel as the host reads it: length-prefixed protobuf
//! `ControlRequest`s from a controller.
//!
//! Every byte comes from the peer, so reading must end in a request, an error
//! or a clean close, never a panic or an oversized allocation. Each request the
//! host accepts must also survive a round trip: re-encoded and decoded again,
//! it is the same request.

#![no_main]

use futures::executor::block_on;
use libfuzzer_sys::fuzz_target;
use meshx::host_control::ControlRequest;
use meshx::host_control::framing::MsgReader;
use prost::Message;

fuzz_target!(|data: &[u8]| {
    let mut reader: MsgReader<&[u8], ControlRequest> = MsgReader::new(data);
    while let Ok(Some(request)) = block_on(reader.read()) {
        let again = ControlRequest::decode(request.encode_to_vec().as_slice())
            .expect("a request the host decoded re-encodes and decodes");
        assert_eq!(again, request);
    }
});
