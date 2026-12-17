//! Clipboard exchange protocol.
//!
//! The connecting side sends one request per poll interval and the listening
//! side answers it, so both never transmit at the same time. If both clipboards
//! changed since the last exchange, the connecting side wins.

use std::{
    io::{Read, Write},
    thread,
    time::Duration,
};

use super::{Clipboard, ClipboardError, PNG_LIMIT, Payload, TEXT_LIMIT};

const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
enum Message {
    /// connection check
    Hello,
    /// request: nothing to send
    Poll,
    /// request or response: new clipboard content
    Content(Payload),
    /// response: nothing to send
    Unchanged,
    /// response: content was stored
    Applied,
    /// response: content could not be stored, send it again
    Busy,
    /// response: content is not acceptable
    Rejected,
}

impl Message {
    fn encode(&self) -> (u8, &[u8]) {
        match self {
            Message::Hello => (0, &[]),
            Message::Poll => (1, &[]),
            Message::Content(Payload::Text(t)) => (2, t.as_bytes()),
            Message::Content(Payload::Png(p)) => (3, p),
            Message::Unchanged => (4, &[]),
            Message::Applied => (5, &[]),
            Message::Busy => (6, &[]),
            Message::Rejected => (7, &[]),
        }
    }

    fn send(&self, stream: &mut impl Write) -> Result<(), ClipboardError> {
        let (kind, body) = self.encode();
        let len = u32::try_from(body.len()).expect("payload limits");
        stream.write_all(&[kind])?;
        stream.write_all(&len.to_be_bytes())?;
        stream.write_all(body)?;
        Ok(stream.flush()?)
    }

    fn receive(stream: &mut impl Read) -> Result<Self, ClipboardError> {
        let mut header = [0u8; 5];
        stream.read_exact(&mut header)?;
        let kind = header[0];
        let len = u32::from_be_bytes(header[1..].try_into().expect("4 bytes")) as usize;
        let limit = match kind {
            2 => TEXT_LIMIT,
            3 => PNG_LIMIT,
            _ => 0,
        };
        if len > limit {
            return Err(ClipboardError::Protocol("message too large"));
        }
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body)?;
        Ok(match kind {
            0 => Message::Hello,
            1 => Message::Poll,
            2 => Message::Content(Payload::Text(
                String::from_utf8(body).map_err(|_| ClipboardError::Protocol("invalid UTF-8"))?,
            )),
            3 => Message::Content(Payload::Png(body)),
            4 => Message::Unchanged,
            5 => Message::Applied,
            6 => Message::Busy,
            7 => Message::Rejected,
            _ => return Err(ClipboardError::Protocol("unknown message")),
        })
    }
}

/// A clipboard and the last state of it that the peer knows about.
struct Tracked<'a, C> {
    clipboard: &'a mut C,
    baseline: u64,
}

impl<'a, C: Clipboard> Tracked<'a, C> {
    /// existing content is not shared
    fn new(clipboard: &'a mut C) -> Self {
        let baseline = clipboard.sequence();
        Self {
            clipboard,
            baseline,
        }
    }

    /// content the peer does not know about and the sequence it was read at
    fn change(&mut self) -> Result<Option<(Payload, u64)>, ClipboardError> {
        let sequence = self.clipboard.sequence();
        if sequence == self.baseline {
            return Ok(None);
        }
        let content = match self.clipboard.read() {
            Err(ClipboardError::Busy) => return Ok(None),
            Err(ClipboardError::Invalid(reason)) => {
                log::info!("clipboard: not shared: {reason}");
                None
            }
            content => content?,
        };
        if self.clipboard.sequence() != sequence {
            // changed while reading, retry on the next poll
            return Ok(None);
        }
        if content.is_none() {
            self.baseline = sequence;
        }
        Ok(content.map(|content| (content, sequence)))
    }

    fn apply(&mut self, content: &Payload) -> Result<(), ClipboardError> {
        content.validate()?;
        self.clipboard.write(content)?;
        self.baseline = self.clipboard.sequence();
        log::info!("clipboard: received {}", content.describe());
        Ok(())
    }

