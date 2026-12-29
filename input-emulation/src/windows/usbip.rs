//! A single boot keyboard for usbip-win2, reachable only on the Windows receiver.
//! Wire format: https://docs.kernel.org/usb/usbip_protocol.html
use super::hid::{HidKey, KeyboardState, hid_key};
use input_event::KeyboardEvent;
use std::{
    collections::VecDeque,
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, sleep, sleep_until, timeout},
};
use windows::{Win32::System::Threading::CREATE_NO_WINDOW, core::GUID};

mod recovery;

type Report = [u8; 8];
type Header = [u8; 48];

const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);
const SERIAL: &str = "LANMOUSEKBD01";

fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.kill_on_drop(true).creation_flags(CREATE_NO_WINDOW.0);
    cmd
}

pub(super) struct ReconnectingKeyboard {
    current: Arc<Mutex<Option<Keyboard>>>,
    task: JoinHandle<()>,
}

impl ReconnectingKeyboard {
    pub(super) fn start() -> Self {
        let current = Arc::default();
        let mut next_restart = Instant::now();
        let task = tokio::spawn(reconnect(Arc::clone(&current), async move || {
            Keyboard::attach(&mut next_restart).await
        }));
        Self { current, task }
    }

    pub(super) fn consume(&mut self, event: KeyboardEvent) -> bool {
        let mut current = self.current.lock().unwrap();
        let Some(keyboard) = current.as_mut() else {
            return false;
        };
        match keyboard.consume(event) {
            Ok(handled) => handled,
            Err(error) => {
                log::warn!("USB/IP keyboard write failed: {error}");
                // Dropping the session closes its queue and wakes the one retry worker.
                current.take();
                false
            }
        }
    }

    pub(super) async fn close(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        let keyboard = self.current.lock().unwrap().take();
        if let Some(keyboard) = keyboard {
            keyboard.close().await;
        }
    }
}

impl Drop for ReconnectingKeyboard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reconnect(
    current: Arc<Mutex<Option<Keyboard>>>,
    mut attach: impl AsyncFnMut() -> io::Result<Keyboard>,
) {
    let mut delay = FIRST_RETRY;
    loop {
        match attach().await {
            Ok(keyboard) => {
                let reports = keyboard.reports.clone();
                *current.lock().unwrap() = Some(keyboard);
                log::info!("USB/IP keyboard ready");
                let connected = Instant::now();
                // EOF must trigger recovery even if no more keys arrive.
                reports.closed().await;
                current.lock().unwrap().take();
                if connected.elapsed() >= MAX_RETRY {
                    delay = FIRST_RETRY;
                }
                log::warn!("USB/IP disconnected, using FakerInput. Retrying in {delay:?}");
            }
            Err(error) => {
                log::warn!("USB/IP unavailable, using FakerInput: {error}. Retrying in {delay:?}");
            }
        }
        sleep(delay).await;
        delay = (delay * 2).min(MAX_RETRY);
    }
}

struct Keyboard {
    state: KeyboardState,
    reports: mpsc::Sender<Option<Report>>,
    task: JoinHandle<()>,
}

impl Keyboard {
    async fn attach(next_restart: &mut Instant) -> io::Result<Self> {
        let program_files = std::env::var_os("ProgramFiles")
            .ok_or_else(|| io::Error::other("missing ProgramFiles"))?;
        let client = PathBuf::from(program_files).join(r"USBip\usbip.exe");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port().to_string();
        // Only the client we start should know which device to import.
        let id = GUID::new().map_err(io::Error::other)?.to_u128();
        let bus = format!("1-{:024x}", id >> 32);
        let mut child = command(&client)
            .args([
                "--tcp-port",
                &port,
                "attach",
                "--once",
                "-r",
                "127.0.0.1",
                "-b",
                &bus,
            ])
            .spawn()?;
        let (keyboard, ready) = Self::start(listener, bus);
        let error = match timeout(Duration::from_secs(8), async {
            let status = child.wait().await?;
            if !status.success() {
                return Err(io::Error::other(format!("usbip attach {status}")));
            }
            ready
                .await
                .map_err(|_| io::Error::other("no USB keyboard poll"))
        })
        .await
        {
            Ok(Ok(())) => return Ok(keyboard),
            Ok(Err(error)) => error,
            Err(timeout) => timeout.into(),
        };
        // Stop this attempt before checking whether the driver retained a device.
        drop(child);
        drop(keyboard);
        if let Err(error) = recovery::recover_orphan(&client, next_restart).await {
            log::warn!("USB/IP stale keyboard recovery failed: {error}");
        }
        Err(error)
    }

