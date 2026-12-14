#[cfg(feature = "outbound-rog-h3")]
use std::any::Any;
#[cfg(feature = "outbound-rog-h3")]
use std::io::{self, ErrorKind};
#[cfg(feature = "outbound-rog-h3")]
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(feature = "outbound-rog-h3")]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(feature = "outbound-rog-h3")]
use std::sync::Arc;
#[cfg(feature = "outbound-rog-h3")]
use std::time::{Duration, Instant};

#[cfg(feature = "outbound-rog-h3")]
use bytes::{Buf, Bytes, BytesMut};
#[cfg(feature = "outbound-rog-h3")]
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
#[cfg(feature = "outbound-rog-h3")]
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
#[cfg(feature = "outbound-rog-h3")]
use tokio::sync::Mutex;
#[cfg(feature = "outbound-rog-h3")]
use tokio::task::JoinSet;
#[cfg(feature = "outbound-rog-h3")]
use tokio::time::timeout;
#[cfg(feature = "outbound-rog-h3")]
use tracing::{debug, info, warn};

#[cfg(feature = "outbound-rog-h3")]
use crate::app::SyncDnsClient;
#[cfg(feature = "outbound-rog-h3")]
use crate::proxy::rog_h3::frame::{
    encode_lpm_frame, encode_lpm_frame_into, encode_tcp_handshake_frame,
    encode_udp_handshake_frame, H3_RAW_STREAM_PATH, H3_RAW_UDP_PATH,
};
#[cfg(feature = "outbound-rog-h3")]
use crate::proxy::*;

#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_H3_STREAM_WINDOW: u32 = 8 * 1024 * 1024;
#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_H3_CONN_WINDOW: u32 = 32 * 1024 * 1024;
#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_H2_MAX_FRAME_SIZE: u32 = 64 * 1024;
#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_MAX_CONCURRENT_STREAMS: u32 = 512;
#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_KEEP_ALIVE_INTERVAL_SECS: u64 = 25;
#[cfg(feature = "outbound-rog-h3")]
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 45;
#[cfg(feature = "outbound-rog-h3")]
const H3_STALL_FALLBACK_THRESHOLD: usize = 2;
#[cfg(feature = "outbound-rog-h3")]
const H3_DATA_STALL_COOLDOWN: Duration = Duration::from_secs(120);
#[cfg(feature = "outbound-rog-h3")]
const H3_HANDSHAKE_FAIL_COOLDOWN: Duration = Duration::from_secs(60);

#[cfg(feature = "outbound-rog-h3")]
#[derive(Debug)]
struct NoCertVerification;