    /// one request of the connecting side
    fn request(&mut self, stream: &mut (impl Read + Write)) -> Result<(), ClipboardError> {
        let observed = self.clipboard.sequence();
        let Some((content, sequence)) = self.change()? else {
            Message::Poll.send(stream)?;
            return match Message::receive(stream)? {
                Message::Unchanged => Ok(()),
                // content copied during the exchange is newer, keep it
                Message::Content(_) if self.clipboard.sequence() != observed => Ok(()),
                Message::Content(content) => match self.apply(&content) {
                    Err(e @ (ClipboardError::Busy | ClipboardError::Invalid(_))) => {
                        log::warn!("clipboard: dropped {}: {e}", content.describe());
                        Ok(())
                    }
                    result => result,
                },
                _ => Err(ClipboardError::Protocol("unexpected response")),
            };
        };
        let description = content.describe();
        Message::Content(content).send(stream)?;
        match Message::receive(stream)? {
            Message::Applied => log::info!("clipboard: sent {description}"),
            Message::Rejected => log::warn!("clipboard: peer rejected {description}"),
            Message::Busy => return Ok(()),
            _ => return Err(ClipboardError::Protocol("unexpected response")),
        }
        self.baseline = sequence;
        Ok(())
    }

    /// answer one request
    fn respond(&mut self, stream: &mut (impl Read + Write)) -> Result<(), ClipboardError> {
        match Message::receive(stream)? {
            Message::Hello => Message::Hello.send(stream),
            Message::Poll => {
                let Some((content, sequence)) = self.change()? else {
                    return Message::Unchanged.send(stream);
                };
                let description = content.describe();
                Message::Content(content).send(stream)?;
                self.baseline = sequence;
                log::info!("clipboard: sent {description}");
                Ok(())
            }
            Message::Content(content) => match self.apply(&content) {
                Ok(()) => Message::Applied.send(stream),
                Err(ClipboardError::Busy) => Message::Busy.send(stream),
                Err(ClipboardError::Invalid(reason)) => {
                    log::warn!("clipboard: rejected content: {reason}");
                    Message::Rejected.send(stream)
                }
                Err(e) => Err(e),
            },
            _ => Err(ClipboardError::Protocol("unexpected request")),
        }
    }
}

/// Check that the peer answers. A TLS client learns only from the first
/// response whether its own certificate was accepted.
pub(super) fn greet(stream: &mut (impl Read + Write)) -> Result<(), ClipboardError> {
    Message::Hello.send(stream)?;
    match Message::receive(stream)? {
        Message::Hello => Ok(()),
        _ => Err(ClipboardError::Protocol("unexpected greeting")),
    }
}

/// connecting side, returns only on errors
pub(super) fn drive(
    stream: &mut (impl Read + Write),
    clipboard: &mut impl Clipboard,
) -> Result<(), ClipboardError> {
    let mut tracked = Tracked::new(clipboard);
    loop {
        thread::sleep(POLL_INTERVAL);
        tracked.request(stream)?;
    }
}

/// listening side, returns only on errors
pub(super) fn serve(
    stream: &mut (impl Read + Write),
    clipboard: &mut impl Clipboard,
) -> Result<(), ClipboardError> {
    let mut tracked = Tracked::new(clipboard);
    loop {
        tracked.respond(stream)?;
    }
}

/// placeholder for platforms without a clipboard backend
#[cfg(not(any(target_os = "macos", windows)))]
pub(super) enum Unsupported {}

#[cfg(not(any(target_os = "macos", windows)))]
impl Clipboard for Unsupported {
    fn sequence(&mut self) -> u64 {
        match *self {}
    }
    fn read(&mut self) -> Result<Option<Payload>, ClipboardError> {
        match *self {}
    }
    fn write(&mut self, _: &Payload) -> Result<(), ClipboardError> {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{TcpListener, TcpStream},
        sync::{Arc, Mutex},
    };

    use webrtc_dtls::crypto::Certificate;

    use super::*;
    use crate::{
        clipboard::{AuthorizedKeys, PROTOCOL, configure, tls},
        crypto,
    };

