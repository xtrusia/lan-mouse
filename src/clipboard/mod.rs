//! Clipboard sharing over mutually authenticated TLS.
//!
//! One side listens, the other connects and drives the exchange. Both identify
//! each other by the certificate fingerprints that authorize input sharing.

mod sync;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::{
    io,
    net::{TcpListener, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use thiserror::Error;
use webrtc_dtls::crypto::Certificate;

use crate::{
    config::{ClipboardMode, Config},
    tls::{self, AuthorizedKeys},
};

const PROTOCOL: &[u8] = b"lan-mouse-clipboard/1";

const TEXT_LIMIT: usize = 8 * 1024 * 1024;
const PNG_LIMIT: usize = 16 * 1024 * 1024;
const MAX_DIMENSION: u32 = 16384;
const MAX_PIXELS: u64 = 32_000_000;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 8;

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Tls(#[from] rustls::Error),
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
    /// another application holds the clipboard, the operation can be retried
    #[error("clipboard busy")]
    Busy,
    #[error("unsupported clipboard content: {0}")]
    Invalid(&'static str),
    #[error("clipboard backend: {0}")]
    Backend(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Payload {
    Text(String),
    Png(Vec<u8>),
}

impl Payload {
    fn describe(&self) -> String {
        match self {
            Payload::Text(t) => format!("text, {} bytes", t.len()),
            Payload::Png(p) => format!("PNG, {} bytes", p.len()),
        }
    }

    fn validate(&self) -> Result<(), ClipboardError> {
        match self {
            Payload::Text(t) if t.len() > TEXT_LIMIT => {
                Err(ClipboardError::Invalid("text too large"))
            }
            Payload::Text(t) if t.contains('\0') => Err(ClipboardError::Invalid("embedded NUL")),
            Payload::Text(_) => Ok(()),
            Payload::Png(png) => png_dimensions(png).map(|_| ()),
        }
    }
}

/// Dimensions from the PNG header, rejecting sizes that are unsafe to decode.
fn png_dimensions(png: &[u8]) -> Result<(u32, u32), ClipboardError> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png.len() > PNG_LIMIT {
        return Err(ClipboardError::Invalid("image too large"));
    }
    if png.len() < 24 || !png.starts_with(SIGNATURE) {
        return Err(ClipboardError::Invalid("not a PNG"));
    }
    let field = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().expect("4 bytes"));
    let (width, height) = (field(16), field(20));
    check_dimensions(width, height)?;
    Ok((width, height))
}

fn check_dimensions(width: u32, height: u32) -> Result<(), ClipboardError> {
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(ClipboardError::Invalid("image dimensions"));
    }
    Ok(())
}

trait Clipboard {
    /// value that differs after every change of the clipboard
    fn sequence(&mut self) -> u64;
    /// `None` if the content is concealed, too large or of an unsupported type
    fn read(&mut self) -> Result<Option<Payload>, ClipboardError>;
    fn write(&mut self, payload: &Payload) -> Result<(), ClipboardError>;
}

#[cfg(target_os = "macos")]
fn system_clipboard() -> Result<impl Clipboard, ClipboardError> {
    Ok(macos::MacClipboard::general())
}

#[cfg(windows)]
fn system_clipboard() -> Result<impl Clipboard, ClipboardError> {
    windows::WindowsClipboard::new()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_clipboard() -> Result<sync::Unsupported, ClipboardError> {
    Err(ClipboardError::Backend(
        "clipboard sharing is not supported on this platform".into(),
    ))
}

/// Start clipboard sharing in the background, if it is configured.
pub(crate) fn start(
    config: &Config,
    cert: &Certificate,
    authorized: AuthorizedKeys,
) -> Result<(), ClipboardError> {
    match config.clipboard() {
        None => Ok(()),
        Some(ClipboardMode::Listen) => listen(config.port(), cert, authorized),
        Some(ClipboardMode::Connect) => config
            .clients()
            .iter()
            .filter(|client| client.active)
            .try_for_each(|client| connect(client.addresses(), cert, authorized.clone())),
    }
}

/// Run only clipboard sharing, as the user whose clipboard is shared.
#[cfg(windows)]
pub fn run_agent(
    config: &Config,
    args: crate::config::ClipboardAgentArgs,
) -> Result<(), ClipboardError> {
    let cert = crate::crypto::load_certificate(config.cert_path())
        .map_err(|e| ClipboardError::Backend(format!("{:?}: {e}", config.cert_path())))?;
    let authorized = args.fingerprints.into_iter().map(|f| (f, String::new()));
    let authorized = Arc::new(std::sync::RwLock::new(authorized.collect()));
    if let Some(port) = args.listen {
        listen(port, &cert, authorized)?;
    } else {
        for peer in args.peers {
            let addresses = peer.split(',').map(str::to_owned).collect();
            connect(addresses, &cert, authorized.clone())?;
        }
    }
    loop {
        thread::park();
    }
}

/// Accept clipboard connections from authorized peers.
fn listen(port: u16, cert: &Certificate, authorized: AuthorizedKeys) -> Result<(), ClipboardError> {
    let tls = tls::server_config(cert, Some(authorized), PROTOCOL)?;
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    log::info!("clipboard: listening on tcp port {port}");
    let connections = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("clipboard: accept: {e}");
                    thread::sleep(RETRY_INTERVAL);
                    continue;
                }
            };
            if connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                connections.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let (tls, connections) = (tls.clone(), connections.clone());
            thread::spawn(move || {
                if let Err(e) = serve_stream(stream, tls) {
                    log::info!("clipboard: connection ended: {e}");
                }
                connections.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(())
}

fn serve_stream(stream: TcpStream, tls: Arc<rustls::ServerConfig>) -> Result<(), ClipboardError> {
    let peer = stream.peer_addr()?;
    configure(&stream)?;
    let mut stream = rustls::StreamOwned::new(rustls::ServerConnection::new(tls)?, stream);
    tls::complete_handshake(&mut stream.conn, &mut stream.sock, PROTOCOL)?;
    log::info!("clipboard: {peer} connected");
    sync::serve(&mut stream, &mut system_clipboard()?)
}

/// Keep one clipboard connection to the first reachable address of a peer.
fn connect(
    addresses: Vec<String>,
    cert: &Certificate,
    authorized: AuthorizedKeys,
) -> Result<(), ClipboardError> {
    let tls = tls::client_config(cert, Some(authorized), PROTOCOL)?;
    thread::spawn(move || {
        let mut last_error = None;
        loop {
            let error = match dial(&addresses, &tls) {
                Ok(mut stream) => {
                    log::info!("clipboard: connected to {addresses:?}");
                    last_error = None;
                    system_clipboard()
                        .and_then(|mut clipboard| sync::drive(&mut stream, &mut clipboard))
                        .err()
                }
                Err(e) => Some(e),
            };
            // an offline peer is retried silently
            let error = error.map(|e| e.to_string());
            if error != last_error {
                log::info!(
                    "clipboard: {addresses:?} not connected: {}",
                    error.as_deref().unwrap_or("closed")
                );
                last_error = error;
            }
            thread::sleep(RETRY_INTERVAL);
        }
    });
    Ok(())
}

type ClientStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

fn dial(
    addresses: &[String],
    tls: &Arc<rustls::ClientConfig>,
) -> Result<ClientStream, ClipboardError> {
    let mut error = io::Error::new(io::ErrorKind::NotFound, "no address").into();
    for address in addresses {
        let resolved = match address.to_socket_addrs() {
            Ok(r) => r,
            Err(e) => {
                error = e.into();
                continue;
            }
        };
        for addr in resolved {
            let attempt = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
                .map_err(ClipboardError::from)
                .and_then(|stream| {
                    configure(&stream)?;
                    let name = tls::SERVER_NAME.try_into().expect("valid server name");
                    let conn = rustls::ClientConnection::new(tls.clone(), name)?;
                    let mut stream = rustls::StreamOwned::new(conn, stream);
                    tls::complete_handshake(&mut stream.conn, &mut stream.sock, PROTOCOL)?;
                    // the listener may still reject our certificate
                    sync::greet(&mut stream)?;
                    Ok(stream)
                });
            match attempt {
                Ok(stream) => return Ok(stream),
                Err(e) => error = e,
            }
        }
    }
    Err(error)
}

fn configure(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(width.to_be_bytes());
        png.extend(height.to_be_bytes());
        png
    }

    #[test]
    fn png_limits() {
        assert_eq!(png_dimensions(&png_header(32, 24)).unwrap(), (32, 24));
        for (width, height) in [(0, 1), (1, 0), (16385, 1), (1, 16385), (8000, 4001)] {
            assert!(png_dimensions(&png_header(width, height)).is_err());
        }
        assert!(png_dimensions(b"not a png, but long enough").is_err());
        let mut oversized = png_header(32, 24);
        oversized.resize(PNG_LIMIT + 1, 0);
        assert!(png_dimensions(&oversized).is_err());
    }

    #[test]
    fn text_limits() {
        assert!(Payload::Text("x".repeat(TEXT_LIMIT)).validate().is_ok());
        assert!(
            Payload::Text("x".repeat(TEXT_LIMIT + 1))
                .validate()
                .is_err()
        );
        assert!(Payload::Text("a\0b".into()).validate().is_err());
    }
}