    fn start(listener: TcpListener, bus: String) -> (Self, oneshot::Receiver<()>) {
        let (reports, rx) = mpsc::channel(64);
        let (ready, wait) = oneshot::channel();
        let task = tokio::spawn(async move {
            if let Err(error) = serve(listener, &bus, rx, ready).await {
                log::warn!("USB/IP keyboard stopped: {error}");
            }
        });
        (
            Self {
                state: KeyboardState::default(),
                reports,
                task,
            },
            wait,
        )
    }

    fn consume(&mut self, event: KeyboardEvent) -> io::Result<bool> {
        let KeyboardEvent::Key { key, state, .. } = event else {
            return Ok(true);
        };
        let Some(key @ (HidKey::Modifier(_) | HidKey::Key(_))) = hid_key(key) else {
            return Ok(false);
        };
        if state <= 1 {
            self.state.update(key, state == 1);
            self.reports
                .try_send(Some(self.state.boot_report()))
                .map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => io::Error::other("report queue full"),
                    mpsc::error::TrySendError::Closed(_) => io::Error::other("report queue closed"),
                })?;
        }
        Ok(true)
    }

    async fn close(self) {
        // Give the host a chance to consume the final release before detaching.
        let _ = timeout(Duration::from_millis(250), async {
            if self.reports.send(None).await.is_ok() {
                self.reports.closed().await;
            }
        })
        .await;
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// Private testing only. The pid.codes 1209:0001 test ID is not unique.
const DEVICE: &[u8] = &[18, 1, 0, 2, 0, 0, 0, 64, 0x09, 0x12, 1, 0, 0, 1, 0, 0, 1, 1];
static SERIAL_DESCRIPTOR: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut descriptor = vec![0, 3];
    descriptor.extend(SERIAL.encode_utf16().flat_map(u16::to_le_bytes));
    descriptor[0] = descriptor.len() as u8;
    descriptor
});
// HID 1.11 Appendix B. Modifiers, one reserved byte, six keys and five LED bits.
const REPORT: &[u8] = &[
    0x05, 1, 0x09, 6, 0xa1, 1, 0x05, 7, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 8,
    0x81, 2, 0x95, 1, 0x75, 8, 0x81, 1, 0x95, 5, 0x75, 1, 0x05, 8, 0x19, 1, 0x29, 5, 0x91, 2, 0x95,
    1, 0x75, 3, 0x91, 1, 0x95, 6, 0x75, 8, 0x15, 0, 0x25, 0x65, 0x05, 7, 0x19, 0, 0x29, 0x65, 0x81,
    0, 0xc0,
];
const CONFIG: &[u8] = &[
    9,
    2,
    34,
    0,
    1,
    1,
    0,
    0x80,
    50,
    9,
    4,
    0,
    0,
    1,
    3,
    1,
    1,
    0,
    9,
    0x21,
    0x11,
    1,
    0,
    1,
    0x22,
    REPORT.len() as u8,
    0,
    7,
    5,
    0x81,
    3,
    8,
    0,
    1,
];

async fn import(stream: &mut TcpStream, bus: &str) -> io::Result<()> {
    let mut request = [0; 40];
    stream.read_exact(&mut request).await?;
    let mut expected = [0; 32];
    expected[..bus.len()].copy_from_slice(bus.as_bytes());
    if request[..8] != [1, 0x11, 0x80, 3, 0, 0, 0, 0] || request[8..] != expected {
        return Err(io::Error::other("unexpected USB/IP import"));
    }
    let mut reply = [0; 320];
    reply[..4].copy_from_slice(&[1, 0x11, 0, 3]);
    reply[8..8 + bus.len()].copy_from_slice(bus.as_bytes());
    reply[264..296].copy_from_slice(&expected);
    reply[296..308].copy_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2]); // bus 1, device 1, full speed
    for (dst, src) in reply[308..314]
        .chunks_exact_mut(2)
        .zip(DEVICE[8..14].chunks_exact(2))
    {
        dst.copy_from_slice(&[src[1], src[0]]);
    }
    reply[317..].fill(1);
    stream.write_all(&reply).await
}

#[derive(Default)]
struct Controls {
    report: Report,
    idle: u8,
    boot: bool,
}