    #[derive(Default)]
    struct State {
        sequence: u64,
        content: Option<Payload>,
        busy: bool,
        /// content that another application copies while we read
        copied_during_read: Option<Payload>,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn copy(&self, content: Payload) {
            let mut state = self.0.lock().unwrap();
            state.sequence += 1;
            state.content = Some(content);
        }
        fn content(&self) -> Option<Payload> {
            self.0.lock().unwrap().content.clone()
        }
    }

    impl Clipboard for Fake {
        fn sequence(&mut self) -> u64 {
            self.0.lock().unwrap().sequence
        }
        fn read(&mut self) -> Result<Option<Payload>, ClipboardError> {
            let mut state = self.0.lock().unwrap();
            if state.busy {
                return Err(ClipboardError::Busy);
            }
            let content = state.content.clone();
            if let Some(newer) = state.copied_during_read.take() {
                state.sequence += 1;
                state.content = Some(newer);
            }
            Ok(content)
        }
        fn write(&mut self, payload: &Payload) -> Result<(), ClipboardError> {
            if self.0.lock().unwrap().busy {
                return Err(ClipboardError::Busy);
            }
            self.copy(payload.clone());
            Ok(())
        }
    }

    fn text(t: &str) -> Payload {
        Payload::Text(t.into())
    }

    /// minimal header, the fake clipboard does not decode images
    fn png() -> Payload {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x20\0\0\0\x18".to_vec();
        png.resize(100_000, 7);
        Payload::Png(png)
    }

    fn generate() -> Certificate {
        Certificate::generate_self_signed(["ignored".to_owned()]).unwrap()
    }

    fn authorize(certs: &[&Certificate]) -> AuthorizedKeys {
        let keys = certs
            .iter()
            .map(|c| (crypto::certificate_fingerprint(c), "peer".to_owned()));
        Arc::new(std::sync::RwLock::new(keys.collect()))
    }

    type Client = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

