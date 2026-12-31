//! Split a connection into independent read and write halves for duplex IPC.
//! Finish each frame on its half, or close the connection on cancellation.
use crate::{IpcFrame, checked_len, decode_body, encode_frame};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(unix)]
pub use crate::unix::{AsyncListener as Listener, connect_async as connect};
#[cfg(windows)]
pub use crate::windows::{Listener, connect_async as connect};

pub async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<IpcFrame> {
    let mut body = vec![0; checked_len(stream.read_u32_le().await? as usize)?];
    stream.read_exact(&mut body).await?;
    decode_body(&body)
}

pub async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &IpcFrame,
) -> io::Result<()> {
    stream.write_all(&encode_frame(frame)?).await
}

pub use tokio;

pub async fn request(
    root: &std::path::Path,
    request: crate::IpcRequest,
) -> io::Result<crate::IpcResponse> {
    let mut stream = connect(&crate::endpoint(root)).await?;
    write_frame(&mut stream, &IpcFrame::Request(request)).await?;
    match read_frame(&mut stream).await? {
        IpcFrame::Response(crate::IpcResponse::Error(message)) => Err(io::Error::other(message)),
        IpcFrame::Response(response) => Ok(response),
        _ => Err(crate::invalid("expected IPC response")),
    }
}
