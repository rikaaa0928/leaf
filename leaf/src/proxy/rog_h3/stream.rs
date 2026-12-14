#[cfg(feature = "outbound-rog-h3")]
use std::io;
#[cfg(feature = "outbound-rog-h3")]
use std::pin::Pin;
#[cfg(feature = "outbound-rog-h3")]
use std::task::{Context, Poll};

#[cfg(feature = "outbound-rog-h3")]
use bytes::BytesMut;
#[cfg(feature = "outbound-rog-h3")]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
#[cfg(feature = "outbound-rog-h3")]
use tokio::sync::oneshot;

#[cfg(feature = "outbound-rog-h3")]
use crate::proxy::rog_h3::client::{ClientRecvBody, ClientSendBody};
#[cfg(feature = "outbound-rog-h3")]
use crate::proxy::rog_h3::frame::LpmDecoder;

#[cfg(feature = "outbound-rog-h3")]
const TCP_IO_BUFFER_SIZE: usize = 64 * 1024 - 16;

#[cfg(feature = "outbound-rog-h3")]
pub struct RogH3Stream {
    inner: DuplexStream,
    _drop_tx: oneshot::Sender<()>,
}

#[cfg(feature = "outbound-rog-h3")]
impl RogH3Stream {
    pub fn new(recv: ClientRecvBody, send: ClientSendBody) -> Self {
        let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
        let (drop_tx, drop_rx) = oneshot::channel();
        spawn_bridge(recv, send, bridge_side, drop_rx);
        Self {
            inner: client_side,
            _drop_tx: drop_tx,
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
fn spawn_bridge(
    mut recv: ClientRecvBody,
    mut send: ClientSendBody,
    bridge: DuplexStream,
    mut drop_rx: oneshot::Receiver<()>,
) {
    let (mut bridge_reader, mut bridge_writer) = tokio::io::split(bridge);

    // Downlink: H3/H2 LPM frames -> local stream reader
    tokio::spawn(async move {
        let mut decoder = LpmDecoder::new();
        'downlink: loop {
            loop {
                match decoder.next_frame() {
                    Ok(Some(frame)) => {
                        if frame.is_empty() {
                            continue;
                        }
                        if let Err(e) = bridge_writer.write_all(&frame).await {
                            tracing::trace!("rog-h3 downlink local write closed: {e}");
                            break 'downlink;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::debug!("rog-h3 downlink LPM decode error: {e}");
                        break 'downlink;
                    }
                }
            }

            tokio::select! {
                _ = &mut drop_rx => {
                    tracing::trace!("rog-h3 stream dropped by local caller");
                    break 'downlink;
                }
                chunk_res = recv.recv_chunk() => {
                    match chunk_res {
                        Ok(Some(chunk)) => {
                            if !chunk.is_empty() {
                                decoder.push_bytes(chunk);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            tracing::debug!("rog-h3 downlink closed: {e}");
                            break;
                        }
                    }
                }
            }
        }
        let _ = bridge_writer.shutdown().await;
    });

    // Uplink: local stream writer -> H3/H2 LPM frames
    tokio::spawn(async move {
        let mut buf = vec![0u8; TCP_IO_BUFFER_SIZE];
        let mut scratch = BytesMut::with_capacity(TCP_IO_BUFFER_SIZE + 5);
        loop {
            let n = match bridge_reader.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    tracing::debug!("rog-h3 uplink local read error: {e}");
                    break;
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = send.send_lpm_payload_with_scratch(&mut scratch, &buf[..n]).await {
                tracing::debug!("rog-h3 uplink send error: {e}");
                break;
            }
        }
        let _ = send.finish().await;
    });
}

#[cfg(feature = "outbound-rog-h3")]
impl AsyncRead for RogH3Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(feature = "outbound-rog-h3")]
impl AsyncWrite for RogH3Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