#[cfg(feature = "outbound-rog-h3")]
impl ServerCertVerifier for NoCertVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        #[cfg(feature = "rustls-tls-aws-lc")]
        {
            rustls::crypto::aws_lc_rs::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
        #[cfg(not(feature = "rustls-tls-aws-lc"))]
        {
            #[allow(deprecated)]
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportScheme {
    HttpsOrH3,
    H3Insecure,
    HttpCleartext,
}

#[cfg(feature = "outbound-rog-h3")]
#[derive(Clone, Copy, Debug)]
pub struct ClientOptions {
    pub keep_alive: bool,
    pub keep_alive_interval_secs: u64,
    pub keep_alive_timeout_secs: u64,
    pub keep_alive_while_idle: bool,
}

#[cfg(feature = "outbound-rog-h3")]
impl ClientOptions {
    pub fn new(
        keep_alive: bool,
        keep_alive_interval_secs: u32,
        keep_alive_timeout_secs: u32,
        keep_alive_while_idle: Option<bool>,
    ) -> Self {
        let default_while_idle = !cfg!(any(target_os = "android", target_os = "ios"));
        Self {
            keep_alive,
            keep_alive_interval_secs: if keep_alive_interval_secs == 0 {
                DEFAULT_KEEP_ALIVE_INTERVAL_SECS
            } else {
                u64::from(keep_alive_interval_secs)
            },
            keep_alive_timeout_secs: if keep_alive_timeout_secs == 0 {
                DEFAULT_IDLE_TIMEOUT_SECS
            } else {
                u64::from(keep_alive_timeout_secs)
            },
            keep_alive_while_idle: keep_alive_while_idle.unwrap_or(default_while_idle),
        }
    }

    pub fn effective_keep_alive_interval(&self) -> Option<Duration> {
        if self.keep_alive && self.keep_alive_while_idle && self.keep_alive_interval_secs > 0 {
            Some(Duration::from_secs(self.keep_alive_interval_secs))
        } else {
            None
        }
    }

    pub fn effective_max_idle_timeout(&self) -> Duration {
        if self.effective_keep_alive_interval().is_some() {
            let min_for_keepalive = self.keep_alive_interval_secs.saturating_mul(3);
            Duration::from_secs(
                self.keep_alive_timeout_secs
                    .max(min_for_keepalive)
                    .max(60),
            )
        } else {
            Duration::from_secs(self.keep_alive_timeout_secs.max(DEFAULT_IDLE_TIMEOUT_SECS))
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
impl Default for ClientOptions {
    fn default() -> Self {
        Self::new(false, 0, 0, None)
    }
}

#[cfg(feature = "outbound-rog-h3")]
pub enum ClientSendBodyInner {
    H3(h3::client::RequestStream<h3_quinn::SendStream<Bytes>, Bytes>),
    H2(h2::SendStream<Bytes>),
}

#[cfg(feature = "outbound-rog-h3")]
pub struct ClientSendBody {
    inner: Option<ClientSendBodyInner>,
    _conn_guard: Option<Arc<dyn Any + Send + Sync>>,
}

#[cfg(feature = "outbound-rog-h3")]
impl ClientSendBody {
    pub fn new_h3(
        stream: h3::client::RequestStream<h3_quinn::SendStream<Bytes>, Bytes>,
        conn_guard: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Self {
        Self {
            inner: Some(ClientSendBodyInner::H3(stream)),
            _conn_guard: conn_guard,
        }
    }

    pub fn new_h2(
        stream: h2::SendStream<Bytes>,
        conn_guard: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Self {
        Self {
            inner: Some(ClientSendBodyInner::H2(stream)),
            _conn_guard: conn_guard,
        }
    }

    pub async fn send_raw_bytes(&mut self, mut data: Bytes) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        match self.inner.as_mut() {
            Some(ClientSendBodyInner::H3(stream)) => stream.send_data(data).await.map_err(|e| {
                io::Error::new(ErrorKind::BrokenPipe, format!("rog-h3 send error: {e}"))
            }),
            Some(ClientSendBodyInner::H2(stream)) => {
                while !data.is_empty() {
                    let want = data.len();
                    stream.reserve_capacity(want);
                    match std::future::poll_fn(|cx| stream.poll_capacity(cx)).await {
                        Some(Ok(cap)) => {
                            let chunk = data.split_to(want.min(cap));
                            stream.send_data(chunk, false).map_err(|e| {
                                io::Error::new(
                                    ErrorKind::BrokenPipe,
                                    format!("rog-h3 (h2) send error: {e}"),
                                )
                            })?;
                        }
                        Some(Err(e)) => {
                            return Err(io::Error::new(
                                ErrorKind::BrokenPipe,
                                format!("rog-h3 (h2) poll_capacity error: {e}"),
                            ));
                        }
                        None => {
                            return Err(io::Error::new(
                                ErrorKind::BrokenPipe,
                                "rog-h3 (h2) send stream closed",
                            ));
                        }
                    }
                }
                Ok(())
            }
            None => Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "rog-h3 client send stream already finished",
            )),
        }
    }

    #[allow(dead_code)]
    pub async fn send_lpm_payload(&mut self, payload: &[u8]) -> io::Result<()> {
        if payload.is_empty() {
            return Ok(());
        }
        let frame = encode_lpm_frame(payload);
        self.send_raw_bytes(frame).await
    }

    pub async fn send_lpm_payload_with_scratch(
        &mut self,
        scratch: &mut BytesMut,
        payload: &[u8],
    ) -> io::Result<()> {
        if payload.is_empty() {
            return Ok(());
        }
        let frame = encode_lpm_frame_into(scratch, payload);
        self.send_raw_bytes(frame).await
    }

    pub async fn finish(&mut self) -> io::Result<()> {
        if let Some(inner) = self.inner.take() {
            match inner {
                ClientSendBodyInner::H3(mut stream) => {
                    let _ = stream.finish().await;
                }
                ClientSendBodyInner::H2(mut stream) => {
                    let _ = stream.send_data(Bytes::new(), true);
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "outbound-rog-h3")]
impl Drop for ClientSendBody {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            match inner {
                ClientSendBodyInner::H3(mut stream) => {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = stream.finish().await;
                        });
                    }
                }
                ClientSendBodyInner::H2(mut stream) => {
                    let _ = stream.send_data(Bytes::new(), true);
                }
            }
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
pub enum ClientRecvBody {
    H3 {
        stream: Option<h3::client::RequestStream<h3_quinn::RecvStream, Bytes>>,
        headers_received: bool,
        eof_reached: bool,
        on_headers: Option<Arc<dyn Fn() + Send + Sync>>,
        on_unresponsive: Option<Arc<dyn Fn() + Send + Sync>>,
        _conn_guard: Option<Arc<dyn Any + Send + Sync>>,
    },
    H2 {
        response_fut: Option<h2::client::ResponseFuture>,
        body: Option<h2::RecvStream>,
        on_headers: Option<Arc<dyn Fn() + Send + Sync>>,
        on_unresponsive: Option<Arc<dyn Fn() + Send + Sync>>,
        _conn_guard: Option<Arc<dyn Any + Send + Sync>>,
    },
}

#[cfg(feature = "outbound-rog-h3")]
impl Drop for ClientRecvBody {
    fn drop(&mut self) {
        match self {
            ClientRecvBody::H3 {
                stream,
                headers_received,
                eof_reached,
                ..
            } => {
                if !*headers_received {
                    // Client aborted/closed before server headers arrived: cancel only this
                    // stream without evicting or killing the shared QUIC connection.
                    if let Some(mut s) = stream.take() {
                        s.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                    }
                } else if !*eof_reached {
                    if let Some(mut s) = stream.take() {
                        s.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                    }
                }
            }
            ClientRecvBody::H2 { body, .. } => {
                if let Some(mut stream) = body.take() {
                    if !stream.is_end_stream() {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.spawn(async move {
                                let _ = timeout(Duration::from_millis(200), async move {
                                    let mut drained = 0usize;
                                    while let Some(Ok(chunk)) = stream.data().await {
                                        let _ = stream.flow_control().release_capacity(chunk.len());
                                        drained += chunk.len();
                                        if drained > 16 * 1024 {
                                            break;
                                        }
                                    }
                                })
                                .await;
                            });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
impl ClientRecvBody {
    pub async fn recv_chunk(&mut self) -> io::Result<Option<Bytes>> {
        match self {
            ClientRecvBody::H3 {
                stream,
                headers_received,
                eof_reached,
                on_headers,
                on_unresponsive,
                ..
            } => {
                let s = stream
                    .as_mut()
                    .ok_or_else(|| io::Error::other("missing h3 recv stream"))?;
                if !*headers_received {
                    let resp = match timeout(Duration::from_secs(8), s.recv_response()).await {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => {
                            if let Some(mut s) = stream.take() {
                                s.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                            }
                            if let Some(cb) = on_unresponsive.take() {
                                cb();
                            }
                            return Err(io::Error::new(
                                ErrorKind::ConnectionAborted,
                                format!("rog-h3 recv_response error: {e}"),
                            ));
                        }
                        Err(_) => {
                            if let Some(mut s) = stream.take() {
                                s.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                            }
                            if let Some(cb) = on_unresponsive.take() {
                                cb();
                            }
                            return Err(io::Error::new(
                                ErrorKind::TimedOut,
                                "rog-h3 recv_response timed out",
                            ));
                        }
                    };
                    if resp.status() != ::http::StatusCode::OK {
                        *eof_reached = true;
                        *on_unresponsive = None;
                        return Err(io::Error::new(
                            ErrorKind::PermissionDenied,
                            format!("rog-h3 server returned HTTP {}", resp.status()),
                        ));
                    }
                    *headers_received = true;
                    *on_unresponsive = None;
                    if let Some(cb) = on_headers.take() {
                        cb();
                    }
                }
                match s.recv_data().await {
                    Ok(Some(mut buf)) => {
                        let len = buf.remaining();
                        if len == 0 {
                            Ok(Some(Bytes::new()))
                        } else {
                            Ok(Some(buf.copy_to_bytes(len)))
                        }
                    }
                    Ok(None) => {
                        let _ = s.recv_trailers().await;
                        *eof_reached = true;
                        Ok(None)
                    }
                    Err(e) => {
                        *eof_reached = true;
                        Err(io::Error::new(
                            ErrorKind::ConnectionReset,
                            format!("rog-h3 recv_data error: {e}"),
                        ))
                    }
                }
            }
            ClientRecvBody::H2 {
                response_fut,
                body,
                on_headers,
                on_unresponsive,
                ..
            } => {
                if body.is_none() {
                    let fut = response_fut
                        .take()
                        .ok_or_else(|| io::Error::other("missing h2 response future"))?;
                    let resp = match timeout(Duration::from_secs(8), fut).await {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => {
                            if let Some(cb) = on_unresponsive.take() {
                                cb();
                            }
                            return Err(io::Error::new(
                                ErrorKind::ConnectionAborted,
                                format!("rog-h3 (h2) response header error: {e}"),
                            ));
                        }
                        Err(_) => {
                            if let Some(cb) = on_unresponsive.take() {
                                cb();
                            }
                            return Err(io::Error::new(
                                ErrorKind::TimedOut,
                                "rog-h3 (h2) response header timed out",
                            ));
                        }
                    };
                    if resp.status() != ::http::StatusCode::OK {
                        *on_unresponsive = None;
                        return Err(io::Error::new(
                            ErrorKind::PermissionDenied,
                            format!("rog-h3 (h2) server returned HTTP {}", resp.status()),
                        ));
                    }
                    *on_unresponsive = None;
                    if let Some(cb) = on_headers.take() {
                        cb();
                    }
                    *body = Some(resp.into_body());
                }
                let recv_stream = body.as_mut().unwrap();
                match recv_stream.data().await {
                    Some(Ok(chunk)) => {
                        let _ = recv_stream.flow_control().release_capacity(chunk.len());
                        Ok(Some(chunk))
                    }
                    Some(Err(e)) => Err(io::Error::new(
                        ErrorKind::ConnectionReset,
                        format!("rog-h3 (h2) recv data error: {e}"),
                    )),
                    None => Ok(None),
                }
            }
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
#[derive(Clone)]
enum ActiveClientConn {
    H3(h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>),
    H2(h2::client::SendRequest<Bytes>),
}

#[cfg(feature = "outbound-rog-h3")]
struct ConnKeepAlive {
    _conn: ActiveClientConn,
    _endpoint: Option<quinn::Endpoint>,
}

#[cfg(feature = "outbound-rog-h3")]
#[derive(Clone)]
struct PooledClientConn {
    id: u64,
    conn: ActiveClientConn,
    quinn_conn: Option<quinn::Connection>,
    h2_alive: Option<Arc<AtomicBool>>,
    keep_alive: Arc<ConnKeepAlive>,
    is_h3: bool,
}

#[cfg(feature = "outbound-rog-h3")]
impl PooledClientConn {
    fn new(
        id: u64,
        conn: ActiveClientConn,
        quinn_conn: Option<quinn::Connection>,
        h2_alive: Option<Arc<AtomicBool>>,
        endpoint: Option<quinn::Endpoint>,
        is_h3: bool,
    ) -> Self {
        let keep_alive = Arc::new(ConnKeepAlive {
            _conn: conn.clone(),
            _endpoint: endpoint,
        });
        Self {
            id,
            conn,
            quinn_conn,
            h2_alive,
            keep_alive,
            is_h3,
        }
    }

    fn is_alive(&self) -> bool {
        if let Some(ref alive) = self.h2_alive {
            if !alive.load(Ordering::Acquire) {
                return false;
            }
        }
        match self.quinn_conn {
            Some(ref qc) => qc.close_reason().is_none(),
            None => true,
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
fn spawn_h2_driver<T>(
    mut conn: h2::client::Connection<T>,
    authority: String,
    keep_alive_interval: Option<Duration>,
    keep_alive_timeout: Duration,
    label: &'static str,
) -> Arc<AtomicBool>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let alive = Arc::new(AtomicBool::new(true));
    let alive_clone = alive.clone();
    let ping_pong = conn.ping_pong();
    tokio::spawn(async move {
        let mut ping_fut = std::pin::pin!(async move {
            let (Some(mut pp), Some(interval_dur)) = (ping_pong, keep_alive_interval) else {
                std::future::pending::<()>().await;
                return Ok::<(), String>(());
            };
            let mut ticker = tokio::time::interval(interval_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match timeout(keep_alive_timeout, pp.ping(h2::Ping::opaque())).await {
                    Ok(Ok(_pong)) => {}
                    Ok(Err(e)) => return Err(format!("ping failed: {e}")),
                    Err(_) => {
                        return Err(format!("ping timed out after {:?}", keep_alive_timeout));
                    }
                }
            }
        });

        tokio::select! {
            res = &mut conn => {
                if let Err(e) = res {
                    debug!("rog-h3 {label} connection closed ({authority}): {e}");
                }
            }
            Err(reason) = &mut ping_fut => {
                warn!("rog-h3 {label} keepalive {reason} ({authority}); closing dead connection");
            }
        }
        alive_clone.store(false, Ordering::Release);
    });
    alive
}

#[cfg(feature = "outbound-rog-h3")]
struct H3PoolSlot {
    conn: Mutex<Option<PooledClientConn>>,
    connect_lock: Mutex<()>,
}

#[cfg(feature = "outbound-rog-h3")]
impl H3PoolSlot {
    fn new() -> Self {
        Self {
            conn: Mutex::new(None),
            connect_lock: Mutex::new(()),
        }
    }
}

#[cfg(feature = "outbound-rog-h3")]
pub struct RogH3Connector {
    host: String,
    port: u16,
    authority: String,
    scheme: TransportScheme,
    force_h2: bool,
    fallback_h2: bool,
    password: String,
    custom_connector: bool,
    client_options: ClientOptions,
    dns_client: SyncDnsClient,
    quic_client_config: Option<quinn::ClientConfig>,
    tls_client_config_h2: Arc<rustls::ClientConfig>,
    pool: Vec<Arc<H3PoolSlot>>,
    rr_index: AtomicUsize,
    next_conn_id: AtomicU64,
    start_instant: Instant,
    consecutive_h3_stalls: Arc<AtomicUsize>,
    last_stalled_conn_id: Arc<AtomicU64>,
    h3_cooldown_until_ms: Arc<AtomicU64>,
}

#[cfg(feature = "outbound-rog-h3")]
impl UdpConnector for RogH3Connector {}
#[cfg(feature = "outbound-rog-h3")]
impl TcpConnector for RogH3Connector {}

#[cfg(feature = "outbound-rog-h3")]
impl RogH3Connector {
    pub fn new(
        address: String,
        port: u16,
        password: String,
        custom_connector: bool,
        client_options: ClientOptions,
        dns_client: SyncDnsClient,
    ) -> io::Result<Self> {
        let trimmed = address.trim();
        let (scheme, force_h2, fallback_h2, raw_host) = if let Some(rest) =
            trimmed.strip_prefix("h2://")
        {
            (TransportScheme::HttpsOrH3, true, false, rest)
        } else if let Some(rest) = trimmed
            .strip_prefix("h2c://")
            .or_else(|| trimmed.strip_prefix("http://"))
        {
            (TransportScheme::HttpCleartext, true, false, rest)
        } else if let Some(rest) = trimmed.strip_prefix("h3c://") {
            (TransportScheme::H3Insecure, false, true, rest)
        } else if let Some(rest) = trimmed
            .strip_prefix("h3://")
            .or_else(|| trimmed.strip_prefix("https://"))
        {
            (TransportScheme::HttpsOrH3, false, true, rest)
        } else {
            (TransportScheme::HttpsOrH3, false, true, trimmed)
        };

        let host = raw_host.trim_matches(['[', ']', '/']).to_string();
        if host.is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "rog-h3 address cannot be empty",
            ));
        }
        let authority = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let insecure = scheme == TransportScheme::H3Insecure;
        let tls_h3 = Self::build_rustls_client_config(insecure, vec![b"h3".to_vec()])?;
        let tls_h2 = Arc::new(Self::build_rustls_client_config(insecure, vec![b"h2".to_vec()])?);

        let quic_client_config = if scheme != TransportScheme::HttpCleartext && !force_h2 {
            let quic_tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls_h3).map_err(
                |e| io::Error::new(ErrorKind::InvalidInput, format!("quic tls error: {e}")),
            )?;
            let mut quic_cfg = quinn::ClientConfig::new(Arc::new(quic_tls));
            let mut transport = quinn::TransportConfig::default();
            let idle_timeout = client_options.effective_max_idle_timeout();
            transport.max_idle_timeout(idle_timeout.try_into().ok());
            transport.keep_alive_interval(client_options.effective_keep_alive_interval());
            transport.receive_window(quinn::VarInt::from_u32(DEFAULT_H3_CONN_WINDOW));
            transport.stream_receive_window(quinn::VarInt::from_u32(DEFAULT_H3_STREAM_WINDOW));
            transport.send_window(u64::from(DEFAULT_H3_CONN_WINDOW));
            transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(
                DEFAULT_MAX_CONCURRENT_STREAMS,
            ));
            transport
                .congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
            quic_cfg.transport_config(Arc::new(transport));
            Some(quic_cfg)
        } else {
            None
        };

        let pool_size = if cfg!(any(target_os = "android", target_os = "ios")) {
            1
        } else if force_h2 {
            4
        } else {
            2
        };
        let mut pool = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            pool.push(Arc::new(H3PoolSlot::new()));
        }

        Ok(Self {
            host,
            port,
            authority,
            scheme,
            force_h2,
            fallback_h2,
            password,
            custom_connector,
            client_options,
            dns_client,
            quic_client_config,
            tls_client_config_h2: tls_h2,
            pool,
            rr_index: AtomicUsize::new(0),
            next_conn_id: AtomicU64::new(1),
            start_instant: Instant::now(),
            consecutive_h3_stalls: Arc::new(AtomicUsize::new(0)),
            last_stalled_conn_id: Arc::new(AtomicU64::new(0)),
            h3_cooldown_until_ms: Arc::new(AtomicU64::new(0)),
        })
    }

    fn elapsed_ms(&self) -> u64 {
        self.start_instant.elapsed().as_millis() as u64
    }

    fn is_h3_in_cooldown(&self) -> bool {
        let until = self.h3_cooldown_until_ms.load(Ordering::Relaxed);
        until > 0 && self.elapsed_ms() < until
    }

    fn enter_h3_cooldown(&self, duration: Duration) {
        let until = self.elapsed_ms().saturating_add(duration.as_millis() as u64);
        self.h3_cooldown_until_ms.store(until, Ordering::Relaxed);
    }

    fn build_rustls_client_config(
        insecure: bool,
        alpn: Vec<Vec<u8>>,
    ) -> io::Result<rustls::ClientConfig> {
        #[cfg(feature = "rustls-tls-aws-lc")]
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        #[cfg(not(feature = "rustls-tls-aws-lc"))]
        let provider = {
            #[allow(deprecated)]
            Arc::new(rustls::crypto::ring::default_provider())
        };

        let mut cfg = if insecure {
            rustls::ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerification))
                .with_no_client_auth()
        } else {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e.to_string()))?
                .with_root_certificates(roots)
                .with_no_client_auth()
        };
        cfg.alpn_protocols = alpn;
        Ok(cfg)
    }

    async fn resolve_target_addrs(&self) -> io::Result<Vec<SocketAddr>> {
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, self.port)]);
        }
        if self.custom_connector {
            let ips = self
                .dns_client
                .read()
                .await
                .direct_lookup(&self.host)
                .await
                .map_err(|e| {
                    io::Error::new(
                        ErrorKind::NotFound,
                        format!("rog-h3 lookup '{}' failed: {e}", self.host),
                    )
                })?;
            if ips.is_empty() {
                return Err(io::Error::new(
                    ErrorKind::NotFound,
                    format!("rog-h3 resolved no IPs for '{}'", self.host),
                ));
            }
            Ok(ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, self.port))
                .collect())
        } else {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((self.host.as_str(), self.port))
                    .await?
                    .collect();
            if addrs.is_empty() {
                return Err(io::Error::new(
                    ErrorKind::NotFound,
                    format!("rog-h3 system lookup failed for '{}'", self.host),
                ));
            }
            Ok(addrs)
        }
    }

    async fn connect_single_quinn_h3(
        client_config: quinn::ClientConfig,
        remote_addr: SocketAddr,
        host: String,
        authority: String,
        dial_timeout: Duration,
    ) -> io::Result<(
        ActiveClientConn,
        quinn::Connection,
        Option<quinn::Endpoint>,
    )> {
        let bind_indicator = if remote_addr.is_ipv4() {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        } else {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
        };

        let udp_socket = crate::proxy::new_udp_socket(&bind_indicator).await?;
        let std_socket = udp_socket.into_std()?;

        let mut endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            std_socket,
            Arc::new(quinn::TokioRuntime),
        )
        .map_err(|e| io::Error::other(format!("quinn endpoint error: {e}")))?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote_addr, &host)
            .map_err(|e| io::Error::other(format!("quinn connect init error: {e}")))?;
        let quinn_conn = timeout(dial_timeout, connecting)
            .await
            .map_err(|_| {
                io::Error::new(
                    ErrorKind::TimedOut,
                    format!("quinn handshake to {} timed out", remote_addr),
                )
            })?
            .map_err(|e| io::Error::other(format!("quinn handshake to {} failed: {e}", remote_addr)))?;

        let h3_quinn_conn = h3_quinn::Connection::new(quinn_conn.clone());
        let mut h3_builder = h3::client::builder();
        h3_builder.send_grease(false);
        let (mut driver, send_request) = timeout(dial_timeout, h3_builder.build(h3_quinn_conn))
            .await
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "h3 client handshake timed out"))?
            .map_err(|e| io::Error::other(format!("h3 client handshake error: {e}")))?;

        tokio::spawn(async move {
            let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });

        info!(
            "rog-h3 (QUIC) connection established to {} ({})",
            authority, remote_addr
        );
        Ok((
            ActiveClientConn::H3(send_request),
            quinn_conn,
            Some(endpoint),
        ))
    }

    async fn establish_quinn_h3(
        &self,
        addrs: &[SocketAddr],
    ) -> io::Result<(
        ActiveClientConn,
        quinn::Connection,
        Option<quinn::Endpoint>,
    )> {
        let client_cfg = self
            .quic_client_config
            .as_ref()
            .ok_or_else(|| io::Error::other("QUIC config not initialized"))?
            .clone();
        if addrs.is_empty() {
            return Err(io::Error::other("no usable address for QUIC H3"));
        }
        let dial_timeout = Duration::from_secs(*crate::option::OUTBOUND_DIAL_TIMEOUT);
        if addrs.len() == 1 {
            return Self::connect_single_quinn_h3(
                client_cfg,
                addrs[0],
                self.host.clone(),
                self.authority.clone(),
                dial_timeout,
            )
            .await;
        }

        // Happy Eyeballs staggered race (150ms stagger) so an unreachable IPv6/IPv4 path
        // does not stall QUIC handshake for the full dial_timeout.
        let mut join_set = JoinSet::new();
        let mut iter = addrs.iter().copied();
        if let Some(addr) = iter.next() {
            join_set.spawn(Self::connect_single_quinn_h3(
                client_cfg.clone(),
                addr,
                self.host.clone(),
                self.authority.clone(),
                dial_timeout,
            ));
        }

        let mut last_err = None;
        let stagger = Duration::from_millis(150);
        loop {
            if let Some(next_addr) = iter.next() {
                tokio::select! {
                    biased;
                    res = join_set.join_next() => {
                        match res {
                            Some(Ok(Ok(ok))) => {
                                join_set.abort_all();
                                return Ok(ok);
                            }
                            Some(Ok(Err(e))) => last_err = Some(e),
                            Some(Err(e)) => last_err = Some(io::Error::other(e.to_string())),
                            None => {}
                        }
                        join_set.spawn(Self::connect_single_quinn_h3(
                            client_cfg.clone(),
                            next_addr,
                            self.host.clone(),
                            self.authority.clone(),
                            dial_timeout,
                        ));
                    }
                    _ = tokio::time::sleep(stagger) => {
                        join_set.spawn(Self::connect_single_quinn_h3(
                            client_cfg.clone(),
                            next_addr,
                            self.host.clone(),
                            self.authority.clone(),
                            dial_timeout,
                        ));
                    }
                }
            } else {
                match join_set.join_next().await {
                    Some(Ok(Ok(ok))) => {
                        join_set.abort_all();
                        return Ok(ok);
                    }
                    Some(Ok(Err(e))) => last_err = Some(e),
                    Some(Err(e)) => last_err = Some(io::Error::other(e.to_string())),
                    None => break,
                }
            }
        }

        Err(last_err.unwrap_or_else(|| io::Error::other("no usable address for QUIC H3")))
    }

    async fn establish_h2(
        &self,
        addrs: &[SocketAddr],
        use_tls: bool,
        is_fallback: bool,
    ) -> io::Result<(ActiveClientConn, Arc<AtomicBool>)> {
        let dial_timeout = Duration::from_secs(*crate::option::OUTBOUND_DIAL_TIMEOUT);
        let tcp_stream: AnyStream = if self.custom_connector {
            self.new_tcp_stream(self.dns_client.clone(), &self.host, &self.port)
                .await?
        } else {
            let mut last_err = None;
            let mut connected = None;
            for &remote_addr in addrs {
                match timeout(dial_timeout, tokio::net::TcpStream::connect(remote_addr)).await {
                    Ok(Ok(s)) => {
                        let _ = s.set_nodelay(true);
                        let (ka_time, ka_interval) = if self.client_options.keep_alive_while_idle {
                            (Duration::from_secs(20), Duration::from_secs(5))
                        } else {
                            (Duration::from_secs(60), Duration::from_secs(10))
                        };
                        let ka = socket2::TcpKeepalive::new()
                            .with_time(ka_time)
                            .with_interval(ka_interval);
                        #[cfg(not(target_os = "windows"))]
                        let ka = ka.with_retries(3);
                        let sock_ref = socket2::SockRef::from(&s);
                        let _ = sock_ref.set_tcp_keepalive(&ka);
                        #[cfg(any(target_os = "android", target_os = "linux"))]
                        if self.client_options.keep_alive_while_idle {
                            let _ = sock_ref.set_tcp_user_timeout(Some(Duration::from_secs(35)));
                        }
                        connected = Some(Box::new(s) as AnyStream);
                        break;
                    }
                    Ok(Err(e)) => last_err = Some(e),
                    Err(_) => {
                        last_err = Some(io::Error::new(
                            ErrorKind::TimedOut,
                            format!("TCP connect to {} timed out", remote_addr),
                        ));
                    }
                }
            }
            match connected {
                Some(s) => s,
                None => {
                    return Err(
                        last_err.unwrap_or_else(|| io::Error::other("no usable address for H2"))
                    )
                }
            }
        };

        let mut h2_builder = h2::client::Builder::new();
        h2_builder
            .initial_window_size(DEFAULT_H3_STREAM_WINDOW)
            .initial_connection_window_size(DEFAULT_H3_CONN_WINDOW)
            .max_frame_size(DEFAULT_H2_MAX_FRAME_SIZE);

        let keep_alive_interval = self.client_options.effective_keep_alive_interval();
        let ping_timeout =
            Duration::from_secs(self.client_options.keep_alive_timeout_secs.clamp(1, 10));

        if use_tls {
            let connector = tokio_rustls::TlsConnector::from(self.tls_client_config_h2.clone());
            let server_name = ServerName::try_from(self.host.clone())
                .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "invalid TLS server name"))?;
            let tls_stream = timeout(dial_timeout, connector.connect(server_name, tcp_stream))
                .await
                .map_err(|_| io::Error::new(ErrorKind::TimedOut, "TLS handshake timeout"))?
                .map_err(|e| io::Error::other(format!("TLS handshake error: {e}")))?;

            let (sender, conn) = timeout(dial_timeout, h2_builder.handshake(tls_stream))
                .await
                .map_err(|_| io::Error::new(ErrorKind::TimedOut, "h2 handshake timeout"))?
                .map_err(|e| io::Error::other(format!("h2 handshake error: {e}")))?;

            let label = if is_fallback {
                "H2 fallback TLS"
            } else {
                "H2 TLS"
            };
            let alive = spawn_h2_driver(
                conn,
                self.authority.clone(),
                keep_alive_interval,
                ping_timeout,
                label,
            );
            info!(
                "rog-h3 {label} connection established to {}",
                self.authority
            );
            Ok((ActiveClientConn::H2(sender), alive))
        } else {
            let (sender, conn) = timeout(dial_timeout, h2_builder.handshake(tcp_stream))
                .await
                .map_err(|_| io::Error::new(ErrorKind::TimedOut, "h2c handshake timeout"))?
                .map_err(|e| io::Error::other(format!("h2c handshake error: {e}")))?;

            let alive = spawn_h2_driver(
                conn,
                self.authority.clone(),
                keep_alive_interval,
                ping_timeout,
                "H2c",
            );
            info!("rog-h3 H2c connection established to {}", self.authority);
            Ok((ActiveClientConn::H2(sender), alive))
        }
    }

    async fn create_new_connection(&self) -> io::Result<PooledClientConn> {
        let mut addrs = self.resolve_target_addrs().await?;
        let id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        if addrs.len() > 1 {
            let rot = (id.saturating_sub(1) as usize) % addrs.len();
            addrs.rotate_left(rot);
        }
        match self.scheme {
            TransportScheme::HttpCleartext => {
                let (conn, alive) = self.establish_h2(&addrs, false, false).await?;
                Ok(PooledClientConn::new(id, conn, None, Some(alive), None, false))
            }
            TransportScheme::HttpsOrH3 | TransportScheme::H3Insecure => {
                if self.force_h2 || (self.fallback_h2 && self.is_h3_in_cooldown()) {
                    let is_fallback = !self.force_h2;
                    let (conn, alive) = self.establish_h2(&addrs, true, is_fallback).await?;
                    return Ok(PooledClientConn::new(
                        id,
                        conn,
                        None,
                        Some(alive),
                        None,
                        false,
                    ));
                }
                match self.establish_quinn_h3(&addrs).await {
                    Ok((conn, quinn_conn, ep)) => Ok(PooledClientConn::new(
                        id,
                        conn,
                        Some(quinn_conn),
                        None,
                        ep,
                        true,
                    )),
                    Err(h3_err) => {
                        if self.fallback_h2 {
                            warn!(
                                "rog-h3 QUIC connection to {} failed ({}), falling back to HTTP/2 over TLS",
                                self.authority, h3_err
                            );
                            let (conn, alive) = self.establish_h2(&addrs, true, true).await?;
                            self.enter_h3_cooldown(H3_HANDSHAKE_FAIL_COOLDOWN);
                            Ok(PooledClientConn::new(
                                id,
                                conn,
                                None,
                                Some(alive),
                                None,
                                false,
                            ))
                        } else {
                            Err(h3_err)
                        }
                    }
                }
            }
        }
    }

    fn build_post_request(&self, path: &str) -> io::Result<::http::Request<()>> {
        let scheme_str = if self.scheme == TransportScheme::HttpCleartext {
            "http"
        } else {
            "https"
        };
        let uri = format!("{scheme_str}://{}{path}", self.authority);
        ::http::Request::builder()
            .method(::http::Method::POST)
            .uri(uri)
            .header(::http::header::CONTENT_TYPE, "application/grpc")
            .header(::http::header::TE, "trailers")
            .body(())
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e.to_string()))
    }

    async fn try_open_on_conn(
        &self,
        slot: &Arc<H3PoolSlot>,
        pooled: &mut PooledClientConn,
        path: &str,
    ) -> io::Result<(ClientRecvBody, ClientSendBody)> {
        if !pooled.is_alive() {
            return Err(io::Error::new(
                ErrorKind::ConnectionReset,
                "pooled connection already closed",
            ));
        }

        let req = self.build_post_request(path)?;
        let slot_ref = slot.clone();
        let conn_id = pooled.id;
        let is_h3 = pooled.is_h3;
        let force_h2 = self.force_h2;
        let fallback_h2 = self.fallback_h2;
        let authority = self.authority.clone();
        let start_instant = self.start_instant;
        let h3_stalls = self.consecutive_h3_stalls.clone();
        let last_stalled_conn_id = self.last_stalled_conn_id.clone();
        let h3_cooldown_until_ms = self.h3_cooldown_until_ms.clone();

        let on_headers: Arc<dyn Fn() + Send + Sync> = if is_h3 {
            let h3_stalls = h3_stalls.clone();
            Arc::new(move || {
                h3_stalls.store(0, Ordering::Relaxed);
            })
        } else {
            Arc::new(|| {})
        };

        let on_unresponsive: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            // Only evict the connection from the pool slot so new streams open a fresh
            // connection; in-flight healthy streams keep their own ConnKeepAlive guard and
            // are not terminated by a sibling stream's stall/timeout.
            if let Ok(mut guard) = slot_ref.conn.try_lock() {
                if guard.as_ref().map(|c| c.id) == Some(conn_id) {
                    *guard = None;
                }
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let slot_async = slot_ref.clone();
                handle.spawn(async move {
                    let mut guard = slot_async.conn.lock().await;
                    if guard.as_ref().map(|c| c.id) == Some(conn_id) {
                        *guard = None;
                    }
                });
            }

            if is_h3
                && !force_h2
                && fallback_h2
                && last_stalled_conn_id.swap(conn_id, Ordering::AcqRel) != conn_id
            {
                let stalls = h3_stalls.fetch_add(1, Ordering::Relaxed) + 1;
                if stalls >= H3_STALL_FALLBACK_THRESHOLD {
                    let until = (start_instant.elapsed().as_millis() as u64)
                        .saturating_add(H3_DATA_STALL_COOLDOWN.as_millis() as u64);
                    h3_cooldown_until_ms.store(until, Ordering::Relaxed);
                    h3_stalls.store(0, Ordering::Relaxed);
                    warn!(
                        "rog-h3 QUIC {} stalled {} consecutive times after handshake; switching to HTTP/2 over TLS fallback for {}s",
                        authority,
                        stalls,
                        H3_DATA_STALL_COOLDOWN.as_secs()
                    );
                }
            }
        });

        let conn_guard: Arc<dyn Any + Send + Sync> = pooled.keep_alive.clone();

        match &mut pooled.conn {
            ActiveClientConn::H3(sender) => {
                let stream = sender.send_request(req).await.map_err(|e| {
                    io::Error::new(
                        ErrorKind::ConnectionReset,
                        format!("h3 send_request failed: {e}"),
                    )
                })?;
                let (send, recv) = stream.split();
                Ok((
                    ClientRecvBody::H3 {
                        stream: Some(recv),
                        headers_received: false,
                        eof_reached: false,
                        on_headers: Some(on_headers),
                        on_unresponsive: Some(on_unresponsive),
                        _conn_guard: Some(conn_guard.clone()),
                    },
                    ClientSendBody::new_h3(send, Some(conn_guard)),
                ))
            }
            ActiveClientConn::H2(sender) => {
                std::future::poll_fn(|cx| sender.poll_ready(cx))
                    .await
                    .map_err(|e| {
                        io::Error::new(
                            ErrorKind::ConnectionReset,
                            format!("h2 poll_ready failed: {e}"),
                        )
                    })?;
                let (resp_fut, send_stream) = sender.send_request(req, false).map_err(|e| {
                    io::Error::new(
                        ErrorKind::ConnectionReset,
                        format!("h2 send_request failed: {e}"),
                    )
                })?;
                Ok((
                    ClientRecvBody::H2 {
                        response_fut: Some(resp_fut),
                        body: None,
                        on_headers: Some(on_headers),
                        on_unresponsive: Some(on_unresponsive),
                        _conn_guard: Some(conn_guard.clone()),
                    },
                    ClientSendBody::new_h2(send_stream, Some(conn_guard)),
                ))
            }
        }
    }

    async fn clear_slot_if_same(&self, slot: &Arc<H3PoolSlot>, conn_id: u64) {
        let mut guard = slot.conn.lock().await;
        if guard.as_ref().map(|c| c.id) == Some(conn_id) {
            *guard = None;
        }
    }

    pub async fn open_bidi_stream(&self, path: &str) -> io::Result<(ClientRecvBody, ClientSendBody)> {
        let start = self.rr_index.fetch_add(1, Ordering::Relaxed) % self.pool.len();

        // Fast pass: reuse any unlocked, alive pooled slot without holding locks across I/O.
        for offset in 0..self.pool.len() {
            let slot = &self.pool[(start + offset) % self.pool.len()];
            let existing = {
                let mut guard = slot.conn.lock().await;
                if let Some(ref conn) = *guard {
                    if conn.is_alive() {
                        Some(conn.clone())
                    } else {
                        *guard = None;
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(mut conn) = existing {
                let conn_id = conn.id;
                if let Ok(pair) = self.try_open_on_conn(slot, &mut conn, path).await {
                    return Ok(pair);
                }
                self.clear_slot_if_same(slot, conn_id).await;
            }
        }

        // Slow pass: serialize connection setup on this shard only without holding `slot.conn`.
        let slot = &self.pool[start];
        let _connect_guard = slot.connect_lock.lock().await;
        let existing_after_lock = {
            let mut guard = slot.conn.lock().await;
            if let Some(ref conn) = *guard {
                if conn.is_alive() {
                    Some(conn.clone())
                } else {
                    *guard = None;
                    None
                }
            } else {
                None
            }
        };
        if let Some(mut conn) = existing_after_lock {
            let conn_id = conn.id;
            if let Ok(pair) = self.try_open_on_conn(slot, &mut conn, path).await {
                return Ok(pair);
            }
            self.clear_slot_if_same(slot, conn_id).await;
        }

        let mut fresh_conn = self.create_new_connection().await?;
        let pair = self.try_open_on_conn(slot, &mut fresh_conn, path).await?;
        *slot.conn.lock().await = Some(fresh_conn);
        Ok(pair)
    }

    pub async fn connect_tcp_stream(
        &self,
        dst_host: &str,
        dst_port: u16,
    ) -> io::Result<(ClientRecvBody, ClientSendBody)> {
        let (recv, mut send) = self.open_bidi_stream(H3_RAW_STREAM_PATH).await?;
        let hs_frame = encode_tcp_handshake_frame(&self.password, dst_host, dst_port, &[])?;
        send.send_raw_bytes(hs_frame).await?;
        Ok((recv, send))
    }

    pub async fn connect_udp_tunnel(
        &self,
        src_host: &str,
        src_port: u16,
    ) -> io::Result<(ClientRecvBody, ClientSendBody)> {
        let (recv, mut send) = self.open_bidi_stream(H3_RAW_UDP_PATH).await?;
        let hs_frame = encode_udp_handshake_frame(&self.password, src_host, src_port)?;
        send.send_raw_bytes(hs_frame).await?;
        Ok((recv, send))
    }
}

#[cfg(all(test, feature = "outbound-rog-h3"))]
mod tests {
    use super::*;
    use crate::app::dns_client::DnsClient;
    use std::sync::Arc;
    use tokio::sync::RwLock as TokioRwLock;

    fn dummy_dns_client() -> SyncDnsClient {
        let mut dns_cfg = crate::config::Dns::new();
        dns_cfg.servers.push("1.1.1.1".to_string());
        let mf = protobuf::MessageField::some(dns_cfg);
        Arc::new(TokioRwLock::new(DnsClient::new(&mf).unwrap()))
    }

    #[tokio::test]
    async fn test_rog_h3_scheme_h2_and_ping_watchdog() {
        // Silent H2c server that completes handshake then stops answering PINGs
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut h2_conn = h2::server::handshake(sock).await.unwrap();
            let _req = h2_conn.accept().await;
            // Intentionally drop driver / stop polling so PING times out
            std::future::pending::<()>().await;
        });

        let opts = ClientOptions::new(true, 1, 1, Some(true));
        let connector = RogH3Connector::new(
            format!("h2c://127.0.0.1"),
            port,
            "pw".to_string(),
            false,
            opts,
            dummy_dns_client(),
        )
        .unwrap();
        assert!(connector.force_h2);
        assert_eq!(connector.scheme, TransportScheme::HttpCleartext);

        let (_recv, _send) = connector
            .open_bidi_stream(H3_RAW_STREAM_PATH)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(2400)).await;
        let slot = connector.pool[0].conn.lock().await;
        if let Some(ref conn) = *slot {
            assert!(
                !conn.is_alive(),
                "timed-out h2 connection should be marked dead by PING watchdog"
            );
        }
    }

    #[tokio::test]
    async fn test_rog_h3_happy_eyeballs_fast_failover() {
        let certified =
            rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let cert_der = certified.cert.der().clone();
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()),
        );

        #[cfg(feature = "rustls-tls-aws-lc")]
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        #[cfg(not(feature = "rustls-tls-aws-lc"))]
        let provider = {
            #[allow(deprecated)]
            Arc::new(rustls::crypto::ring::default_provider())
        };
        let mut tls_srv = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        tls_srv.alpn_protocols = vec![b"h3".to_vec()];
        let quic_srv = quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(tls_srv).unwrap(),
        ));
        let server_ep = quinn::Endpoint::server(quic_srv, "127.0.0.1:0".parse().unwrap()).unwrap();
        let working_addr = server_ep.local_addr().unwrap();

        let _srv_task = tokio::spawn(async move {
            if let Some(incoming) = server_ep.accept().await {
                if let Ok(conn) = incoming.await {
                    let mut h3_conn: h3::server::Connection<h3_quinn::Connection, Bytes> =
                        h3::server::builder()
                            .build(h3_quinn::Connection::new(conn))
                            .await
                            .unwrap();
                    let _ = h3_conn.accept().await;
                    std::future::pending::<()>().await;
                }
            }
        });

        let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();

        let connector = RogH3Connector::new(
            "h3c://localhost".to_string(),
            working_addr.port(),
            "pw".to_string(),
            false,
            ClientOptions::default(),
            dummy_dns_client(),
        )
        .unwrap();

        let started = Instant::now();
        let (_conn, _qconn, _ep) = connector
            .establish_quinn_h3(&[blackhole_addr, working_addr])
            .await
            .expect("Happy Eyeballs should fail over to working QUIC address");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "Happy Eyeballs failover took too long: {:?}",
            started.elapsed()
        );
    }
}