impl Controls {
    fn request(&mut self, setup: &[u8]) -> Option<&[u8]> {
        let data: &[u8] = match (setup[0], setup[1], setup[3]) {
            (0x80, 6, 1) => DEVICE,
            (0x80, 6, 2) => CONFIG,
            (0x80, 6, 3) if setup[2] == 0 => &[4, 3, 0x09, 0x04], // en-US
            (0x80, 6, 3) if setup[2] == 1 => &SERIAL_DESCRIPTOR,
            (0x81, 6, 0x21) => &CONFIG[18..27],
            (0x81, 6, 0x22) => REPORT,
            (0x80..=0x82, 0, _) => &[0, 0], // GET_STATUS
            (0x80, 8, _) => &[1],
            (0x81, 10, _) => &[0],
            (0, 5 | 9, _) | (1, 11, _) | (2, 1, _) => &[],
            (0xa1, 1, 1) => &self.report,
            (0xa1, 2, _) => std::slice::from_ref(&self.idle),
            (0xa1, 3, _) => {
                if self.boot {
                    &[0]
                } else {
                    &[1]
                }
            }
            (0x21, 9, 2) => &[], // LEDs stay local to the virtual device.
            (0x21, 10, rate) => {
                self.idle = rate;
                &[]
            }
            (0x21, 11, _) => {
                self.boot = setup[2] == 0;
                &[]
            }
            _ => return None,
        };
        Some(
            &data[..data
                .len()
                .min(u16::from_le_bytes([setup[6], setup[7]]) as usize)],
        )
    }
}

fn word(header: &Header, offset: usize) -> u32 {
    u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap())
}

async fn reply(
    stream: &mut TcpStream,
    command: u32,
    seq: u32,
    status: i32,
    length: u32,
    data: &[u8],
) -> io::Result<()> {
    let mut header = [0; 48];
    header[..4].copy_from_slice(&command.to_be_bytes());
    header[4..8].copy_from_slice(&seq.to_be_bytes());
    header[20..24].copy_from_slice(&status.to_be_bytes());
    header[24..28].copy_from_slice(&length.to_be_bytes());
    if command == 3 {
        header[32..36].fill(0xff);
    }
    stream.write_all(&header).await?;
    stream.write_all(data).await
}

async fn serve(
    listener: TcpListener,
    bus: &str,
    mut reports: mpsc::Receiver<Option<Report>>,
    ready: oneshot::Sender<()>,
) -> io::Result<()> {
    let (mut stream, _) = listener.accept().await?;
    drop(listener);
    stream.set_nodelay(true)?;
    import(&mut stream, bus).await?;
    let mut ready = Some(ready);
    let mut controls = Controls::default();
    let mut polls = VecDeque::new();
    let mut pending = None;
    let mut deadline = Instant::now();
    let mut header = [0; 48];
    let mut filled = 0;
    loop {
        if let (Some((report, closing)), Some(&seq)) = (pending, polls.front()) {
            pending = None;
            polls.pop_front();
            controls.report = report;
            reply(&mut stream, 3, seq, 0, 8, &report).await?;
            if closing {
                return Ok(());
            }
            continue;
        }
        // Retain partial headers when a queued key wins the select.
        tokio::select! {
            report = reports.recv(), if pending.is_none() => {
                // An idle keyboard can stay attached indefinitely. Only time out
                // when the host stops polling with an actual report outstanding.
                let report = report.flatten();
                pending = Some((report.unwrap_or_default(), report.is_none()));
                deadline = Instant::now() + Duration::from_secs(3);
                continue;
            }
            _ = sleep_until(deadline), if pending.is_some() => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "USB/IP host stopped polling"));
            }
            count = stream.read(&mut header[filled..]) => {
                let count = count?;
                if count == 0 { return Ok(()) }
                filled += count;
                if filled < header.len() { continue; }
                filled = 0;
            }
        }
        let seq = word(&header, 4);
        match word(&header, 0) {
            2 => {
                let target = word(&header, 20);
                let status = if let Some(i) = polls.iter().position(|&s| s == target) {
                    polls.remove(i);
                    -104 // -ECONNRESET
                } else {
                    0
                };
                reply(&mut stream, 4, seq, status, 0, &[]).await?;
            }
            1 => {
                let len = word(&header, 24);
                match (word(&header, 16), word(&header, 12)) {
                    (1, 1) if len >= 8 && polls.len() < 64 => {
                        polls.push_back(seq);
                        if let Some(signal) = ready.take() {
                            let _ = signal.send(());
                        }
                    }
                    (0, direction @ 0..=1) => {
                        if direction == 0 {
                            if len > 64 {
                                return Err(io::Error::other("oversized control output"));
                            }
                            stream.read_exact(&mut [0; 64][..len as usize]).await?;
                        }
                        let response = controls.request(&header[40..]);
                        let status = if response.is_some() { 0 } else { -32 }; // -EPIPE
                        let data = response.unwrap_or_default();
                        let length = if status != 0 {
                            0
                        } else if direction == 0 {
                            len
                        } else {
                            len.min(data.len() as u32)
                        };
                        let payload = if direction == 0 {
                            &[][..]
                        } else {
                            &data[..length as usize]
                        };
                        reply(&mut stream, 3, seq, status, length, payload).await?;
                    }
                    _ => return Err(io::Error::other("invalid keyboard endpoint request")),
                }
            }
            _ => return Err(io::Error::other("invalid USB/IP command")),
        }
    }
}

#[cfg(test)]
mod tests;
