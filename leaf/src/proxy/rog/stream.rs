#[cfg(feature = "outbound-rog")]
use std::io;
#[cfg(feature = "outbound-rog")]
use std::pin::Pin;
#[cfg(feature = "outbound-rog")]
use std::task::{Context, Poll};
#[cfg(feature = "outbound-rog")]
use std::time::Duration;

#[cfg(feature = "outbound-rog")]
use bytes::{Buf, Bytes};
#[cfg(feature = "outbound-rog")]
use futures::Stream;
#[cfg(feature = "outbound-rog")]
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
#[cfg(feature = "outbound-rog")]
use tokio::sync::mpsc;
#[cfg(feature = "outbound-rog")]
use tokio_stream::wrappers::ReceiverStream;
#[cfg(feature = "outbound-rog")]
use tokio_util::sync::PollSender;
#[cfg(feature = "outbound-rog")]
use tonic::{Request, Streaming};

#[cfg(feature = "outbound-rog")]
use crate::proxy::rog::protocol::rog::{
    rog_service_client::RogServiceClient, StreamReq, StreamRes,
};

#[cfg(feature = "outbound-rog")]
pub struct RogStream {
    tx: PollSender<StreamReq>,
    rx: Streaming<StreamRes>,
    read_buffer: Bytes,
}

#[cfg(feature = "outbound-rog")]
impl RogStream {
    pub async fn new(
        mut client: RogServiceClient<tonic::transport::Channel>,
        dst_addr: String,
        dst_port: u16,
        password: String,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel::<StreamReq>(32);

        // Send initial authentication request before opening gRPC stream
        let auth_req = StreamReq {
            auth: password,
            payload: None,
            dst_addr: Some(dst_addr),
            dst_port: Some(dst_port as u32),
        };
        tx.try_send(auth_req).map_err(|e| {
            io::Error::new(io::ErrorKind::Other, format!("Failed to send auth: {}", e))
        })?;

        let rx_stream = ReceiverStream::new(rx);
        let request = Request::new(rx_stream);

        let response = tokio::time::timeout(Duration::from_secs(10), client.stream(request))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ROG stream open timed out"))?
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

        let response_stream = response.into_inner();

        Ok(RogStream {
            tx: PollSender::new(tx),
            rx: response_stream,
            read_buffer: Bytes::new(),
        })
    }
}

#[cfg(feature = "outbound-rog")]
impl AsyncRead for RogStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if !self.read_buffer.is_empty() {
                let to_read = self.read_buffer.len().min(buf.remaining());
                buf.put_slice(&self.read_buffer[..to_read]);
                self.read_buffer.advance(to_read);
                return Poll::Ready(Ok(()));
            }

            match Pin::new(&mut self.rx).poll_next(cx) {
                Poll::Ready(Some(Ok(response))) => {
                    if response.payload.is_empty() {
                        continue;
                    }
                    if response.payload.len() <= buf.remaining() {
                        buf.put_slice(&response.payload);
                        return Poll::Ready(Ok(()));
                    }
                    let n = buf.remaining();
                    buf.put_slice(&response.payload[..n]);
                    self.read_buffer = response.payload.slice(n..);
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::Other, e)));
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(feature = "outbound-rog")]
impl AsyncWrite for RogStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        match Pin::new(&mut self.tx).poll_reserve(cx) {
            Poll::Ready(Ok(())) => {
                let req = StreamReq {
                    auth: String::new(),
                    payload: Some(Bytes::copy_from_slice(buf)),
                    dst_addr: None,
                    dst_port: None,
                };
                match Pin::new(&mut self.tx).send_item(req) {
                    Ok(()) => Poll::Ready(Ok(buf.len())),
                    Err(_) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "ROG stream closed",
                    ))),
                }
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ROG stream closed",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        self.tx.close();
        Poll::Ready(Ok(()))
    }
}

#[cfg(all(test, feature = "outbound-rog"))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tonic::transport::Server;

    use crate::proxy::rog::protocol::rog::rog_service_server::{RogService, RogServiceServer};
    use crate::proxy::rog::protocol::rog::{UdpReq, UdpRes};

    struct EchoRogService;

    #[tonic::async_trait]
    impl RogService for EchoRogService {
        type streamStream = ReceiverStream<Result<StreamRes, tonic::Status>>;
        type udpStream = ReceiverStream<Result<UdpRes, tonic::Status>>;

        async fn stream(
            &self,
            request: Request<Streaming<StreamReq>>,
        ) -> Result<tonic::Response<Self::streamStream>, tonic::Status> {
            let mut in_stream = request.into_inner();
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                let first = in_stream.message().await.unwrap().unwrap();
                assert_eq!(first.auth, "secret");
                let mut collected = first.payload.unwrap_or_default().to_vec();
                while let Some(msg) = in_stream.message().await.unwrap() {
                    if let Some(p) = msg.payload {
                        collected.extend_from_slice(&p);
                    }
                }
                let reply = format!(
                    "echo:{}:{}:{}",
                    first.dst_addr.unwrap_or_default(),
                    first.dst_port.unwrap_or_default(),
                    std::str::from_utf8(&collected).unwrap()
                );
                let _ = tx
                    .send(Ok(StreamRes {
                        payload: Bytes::from(reply),
                    }))
                    .await;
            });
            Ok(tonic::Response::new(ReceiverStream::new(rx)))
        }

        async fn udp(
            &self,
            _request: Request<Streaming<UdpReq>>,
        ) -> Result<tonic::Response<Self::udpStream>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
    }

    #[tokio::test]
    async fn test_rog_grpc_stream_half_close_and_bytes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(RogServiceServer::new(EchoRogService))
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });

        let endpoint = tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap();
        let channel = endpoint.connect().await.unwrap();
        let client = RogServiceClient::new(channel);
        let mut stream = RogStream::new(client, "1.1.1.1".to_string(), 443, "secret".to_string())
            .await
            .unwrap();

        stream.write_all(b"half-close-ok").await.unwrap();
        stream.shutdown().await.unwrap();

        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.unwrap();
        assert_eq!(resp, "echo:1.1.1.1:443:half-close-ok");
        server.abort();
    }
}
