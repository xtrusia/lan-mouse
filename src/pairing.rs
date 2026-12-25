//! Pairing of two devices on the local network.
//!
//! By default Windows sends beacons and opens the connection, while a Mac
//! answers. For two Windows PCs, one listens during setup instead. Both devices
//! show a code that depends on both certificates. They accept each other after
//! both users have confirmed that the codes are equal.
//!
//! The setup windows run this as a child process. It reads one JSON [`Command`]
//! per line from stdin and writes one JSON [`Event`] per line to stdout. It ends
//! when stdin is closed.

use std::{
    collections::{HashMap, HashSet},
    io::{self, BufRead, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    ops::DerefMut,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use lan_mouse_ipc::Position;
use rustls::{ConnectionCommon, SideData, crypto::ring};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;
use webrtc_dtls::crypto::Certificate;
use webrtc_util::ifaces::ifaces;

use crate::{
    config::Config,
    crypto,
    tls::{self, SERVER_NAME},
};

const PORT: u16 = 4243;
const PROTOCOL: &[u8] = b"lan-mouse-pairing/1";

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const BEACON_INTERVAL: Duration = Duration::from_secs(1);
const DEVICE_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(180);

const MESSAGE_LIMIT: usize = 4096;
const NAME_LIMIT: usize = 40;

#[derive(Debug, Error)]
pub enum PairingError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Certificate(#[from] crypto::Error),
    #[error(transparent)]
    Tls(#[from] rustls::Error),
}

#[derive(clap::Args, Clone, Debug, Eq, PartialEq)]
pub struct PairArgs {
    /// name that the other device shows
    #[arg(long)]
    name: String,
    /// accept pairing requests from another Windows PC
    #[cfg_attr(windows, arg(long))]
    #[cfg_attr(not(windows), arg(skip = true))]
    listen: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Command {
    /// connect to the device with this id
    Connect(String),
    /// look for a device at this address (Windows only)
    Find(Ipv4Addr),
    /// The codes are equal. The device that asked for the connection also sends
    /// the position of the other one.
    Accept(Option<Position>),
    Cancel,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    /// addresses of this device, the preferred one first
    Ready(Vec<Ipv4Addr>),
    /// all devices that can be connected
    Devices(Vec<Device>),
    /// macOS denies access to the local network
    Blocked,
    Code {
        code: String,
        name: String,
        /// this device has to send the position
        choose_position: bool,
    },
    Paired(Peer),
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Device {
    id: String,
    name: String,
    address: IpAddr,
}

#[derive(Debug, Serialize)]
struct Peer {
    name: String,
    fingerprint: String,
    addresses: Vec<IpAddr>,
    /// position of the other device
    position: Position,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    /// the other device did not answer
    Unreachable,
    /// the other user did not accept
    Rejected,
    Timeout,
    /// the connection was lost or the other side violated the protocol
    Connection,
}

/// UDP message of both sides
#[derive(Debug, Deserialize, Serialize)]
struct Beacon {
    protocol: String,
    /// certificate fingerprint of the sender
    id: String,
    name: String,
    /// the receiver should open a connection
    call: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// wait for beacons and connections
    Listen,
    /// send beacons and open connections
    Dial,
}

enum Input {
    Command(Command),
    Closed,
    Session(SessionEvent),
}

impl PairArgs {
    fn role(&self) -> Role {
        if self.listen {
            Role::Listen
        } else {
            Role::Dial
        }
    }
}

pub fn run(config: &Config, args: PairArgs) -> Result<(), PairingError> {
    let role = args.role();
    let cert = crypto::load_or_generate_key_and_cert(config.cert_path())?;
    let (inputs, receiver) = mpsc::channel();
    let commands = inputs.clone();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(command) => {
                    let _ = commands.send(Input::Command(command));
                }
                Err(e) => log::warn!("invalid command: {e}"),
            }
        }
        let _ = commands.send(Input::Closed);
    });
    let name = printable(&args.name);
    let mut pairing = Pairing::new(role, Arc::new(cert), name, PORT, inputs)?;
    emit(&Event::Ready(local_addresses()));
    pairing.run(receiver, emit)
}

fn emit(event: &Event) {
    let mut stdout = io::stdout().lock();
    let line = serde_json::to_string(event).expect("valid json");
    // stdin is closed as well if the window is gone
    let _ = writeln!(stdout, "{line}").and_then(|_| stdout.flush());
}

/// Names come from other devices and end up in windows and command lines.
fn printable(name: &str) -> String {
    let allowed = |c: &char| c.is_alphanumeric() || " -_.()’".contains(*c);
    let name: String = name.chars().filter(allowed).take(NAME_LIMIT).collect();
    // not an option of a command
    name.trim_matches([' ', '-']).to_owned()
}

/// addresses of this device, the one of the default route first
fn local_addresses() -> Vec<Ipv4Addr> {
    let preferred = UdpSocket::bind("0.0.0.0:0").and_then(|s| {
        // selects a route, but sends nothing
        s.connect("192.0.2.1:9")?;
        s.local_addr()
    });
    let preferred = preferred.ok().map(|a| a.ip());
    let interfaces = ifaces().unwrap_or_default();
    let all = interfaces.iter().filter_map(|i| i.addr).map(|a| a.ip());
    let mut addresses: Vec<Ipv4Addr> = vec![];
    for ip in preferred.into_iter().chain(all) {
        let IpAddr::V4(ip) = ip else { continue };
        if !ip.is_loopback() && !ip.is_link_local() && !addresses.contains(&ip) {
            addresses.push(ip);
        }
    }
    addresses
}

struct Found {
    name: String,
    /// in the order of their discovery
    addresses: Vec<IpAddr>,
    last_seen: Instant,
}

struct Pairing {
    role: Role,
    cert: Arc<Certificate>,
    id: String,
    name: String,
    port: u16,
    /// one socket per address if this device sends the beacons
    sockets: Vec<UdpSocket>,
    listener: Option<TcpListener>,
    /// addresses that the user entered
    targets: HashSet<Ipv4Addr>,
    found: HashMap<String, Found>,
    /// device that should connect to this one, and when the user asked for it
    calling: Option<(String, Instant)>,
    /// device to connect to after the running session
    next: Option<String>,
    /// decisions of the user for the running session
    session: Option<Sender<Decision>>,
    /// The user knows about the session. Failures of other connections are not shown.
    visible: bool,
    inputs: Sender<Input>,
}

impl Pairing {
    fn new(
        role: Role,
        cert: Arc<Certificate>,
        name: String,
        port: u16,
        inputs: Sender<Input>,
    ) -> io::Result<Self> {
        let mut sockets = vec![];
        let mut listener = None;
        match role {
            Role::Listen => {
                sockets.push(UdpSocket::bind(("0.0.0.0", port))?);
                let tcp = TcpListener::bind(("0.0.0.0", port))?;
                tcp.set_nonblocking(true)?;
                listener = Some(tcp);
            }
            Role::Dial => {
                // a broadcast leaves through the interface of its source address only
                sockets.push(UdpSocket::bind("0.0.0.0:0")?);
                for address in local_addresses() {
                    match UdpSocket::bind((address, 0)) {
                        Ok(socket) => sockets.push(socket),
                        Err(e) => log::warn!("{address}: {e}"),
                    }
                }
            }
        }
        for socket in &sockets {
            socket.set_broadcast(true)?;
            socket.set_nonblocking(true)?;
        }
        Ok(Self {
            role,
            id: crypto::certificate_fingerprint(&cert),
            cert,
            name,
            port,
            sockets,
            listener,
            targets: HashSet::new(),
            found: HashMap::new(),
            calling: None,
            next: None,
            session: None,
            visible: false,
            inputs,
        })
    }

    fn run(&mut self, inputs: Receiver<Input>, emit: impl Fn(&Event)) -> Result<(), PairingError> {
        let mut last_beacon: Option<Instant> = None;
        let mut blocked = false;
        let mut devices = vec![];
        loop {
            match inputs.recv_timeout(POLL_INTERVAL) {
                Ok(Input::Command(command)) => self.handle_command(command, &emit),
                Ok(Input::Session(event)) => self.handle_session(event, &emit),
                Ok(Input::Closed) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.receive_beacons();
            self.accept_connection()?;
            if last_beacon.is_none_or(|t| t.elapsed() >= BEACON_INTERVAL) {
                last_beacon = Some(Instant::now());
                let denied = self.send_beacons();
                if denied && !blocked {
                    emit(&Event::Blocked);
                }
                blocked = denied;
            }
            if (self.calling.as_ref()).is_some_and(|(_, since)| since.elapsed() > CALL_TIMEOUT) {
                self.calling = None;
                emit(&Event::Failed(Failure::Unreachable));
            }
            self.found
                .retain(|_, found| found.last_seen.elapsed() < DEVICE_TIMEOUT);
            let current = self.devices();
            if devices != current {
                emit(&Event::Devices(current.clone()));
                devices = current;
            }
        }
    }

    fn devices(&self) -> Vec<Device> {
        let mut devices: Vec<_> = self
            .found
            .iter()
            .map(|(id, found)| Device {
                id: id.clone(),
                name: found.name.clone(),
                address: found.addresses[0],
            })
            .collect();
        devices.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        devices
    }

    fn handle_command(&mut self, command: Command, emit: &impl Fn(&Event)) {
        match command {
            Command::Find(address) => {
                self.targets.insert(address);
            }
            // a canceled session may not have ended yet
            Command::Connect(id) if self.session.is_some() => self.next = Some(id),
            Command::Connect(id) => match self.role {
                Role::Listen => self.calling = Some((id, Instant::now())),
                Role::Dial => match self.found.get(&id) {
                    Some(found) => self.dial(found.addresses.clone(), true),
                    None => emit(&Event::Failed(Failure::Unreachable)),
                },
            },
            Command::Accept(position) => self.decide(Decision {
                accept: true,
                position,
            }),
            Command::Cancel => {
                self.calling = None;
                self.next = None;
                self.decide(Decision {
                    accept: false,
                    position: None,
                });
            }
        }
    }

    fn decide(&self, decision: Decision) {
        if let Some(session) = &self.session {
            let _ = session.send(decision);
        }
    }

    fn handle_session(&mut self, event: SessionEvent, emit: &impl Fn(&Event)) {
        match event {
            SessionEvent::Code {
                code,
                name,
                choose_position,
            } => {
                self.visible = true;
                self.next = None;
                emit(&Event::Code {
                    code,
                    name,
                    choose_position,
                });
            }
            SessionEvent::Ended(result) => {
                self.session = None;
                match result {
                    Ok(Some(mut peer)) => {
                        // Others can fake beacons, but not the addresses sent by the peer.
                        // Beacons show which of these are in the same network.
                        let connected = peer.addresses[0];
                        let found = self.found.get(&peer.fingerprint);
                        peer.addresses.retain(|address| {
                            *address == connected
                                || found.is_some_and(|f| f.addresses.contains(address))
                        });
                        emit(&Event::Paired(peer));
                    }
                    // canceled by the user
                    Ok(None) => {
                        if let Some(id) = self.next.take() {
                            self.handle_command(Command::Connect(id), emit);
                        }
                    }
                    Err(failure) if self.visible => emit(&Event::Failed(failure)),
                    Err(_) => {}
                }
            }
        }
    }

    /// returns whether the system denies access to the local network
    fn send_beacons(&self) -> bool {
        match self.role {
            Role::Listen => {
                // Nobody receives this message to the discard port. It makes macOS
                // ask for local network access, which is also needed to receive beacons.
                let result = self.sockets[0].send_to(&[], (Ipv4Addr::BROADCAST, 9));
                result.is_err_and(|e| e.kind() == io::ErrorKind::HostUnreachable)
            }
            Role::Dial => {
                let beacon = self.beacon(false);
                let (any, bound) = self.sockets.split_first().expect("socket");
                for address in &self.targets {
                    let _ = any.send_to(&beacon, (*address, self.port));
                }
                for socket in bound {
                    // fails for interfaces without a connection
                    let _ = socket.send_to(&beacon, (Ipv4Addr::BROADCAST, self.port));
                }
                false
            }
        }
    }

    fn beacon(&self, call: bool) -> Vec<u8> {
        serde_json::to_vec(&Beacon {
            protocol: String::from_utf8_lossy(PROTOCOL).into(),
            id: self.id.clone(),
            name: self.name.clone(),
            call,
        })
        .expect("valid json")
    }

    fn receive_beacons(&mut self) {
        let mut buffer = [0; MESSAGE_LIMIT];
        let mut received = vec![];
        for (index, socket) in self.sockets.iter().enumerate() {
            loop {
                match socket.recv_from(&mut buffer) {
                    Ok((len, from)) => {
                        if let Ok(beacon) = serde_json::from_slice::<Beacon>(&buffer[..len]) {
                            received.push((index, from, beacon));
                        }
                    }
                    // Windows reports unreachable destinations of earlier messages
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                    Err(_) => break,
                }
            }
        }
        for (index, from, beacon) in received {
            if beacon.protocol.as_bytes() == PROTOCOL {
                self.handle_beacon(index, from, beacon);
            }
        }
    }

    fn handle_beacon(&mut self, socket: usize, from: SocketAddr, beacon: Beacon) {
        let found = self.found.entry(beacon.id.clone()).or_insert(Found {
            name: String::new(),
            addresses: vec![],
            last_seen: Instant::now(),
        });
        found.name = printable(&beacon.name);
        found.last_seen = Instant::now();
        if !found.addresses.contains(&from.ip()) {
            found.addresses.push(from.ip());
        }
        let addresses = found.addresses.clone();
        match self.role {
            Role::Listen => {
                let call = self
                    .calling
                    .as_ref()
                    .is_some_and(|(id, _)| *id == beacon.id);
                let _ = self.sockets[socket].send_to(&self.beacon(call), from);
            }
            Role::Dial if beacon.call && self.session.is_none() => self.dial(addresses, false),
            Role::Dial => {}
        }
    }

    fn accept_connection(&mut self) -> io::Result<()> {
        let Some(listener) = &self.listener else {
            return Ok(());
        };
        let Ok((stream, _)) = listener.accept() else {
            return Ok(());
        };
        // only one connection at a time
        if self.session.is_none() {
            self.visible = self.calling.take().is_some();
            stream.set_nonblocking(false)?;
            let (cert, name) = (self.cert.clone(), self.name.clone());
            self.start_session(move |io| Session::accept(stream, &cert)?.serve(&name, io));
        }
        Ok(())
    }

    /// `choose_position`: the user of this device asked for the connection
    fn dial(&mut self, addresses: Vec<IpAddr>, choose_position: bool) {
        let (cert, name, port) = (self.cert.clone(), self.name.clone(), self.port);
        self.visible = true;
        self.start_session(move |io| {
            Session::dial(&addresses, port, &cert)?.request(&name, choose_position, io)
        });
    }

    fn start_session(
        &mut self,
        session: impl FnOnce(&SessionIo) -> Result<Option<Peer>, Failure> + Send + 'static,
    ) {
        let (sender, decisions) = mpsc::channel();
        self.session = Some(sender);
        let inputs = self.inputs.clone();
        thread::spawn(move || {
            let io = SessionIo { decisions, inputs };
            let result = session(&io);
            let _ = io.inputs.send(Input::Session(SessionEvent::Ended(result)));
        });
    }
}

enum SessionEvent {
    Code {
        code: String,
        name: String,
        choose_position: bool,
    },
    /// `None` if the user of this device canceled
    Ended(Result<Option<Peer>, Failure>),
}

struct SessionIo {
    decisions: Receiver<Decision>,
    inputs: Sender<Input>,
}

type Nonce = [u8; 32];

#[derive(Deserialize, Serialize)]
struct Request {
    name: String,
    /// of the sender
    addresses: Vec<Ipv4Addr>,
    choose_position: bool,
    /// commitment to the nonce, which is revealed after the answer
    commitment: Nonce,
}

#[derive(Deserialize, Serialize)]
struct Answer {
    name: String,
    /// of the sender
    addresses: Vec<Ipv4Addr>,
    nonce: Nonce,
}

#[derive(Deserialize, Serialize)]
struct Reveal {
    nonce: Nonce,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Decision {
    accept: bool,
    /// position of the receiver, if the sender chooses it
    position: Option<Position>,
}

fn nonce() -> Nonce {
    let mut nonce = [0; 32];
    let random = ring::default_provider().secure_random;
    random.fill(&mut nonce).expect("system random numbers");
    nonce
}

fn commitment(nonce: &Nonce) -> Nonce {
    let mut hash = Sha256::new();
    hash.update(PROTOCOL);
    hash.update(nonce);
    hash.finalize().into()
}

/// Six digits that are equal on both devices unless somebody relays the connection.
///
/// The nonces prevent that a relay searches for certificates with equal codes: it
/// has to choose its own nonces before it learns those of the devices.
fn confirmation_code(dialer: (&str, &Nonce), listener: (&str, &Nonce)) -> String {
    let mut hash = Sha256::new();
    hash.update(PROTOCOL);
    for (fingerprint, nonce) in [dialer, listener] {
        hash.update(fingerprint);
        hash.update(nonce);
    }
    let hash = hash.finalize();
    let number = u32::from_be_bytes(hash[..4].try_into().expect("4 bytes"));
    format!("{:06}", number % 1_000_000)
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// connection to a device that is not trusted yet
struct Session {
    stream: Box<dyn Stream>,
    /// received data that is not handled yet
    buffer: Vec<u8>,
    /// certificate fingerprints
    own: String,
    peer: String,
    /// of the peer, the one of this connection first
    addresses: Vec<IpAddr>,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        log::info!("pairing: {e}");
        Failure::Connection
    }
}

impl From<rustls::Error> for Failure {
    fn from(e: rustls::Error) -> Self {
        io::Error::other(e).into()
    }
}

impl Session {
    fn accept(stream: TcpStream, cert: &Certificate) -> Result<Self, Failure> {
        let config = tls::server_config(cert, None, PROTOCOL)?;
        Self::new(rustls::ServerConnection::new(config)?, stream, cert)
    }

    fn dial(addresses: &[IpAddr], port: u16, cert: &Certificate) -> Result<Self, Failure> {
        let connect = |ip: &IpAddr| TcpStream::connect_timeout(&(*ip, port).into(), IO_TIMEOUT);
        let stream = addresses
            .iter()
            .find_map(|ip| connect(ip).ok())
            .ok_or(Failure::Unreachable)?;
        let config = tls::client_config(cert, None, PROTOCOL)?;
        let name = SERVER_NAME.try_into().expect("valid server name");
        Self::new(rustls::ClientConnection::new(config, name)?, stream, cert)
    }

    fn new<S: SideData + 'static>(
        mut conn: impl DerefMut<Target = ConnectionCommon<S>> + 'static,
        mut stream: TcpStream,
        cert: &Certificate,
    ) -> Result<Self, Failure> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        tls::complete_handshake(&mut conn, &mut stream, PROTOCOL)?;
        // from now on reading only polls
        stream.set_read_timeout(Some(POLL_INTERVAL))?;
        let peer = conn.peer_certificates().and_then(<[_]>::first);
        Ok(Self {
            own: crypto::certificate_fingerprint(cert),
            peer: crypto::generate_fingerprint(peer.ok_or(Failure::Connection)?),
            addresses: vec![stream.peer_addr()?.ip()],
            stream: Box::new(rustls::StreamOwned::new(conn, stream)),
            buffer: vec![],
        })
    }

    /// side that opened the connection
    fn request(
        mut self,
        name: &str,
        choose_position: bool,
        io: &SessionIo,
    ) -> Result<Option<Peer>, Failure> {
        let nonce = nonce();
        self.send(&Request {
            name: name.into(),
            addresses: local_addresses(),
            choose_position,
            commitment: commitment(&nonce),
        })?;
        let answer: Answer = self.receive()?;
        self.send(&Reveal { nonce })?;
        let code = confirmation_code((&self.own, &nonce), (&self.peer, &answer.nonce));
        self.add_addresses(answer.addresses);
        self.confirm(code, &answer.name, choose_position, io)
    }

    /// side that accepted the connection
    fn serve(mut self, name: &str, io: &SessionIo) -> Result<Option<Peer>, Failure> {
        let request: Request = self.receive()?;
        let nonce = nonce();
        self.send(&Answer {
            name: name.into(),
            addresses: local_addresses(),
            nonce,
        })?;
        let reveal: Reveal = self.receive()?;
        if commitment(&reveal.nonce) != request.commitment {
            return Err(Failure::Connection);
        }
        let code = confirmation_code((&self.peer, &reveal.nonce), (&self.own, &nonce));
        self.add_addresses(request.addresses);
        self.confirm(code, &request.name, !request.choose_position, io)
    }

    fn add_addresses(&mut self, addresses: Vec<Ipv4Addr>) {
        for address in addresses.into_iter().map(IpAddr::V4) {
            if !self.addresses.contains(&address) {
                self.addresses.push(address);
            }
        }
    }

    /// Wait for the decisions of both users.
    fn confirm(
        mut self,
        code: String,
        name: &str,
        choose_position: bool,
        io: &SessionIo,
    ) -> Result<Option<Peer>, Failure> {
        let name = printable(name);
        let _ = io.inputs.send(Input::Session(SessionEvent::Code {
            code,
            name: name.clone(),
            choose_position,
        }));
        let start = Instant::now();
        let (mut local, mut remote): (Option<Decision>, Option<Decision>) = (None, None);
        let (local, remote) = loop {
            if let (Some(local), Some(remote)) = (local, remote) {
                break (local, remote);
            }
            if start.elapsed() > CONFIRM_TIMEOUT {
                return Err(Failure::Timeout);
            }
            match io.decisions.try_recv() {
                Ok(decision) => {
                    self.send(&decision)?;
                    if !decision.accept {
                        self.wait_for_close();
                        return Ok(None);
                    }
                    local = Some(decision);
                    // the other device closes the connection as soon as it has both decisions
                    continue;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
            if let Some(decision) = self.poll::<Decision>()? {
                if !decision.accept {
                    return Err(Failure::Rejected);
                }
                remote = Some(decision);
            }
        };
        let position = if choose_position {
            local.position
        } else {
            remote.position.map(|p| p.opposite())
        };
        Ok(Some(Peer {
            name,
            fingerprint: self.peer,
            addresses: self.addresses,
            position: position.ok_or(Failure::Connection)?,
        }))
    }

    /// Closing the connection with unread data discards messages that are on their way.
    fn wait_for_close(&mut self) {
        let start = Instant::now();
        while start.elapsed() < CLOSE_TIMEOUT {
            match self.poll::<Decision>() {
                Ok(Some(decision)) if !decision.accept => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    fn send(&mut self, message: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.stream.write_all(&line)?;
        self.stream.flush()
    }

    fn receive<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let start = Instant::now();
        while start.elapsed() < IO_TIMEOUT {
            if let Some(message) = self.poll()? {
                return Ok(message);
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    /// next message, `None` if it is not complete yet
    fn poll<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            return Ok(Some(serde_json::from_slice(&line)?));
        }
        if self.buffer.len() > MESSAGE_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut chunk = [0; 256];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(len) => {
                self.buffer.extend(&chunk[..len]);
                Ok(None)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct TestDevice {
        commands: Sender<Input>,
        events: Receiver<String>,
        id: String,
    }

    impl TestDevice {
        fn start(role: Role, name: &str, port: u16) -> Self {
            let cert = Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
            let id = crypto::certificate_fingerprint(&cert);
            let (commands, inputs) = mpsc::channel();
            let (event_tx, events) = mpsc::channel();
            let mut pairing =
                Pairing::new(role, Arc::new(cert), name.into(), port, commands.clone()).unwrap();
            thread::spawn(move || {
                let emit = |event: &Event| {
                    let _ = event_tx.send(serde_json::to_string(event).unwrap());
                };
                pairing.run(inputs, emit)
            });
            Self {
                commands,
                events,
                id,
            }
        }

        fn send(&self, command: &str) {
            let command = serde_json::from_str(command).unwrap();
            self.commands.send(Input::Command(command)).unwrap();
        }

        /// content of the next event of this type
        fn wait(&self, event: &str) -> serde_json::Value {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                let Ok(line) = self.events.recv_timeout(Duration::from_secs(20)) else {
                    break;
                };
                let value: serde_json::Value = serde_json::from_str(&line).unwrap();
                match value.get(event) {
                    // devices disappear and appear
                    Some(content) if content.as_array().is_none_or(|a| !a.is_empty()) => {
                        return content.clone();
                    }
                    _ => {}
                }
            }
            panic!("no event {event}");
        }
    }

    fn devices(port: u16) -> (TestDevice, TestDevice) {
        let start = |name: &str, listen| {
            let args = PairArgs {
                name: name.into(),
                listen,
            };
            TestDevice::start(args.role(), &args.name, port)
        };
        let mac = start("Mac", true);
        let windows = start("PC", false);
        windows.send(r#"{"find":"127.0.0.1"}"#);
        assert_eq!(windows.wait("devices")[0]["id"], mac.id);
        assert_eq!(mac.wait("devices")[0]["name"], "PC");
        (mac, windows)
    }

    #[test]
    fn pair_from_windows() {
        let (mac, windows) = devices(42431);
        windows.send(&format!(r#"{{"connect":"{}"}}"#, mac.id));
        let (a, b) = (mac.wait("code"), windows.wait("code"));
        assert_eq!(a["code"], b["code"]);
        assert_eq!(a["code"].as_str().unwrap().len(), 6);
        assert_eq!(a["choose_position"], false);
        assert_eq!(b["choose_position"], true);
        mac.send(r#"{"accept":null}"#);
        // users do not confirm at the same time
        thread::sleep(Duration::from_millis(300));
        windows.send(r#"{"accept":"right"}"#);
        let start = Instant::now();
        let (a, b) = (mac.wait("paired"), windows.wait("paired"));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(a["fingerprint"], windows.id);
        assert_eq!(b["fingerprint"], mac.id);
        assert_eq!(
            (&a["position"], &b["position"]),
            (&"left".into(), &"right".into())
        );
        assert_eq!(b["addresses"][0], "127.0.0.1");
    }

    #[test]
    fn pair_from_mac_after_rejection() {
        let (mac, windows) = devices(42432);
        for accept in [false, true] {
            mac.send(&format!(r#"{{"connect":"{}"}}"#, windows.id));
            assert_eq!(mac.wait("code")["choose_position"], true);
            assert_eq!(windows.wait("code")["choose_position"], false);
            mac.send(r#"{"accept":"top"}"#);
            if accept {
                windows.send(r#"{"accept":null}"#);
            } else {
                windows.send(r#""cancel""#);
                assert_eq!(mac.wait("failed"), "rejected");
            }
        }
        assert_eq!(mac.wait("paired")["position"], "top");
        assert_eq!(windows.wait("paired")["position"], "bottom");
    }

    #[test]
    fn addresses_of_faked_beacons_are_ignored() {
        let cert = Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
        let (inputs, _receiver) = mpsc::channel();
        let mut pairing =
            Pairing::new(Role::Dial, Arc::new(cert), "PC".into(), 42434, inputs).unwrap();
        let [connected, seen, unseen, faked] =
            [1, 2, 3, 4].map(|n| IpAddr::V4(Ipv4Addr::new(192, 0, 2, n)));
        let found = Found {
            name: "Mac".into(),
            addresses: vec![faked, seen],
            last_seen: Instant::now(),
        };
        pairing.found.insert("id".into(), found);
        let peer = Peer {
            name: "Mac".into(),
            fingerprint: "id".into(),
            addresses: vec![connected, seen, unseen],
            position: Position::Left,
        };
        let addresses = RefCell::new(vec![]);
        pairing.handle_session(SessionEvent::Ended(Ok(Some(peer))), &|event| {
            if let Event::Paired(peer) = event {
                *addresses.borrow_mut() = peer.addresses.clone();
            }
        });
        assert_eq!(*addresses.borrow(), [connected, seen]);
    }

    #[test]
    fn cancel_while_waiting() {
        let (mac, windows) = devices(42433);
        windows.send(&format!(r#"{{"connect":"{}"}}"#, mac.id));
        mac.wait("code");
        windows.wait("code");
        windows.send(r#"{"accept":"right"}"#);
        thread::sleep(Duration::from_millis(300));
        windows.send(r#""cancel""#);
        assert_eq!(mac.wait("failed"), "rejected");
    }

    #[test]
    fn wrong_nonce_is_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cert = || Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
        let (server, client) = (cert(), cert());
        let relay = thread::spawn(move || {
            let mut session =
                Session::dial(&["127.0.0.1".parse().unwrap()], port, &client).unwrap();
            session
                .send(&Request {
                    name: "relay".into(),
                    addresses: vec![],
                    choose_position: true,
                    commitment: commitment(&nonce()),
                })
                .unwrap();
            let _: Answer = session.receive().unwrap();
            session.send(&Reveal { nonce: nonce() }).unwrap();
        });
        let (inputs, events) = mpsc::channel();
        let (_sender, decisions) = mpsc::channel();
        let (stream, _) = listener.accept().unwrap();
        let result = Session::accept(stream, &server)
            .and_then(|s| s.serve("Mac", &SessionIo { decisions, inputs }));
        assert_eq!(result.err(), Some(Failure::Connection));
        assert!(events.try_recv().is_err(), "no code may be shown");
        relay.join().unwrap();
    }

    #[test]
    fn codes_depend_on_every_input() {
        let (a, b) = ([1; 32], [2; 32]);
        let codes = RefCell::new(HashSet::new());
        let add = |d: (&str, &Nonce), l: (&str, &Nonce)| {
            codes.borrow_mut().insert(confirmation_code(d, l));
        };
        add(("x", &a), ("y", &b));
        add(("z", &a), ("y", &b));
        add(("x", &a), ("z", &b));
        add(("x", &b), ("y", &b));
        add(("x", &a), ("y", &a));
        assert_eq!(codes.borrow().len(), 5);
    }

    #[test]
    fn names_are_safe_in_command_lines() {
        assert_eq!(printable("Seyeong’s \"PC\" \\\n$(x)"), "Seyeong’s PC (x)");
        assert_eq!(printable(" --peer PC-1"), "peer PC-1");
        assert_eq!(printable(&"가".repeat(50)).chars().count(), NAME_LIMIT);
    }
}
