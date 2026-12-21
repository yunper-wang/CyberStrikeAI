use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::serve::{IncomingStream, Listener};
use axum_server::tls_rustls::RustlsConfig;
use rcgen::generate_simple_self_signed;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::config::ServerConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsSelection {
    Off,
    Files,
    SelfSigned,
}

pub fn select_tls(
    config: &ServerConfig,
    force_https: bool,
    force_http: bool,
) -> Result<TlsSelection, String> {
    if force_https && force_http {
        return Err("--http and --https cannot be used together".into());
    }
    if force_http {
        return Ok(TlsSelection::Off);
    }
    let cert = config.tls_cert_path.trim();
    let key = config.tls_key_path.trim();
    let has_cert = !cert.is_empty();
    let has_key = !key.is_empty();
    if has_cert != has_key {
        return Err("tls_cert_path and tls_key_path must be configured together".into());
    }
    if has_cert && has_key {
        return Ok(TlsSelection::Files);
    }
    if force_https || config.tls_auto_self_sign {
        return Ok(TlsSelection::SelfSigned);
    }
    if config.tls_enabled {
        return Err(
            "TLS is enabled but neither a certificate pair nor tls_auto_self_sign was configured"
                .into(),
        );
    }
    Ok(TlsSelection::Off)
}

pub async fn prepare_tls(
    config: &ServerConfig,
    config_path: &Path,
    force_https: bool,
    force_http: bool,
) -> Result<Option<RustlsConfig>, String> {
    install_rustls_provider();
    match select_tls(config, force_https, force_http)? {
        TlsSelection::Off => Ok(None),
        TlsSelection::Files => {
            let rustls = RustlsConfig::from_pem_file(
                config.tls_cert_path.trim(),
                config.tls_key_path.trim(),
            )
            .await
            .map_err(|error| {
                format!(
                    "failed to load TLS certificate pair ({} / {}): {error}",
                    config.tls_cert_path.trim(),
                    config.tls_key_path.trim()
                )
            })?;
            Ok(Some(rustls))
        }
        TlsSelection::SelfSigned => {
            let (cert_path, key_path) = ensure_self_signed_pair(config_path).map_err(|error| {
                format!(
                    "failed to prepare self-signed TLS certificate under {}: {error}",
                    config_path.display()
                )
            })?;
            let rustls = RustlsConfig::from_pem_file(&cert_path, &key_path)
                .await
                .map_err(|error| {
                    format!(
                        "failed to load self-signed TLS certificate {}: {error}",
                        cert_path.display()
                    )
                })?;
            Ok(Some(rustls))
        }
    }
}

#[allow(deprecated)]
fn install_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn ensure_self_signed_pair(config_path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let base = config_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = base.join("data").join("tls");
    let cert_path = directory.join("self-signed.pem");
    let key_path = directory.join("self-signed.key");
    if cert_path.is_file() && key_path.is_file() {
        return Ok((cert_path, key_path));
    }
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("failed to create {}: {error}", directory.display()))?;
    let subject_alt_names = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    let generated = generate_simple_self_signed(subject_alt_names)
        .map_err(|error| format!("certificate generation failed: {error}"))?;
    let cert_pem = generated.cert.pem();
    let key_pem = generated.key_pair.serialize_pem();
    atomic_write(&cert_path, cert_pem.as_bytes())?;
    atomic_write(&key_path, key_pem.as_bytes())?;
    restrict_key_permissions(&key_path)?;
    Ok((cert_path, key_path))
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!(
        "{}.{}.tmp",
        path.extension()
            .and_then(|value| value.to_str())
            .unwrap_or("file"),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&temporary, contents)
        .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("failed to publish {}: {error}", path.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_key_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("failed to restrict {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn restrict_key_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

pub const TLS_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct ConnectionSecurity {
    pub peer: std::net::SocketAddr,
    pub tls: bool,
}

pub enum MixedStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::server::TlsStream<TcpStream>>),
}

impl AsyncRead for MixedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buffer),
        }
    }
}

impl AsyncWrite for MixedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

pub struct MultiplexListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl MultiplexListener {
    pub fn new(listener: TcpListener, rustls: RustlsConfig) -> Self {
        Self {
            listener,
            acceptor: TlsAcceptor::from(rustls.get_inner()),
        }
    }
}

impl Listener for MultiplexListener {
    type Io = MixedStream;
    type Addr = ConnectionSecurity;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, peer) = match self.listener.accept().await {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("main listener accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let mut first = [0u8; 1];
            let peeked =
                tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut first)).await;
            match peeked {
                Ok(Ok(1)) if first[0] == 0x16 => {
                    match tokio::time::timeout(
                        Duration::from_secs(15),
                        self.acceptor.accept(stream),
                    )
                    .await
                    {
                        Ok(Ok(stream)) => {
                            return (
                                MixedStream::Tls(Box::new(stream)),
                                ConnectionSecurity { peer, tls: true },
                            );
                        }
                        Ok(Err(error)) => {
                            eprintln!("TLS handshake failed from {peer}: {error}");
                        }
                        Err(_) => {
                            eprintln!("TLS handshake timed out from {peer}");
                        }
                    }
                }
                Ok(Ok(1)) => {
                    return (
                        MixedStream::Plain(stream),
                        ConnectionSecurity { peer, tls: false },
                    );
                }
                Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener
            .local_addr()
            .map(|peer| ConnectionSecurity { peer, tls: true })
    }
}

