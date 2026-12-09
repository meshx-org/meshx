//! Length-delimited protobuf framing for the control channel: a u32
//! big-endian length, then one prost-encoded message.

use std::marker::PhantomData;

use futures::{SinkExt as _, StreamExt as _};
use prost::Message;
use prost::bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

/// A control message is small; this bounds what a bad or hostile length
/// prefix can make the reader allocate.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Built in one place so both ends stay byte-identical.
fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(MAX_FRAME_BYTES)
        .new_codec()
}

/// Reads one `M` per frame.
pub struct MsgReader<R, M> {
    inner: FramedRead<R, LengthDelimitedCodec>,
    _marker: PhantomData<fn() -> M>,
}

impl<R: AsyncRead + Unpin, M: Message + Default> MsgReader<R, M> {
    pub fn new(reader: R) -> Self {
        Self {
            inner: FramedRead::new(reader, codec()),
            _marker: PhantomData,
        }
    }

    /// The next message, or `None` when the peer closed at a frame boundary.
    /// Cancel-safe: a partial frame stays buffered for the next call.
    pub async fn read(&mut self) -> std::io::Result<Option<M>> {
        match self.inner.next().await {
            Some(Ok(frame)) => M::decode(frame)
                .map(Some)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    }
}

/// Writes one message per frame.
pub struct MsgWriter<W> {
    inner: FramedWrite<W, LengthDelimitedCodec>,
}

impl<W: AsyncWrite + Unpin> MsgWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            inner: FramedWrite::new(writer, codec()),
        }
    }

    /// Encode `msg` as one frame and flush it.
    pub async fn write<M: Message>(&mut self, msg: &M) -> std::io::Result<()> {
        let mut buf = BytesMut::with_capacity(msg.encoded_len());
        msg.encode(&mut buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        self.inner.send(buf.freeze()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, PartialEq, prost::Message)]
    struct Ping {
        #[prost(string, tag = "1")]
        id: String,
    }

    fn ping(id: &str) -> Ping {
        Ping { id: id.to_owned() }
    }

    #[tokio::test]
    async fn frames_round_trip_then_eof() {
        let mut buf = Vec::new();
        {
            let mut writer = MsgWriter::new(&mut buf);
            writer.write(&ping("one")).await.unwrap();
            writer.write(&ping("")).await.unwrap();
        }
        let mut reader: MsgReader<_, Ping> = MsgReader::new(std::io::Cursor::new(buf));
        assert_eq!(reader.read().await.unwrap(), Some(ping("one")));
        assert_eq!(reader.read().await.unwrap(), Some(ping("")));
        assert_eq!(reader.read().await.unwrap(), None);
    }

    #[tokio::test]
    async fn length_prefix_is_u32_big_endian() {
        let mut buf = Vec::new();
        MsgWriter::new(&mut buf).write(&ping("ab")).await.unwrap();
        // field 1, wire type 2, length 2, "ab"
        assert_eq!(buf, [0, 0, 0, 4, 0x0a, 2, b'a', b'b']);
    }

    #[tokio::test]
    async fn truncated_or_oversized_frames_are_errors_not_panics() {
        let truncated = vec![0u8, 0, 0, 8, 1, 2, 3];
        let mut reader: MsgReader<_, Ping> = MsgReader::new(std::io::Cursor::new(truncated));
        assert!(matches!(reader.read().await, Err(_) | Ok(None)));

        let oversized = vec![0xff, 0xff, 0xff, 0xff];
        let mut reader: MsgReader<_, Ping> = MsgReader::new(std::io::Cursor::new(oversized));
        assert!(reader.read().await.is_err());
    }
}