    /// connect to a listener serving `remote`
    fn connect(
        remote: Fake,
        accepted: impl Fn(&Certificate, &Certificate) -> (AuthorizedKeys, AuthorizedKeys),
    ) -> Result<Client, ClipboardError> {
        let (ours, theirs) = (generate(), generate());
        let (we_accept, they_accept) = accepted(&ours, &theirs);
        let server = tls::server_config(&theirs, Some(they_accept), PROTOCOL)?;
        let client = tls::client_config(&ours, Some(we_accept), PROTOCOL)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let conn = rustls::ServerConnection::new(server).unwrap();
            let mut stream = rustls::StreamOwned::new(conn, stream);
            let mut remote = remote;
            tls::complete_handshake(&mut stream.conn, &mut stream.sock, PROTOCOL)?;
            serve(&mut stream, &mut remote)
        });
        let stream = TcpStream::connect(addr)?;
        configure(&stream)?;
        let name = tls::SERVER_NAME.try_into().unwrap();
        let conn = rustls::ClientConnection::new(client, name)?;
        let mut stream = rustls::StreamOwned::new(conn, stream);
        tls::complete_handshake(&mut stream.conn, &mut stream.sock, PROTOCOL)?;
        greet(&mut stream)?;
        Ok(stream)
    }

    fn connect_authorized(remote: &Fake) -> Client {
        connect(remote.clone(), |ours, theirs| {
            (authorize(&[theirs]), authorize(&[ours]))
        })
        .unwrap()
    }

    #[test]
    fn shares_changes_in_both_directions_once() {
        let (mut local, remote) = (Fake::default(), Fake::default());
        let mut stream = connect_authorized(&remote);
        let mut tracked = Tracked::new(&mut local);
        let local = tracked.clipboard.clone();
        let long = text(&"한글😀\n\r\t\"\\".repeat(100_000));
        for content in [long, png(), text("")] {
            local.copy(content.clone());
            tracked.request(&mut stream).unwrap();
            assert_eq!(remote.content(), Some(content));
        }
        for content in [text("from the peer"), png()] {
            remote.copy(content.clone());
            tracked.request(&mut stream).unwrap();
            assert_eq!(local.content(), Some(content));
        }
        // received content is not echoed
        let before = (local.clone().sequence(), remote.clone().sequence());
        for _ in 0..3 {
            tracked.request(&mut stream).unwrap();
        }
        assert_eq!(
            before,
            (local.clone().sequence(), remote.clone().sequence())
        );
    }

    #[test]
    fn existing_content_is_not_shared() {
        let (mut local, remote) = (Fake::default(), Fake::default());
        local.copy(text("old local"));
        remote.copy(text("old remote"));
        let mut stream = connect_authorized(&remote);
        let mut tracked = Tracked::new(&mut local);
        tracked.request(&mut stream).unwrap();
        assert_eq!(tracked.clipboard.content(), Some(text("old local")));
        assert_eq!(remote.content(), Some(text("old remote")));
    }

    #[test]
    fn connecting_side_wins_conflicts() {
        let (mut local, remote) = (Fake::default(), Fake::default());
        let mut stream = connect_authorized(&remote);
        let mut tracked = Tracked::new(&mut local);
        tracked.clipboard.copy(text("local"));
        remote.copy(text("remote"));
        for _ in 0..2 {
            tracked.request(&mut stream).unwrap();
        }
        assert_eq!(tracked.clipboard.content(), Some(text("local")));
        assert_eq!(remote.content(), Some(text("local")));
    }

    #[test]
    fn content_copied_while_reading_is_sent_next() {
        let (mut local, remote) = (Fake::default(), Fake::default());
        let mut stream = connect_authorized(&remote);
        let mut tracked = Tracked::new(&mut local);
        tracked.clipboard.copy(text("stale"));
        let state = tracked.clipboard.0.clone();
        state.lock().unwrap().copied_during_read = Some(text("newer"));
        tracked.request(&mut stream).unwrap();
        assert_eq!(remote.content(), None);
        tracked.request(&mut stream).unwrap();
        assert_eq!(remote.content(), Some(text("newer")));
    }

    #[test]
    fn busy_clipboards_are_retried() {
        let (mut local, remote) = (Fake::default(), Fake::default());
        let mut stream = connect_authorized(&remote);
        let mut tracked = Tracked::new(&mut local);
        let state = tracked.clipboard.0.clone();
        tracked.clipboard.copy(text("content"));
        for busy in [&state, &remote.0] {
            busy.lock().unwrap().busy = true;
            tracked.request(&mut stream).unwrap();
            assert_eq!(remote.content(), None);
            busy.lock().unwrap().busy = false;
        }
        tracked.request(&mut stream).unwrap();
        assert_eq!(remote.content(), Some(text("content")));
    }

    #[test]
    fn invalid_content_is_rejected_without_disconnecting() {
        let remote = Fake::default();
        let mut stream = connect_authorized(&remote);
        for invalid in [text("a\0b"), Payload::Png(vec![0; 32])] {
            Message::Content(invalid).send(&mut stream).unwrap();
            assert_eq!(Message::receive(&mut stream).unwrap(), Message::Rejected);
        }
        assert_eq!(remote.content(), None);
        greet(&mut stream).unwrap();
    }

    #[test]
    fn oversized_messages_are_refused() {
        for (kind, limit) in [(2u8, TEXT_LIMIT), (3, PNG_LIMIT), (1, 0)] {
            let mut message = vec![kind];
            message.extend((limit as u32 + 1).to_be_bytes());
            assert!(matches!(
                Message::receive(&mut message.as_slice()),
                Err(ClipboardError::Protocol(_))
            ));
        }
    }

    #[test]
    fn unauthorized_peers_are_rejected() {
        // the listener does not know us
        assert!(
            connect(Fake::default(), |_, theirs| {
                (authorize(&[theirs]), authorize(&[]))
            })
            .is_err()
        );
        // we do not know the listener
        assert!(
            connect(Fake::default(), |ours, _| (
                authorize(&[]),
                authorize(&[ours])
            ))
            .is_err()
        );
    }
}