impl axum::extract::connect_info::Connected<IncomingStream<'_, MultiplexListener>>
    for ConnectionSecurity
{
    fn connect_info(stream: IncomingStream<'_, MultiplexListener>) -> Self {
        stream.remote_addr().clone()
    }
}

pub fn https_redirect_router(router: Router, https_port: u16) -> Router {
    router.layer(middleware::from_fn_with_state(
        https_port,
        redirect_http_to_https,
    ))
}

async fn redirect_http_to_https(
    axum::extract::State(https_port): axum::extract::State<u16>,
    ConnectInfo(connection): ConnectInfo<ConnectionSecurity>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if connection.tls {
        return next.run(request).await;
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let path = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    match build_https_redirect_url(host, path, https_port) {
        Ok(target) => (
            StatusCode::PERMANENT_REDIRECT,
            [(header::LOCATION, target)],
            Body::empty(),
        )
            .into_response(),
        Err(message) => (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            Body::from(message),
        )
            .into_response(),
    }
}

fn build_https_redirect_url(host: &str, path: &str, https_port: u16) -> Result<String, String> {
    let host = host.trim();
    if host.is_empty() || host.contains(['/', '\\', '@', '?', '#']) {
        return Err("invalid Host header".into());
    }
    let host_only = if host.starts_with('[') {
        let end = host
            .find(']')
            .ok_or_else(|| "invalid IPv6 Host header".to_owned())?;
        &host[..=end]
    } else {
        host.split(':').next().unwrap_or(host)
    };
    if host_only.is_empty() {
        return Err("invalid Host header".into());
    }
    let path = if path.starts_with('/') { path } else { "/" };
    let authority = if https_port == 443 {
        host_only.to_owned()
    } else {
        format!("{host_only}:{https_port}")
    };
    Ok(format!("https://{authority}{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_selection_honors_cli_overrides_and_validates_pairs() {
        let mut config = ServerConfig::default();
        assert_eq!(
            select_tls(&config, false, false).unwrap(),
            TlsSelection::Off
        );
        assert_eq!(
            select_tls(&config, true, false).unwrap(),
            TlsSelection::SelfSigned
        );
        config.tls_enabled = true;
        assert!(select_tls(&config, false, false).is_err());
        assert_eq!(select_tls(&config, false, true).unwrap(), TlsSelection::Off);
        assert!(select_tls(&config, true, true).is_err());
        config.tls_cert_path = "cert.pem".into();
        assert!(select_tls(&config, false, false).is_err());
        config.tls_key_path = "key.pem".into();
        assert_eq!(
            select_tls(&config, false, false).unwrap(),
            TlsSelection::Files
        );
    }

    #[tokio::test]
    async fn self_signed_pair_is_created_and_reused() {
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("config.yaml");
        let (cert, key) = ensure_self_signed_pair(&config_path).unwrap();
        assert!(cert.is_file());
        assert!(key.is_file());
        let first_cert = std::fs::read(&cert).unwrap();
        let (cert_again, key_again) = ensure_self_signed_pair(&config_path).unwrap();
        assert_eq!(cert, cert_again);
        assert_eq!(key, key_again);
        assert_eq!(first_cert, std::fs::read(cert_again).unwrap());
        let config = ServerConfig {
            tls_auto_self_sign: true,
            ..ServerConfig::default()
        };
        assert!(
            prepare_tls(&config, &config_path, false, false)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn https_redirect_target_preserves_path_and_replaces_port() {
        assert_eq!(
            build_https_redirect_url("example.com:8080", "/api?x=1", 8443).unwrap(),
            "https://example.com:8443/api?x=1"
        );
        assert_eq!(
            build_https_redirect_url("example.com", "/", 443).unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            build_https_redirect_url("[::1]:8080", "/health", 8443).unwrap(),
            "https://[::1]:8443/health"
        );
        assert!(build_https_redirect_url("evil.com/path", "/", 8443).is_err());
    }

    #[tokio::test]
    async fn multiplex_listener_redirects_http_and_serves_https_on_one_port() {
        let directory = tempfile::tempdir().unwrap();
        let (cert, key) = ensure_self_signed_pair(&directory.path().join("config.yaml")).unwrap();
        install_rustls_provider();
        let rustls = RustlsConfig::from_pem_file(&cert, &key).await.unwrap();
        let standard = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        standard.set_nonblocking(true).unwrap();
        let port = standard.local_addr().unwrap().port();
        let listener = TcpListener::from_std(standard).unwrap();
        let listener = MultiplexListener::new(listener, rustls);
        let router = https_redirect_router(
            Router::new().route("/health", axum::routing::get(|| async { "ok" })),
            port,
        );
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<ConnectionSecurity>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let response = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            &format!("https://127.0.0.1:{port}/health")
        );

        let tls_client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap();
        let response = tls_client
            .get(format!("https://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), "ok");

        let _ = shutdown_tx.send(());
        server.await.unwrap();
    }
}
