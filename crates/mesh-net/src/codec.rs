//! Length-prefixed protobuf framing for every `/mesh/*` request-response
//! protocol (§6.2): an unsigned LEB128 length, then the message. Frames over
//! [`MAX_FRAME`] are refused before any allocation.

use std::io;
use std::marker::PhantomData;

use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p::StreamProtocol;
use libp2p::request_response::Codec;
use mesh_proto::{MAX_FRAME, Message};

/// Read one frame.
pub async fn read_frame<T: AsyncRead + Unpin>(io: &mut T, max: usize) -> io::Result<Vec<u8>> {
    let mut len: u64 = 0;
    for i in 0..10 {
        let mut b = [0u8; 1];
        io.read_exact(&mut b).await?;
        len |= u64::from(b[0] & 0x7f) << (7 * i);
        if b[0] & 0x80 == 0 {
            if len > max as u64 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
            }
            let mut buf = vec![0u8; len as usize];
            io.read_exact(&mut buf).await?;
            return Ok(buf);
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "length prefix too long"))
}

/// Append a frame's length prefix to `out`.
pub(crate) fn push_len(out: &mut Vec<u8>, len: usize) {
    let mut n = len as u64;
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            return out.push(byte);
        }
        out.push(byte | 0x80);
    }
}

/// Write one frame and close the write half.
pub async fn write_frame<T: AsyncWrite + Unpin>(io: &mut T, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    let mut prefix = Vec::with_capacity(5);
    push_len(&mut prefix, data.len());
    io.write_all(&prefix).await?;
    io.write_all(data).await?;
    io.close().await
}

fn decode<M: Message + Default>(bytes: &[u8]) -> io::Result<M> {
    M::decode(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// A request-response codec for a pair of protobuf messages.
pub struct ProtoCodec<Req, Resp>(PhantomData<fn() -> (Req, Resp)>);

impl<Req, Resp> Default for ProtoCodec<Req, Resp> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<Req, Resp> Clone for ProtoCodec<Req, Resp> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<Req, Resp> Codec for ProtoCodec<Req, Resp>
where
    Req: Message + Default + Send + 'static,
    Resp: Message + Default + Send + 'static,
{
    type Protocol = StreamProtocol;
    type Request = Req;
    type Response = Resp;

    async fn read_request<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Req>
    where
        T: AsyncRead + Unpin + Send,
    {
        decode(&read_frame(io, MAX_FRAME).await?)
    }

    async fn read_response<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Resp>
    where
        T: AsyncRead + Unpin + Send,
    {
        decode(&read_frame(io, MAX_FRAME).await?)
    }

    async fn write_request<T>(&mut self, _: &StreamProtocol, io: &mut T, req: Req) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &req.encode_to_vec()).await
    }

    async fn write_response<T>(&mut self, _: &StreamProtocol, io: &mut T, res: Resp) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &res.encode_to_vec()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::io::Cursor;

    fn frame(data: &[u8]) -> Vec<u8> {
        let mut c = Cursor::new(Vec::new());
        futures::executor::block_on(write_frame(&mut c, data)).unwrap();
        c.into_inner()
    }

    #[test]
    fn round_trips_across_length_boundaries() {
        for n in [0usize, 1, 127, 128, 300, 16_384, MAX_FRAME] {
            let data = vec![0xab; n];
            let bytes = frame(&data);
            let got = futures::executor::block_on(read_frame(&mut Cursor::new(bytes), MAX_FRAME)).unwrap();
            assert_eq!(got.len(), n);
        }
    }

    #[test]
    fn oversized_and_truncated_frames_fail() {
        let bytes = frame(&[1; 200]);
        assert!(futures::executor::block_on(read_frame(&mut Cursor::new(bytes.clone()), 100)).is_err());
        assert!(futures::executor::block_on(read_frame(&mut Cursor::new(bytes[..50].to_vec()), MAX_FRAME)).is_err());
        let endless = vec![0xff; 11];
        assert!(futures::executor::block_on(read_frame(&mut Cursor::new(endless), MAX_FRAME)).is_err());
        let mut c = Cursor::new(Vec::new());
        assert!(futures::executor::block_on(write_frame(&mut c, &vec![0; MAX_FRAME + 1])).is_err());
    }
}
