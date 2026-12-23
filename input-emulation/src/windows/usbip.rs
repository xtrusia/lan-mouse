//! A single boot keyboard for usbip-win2, reachable only on the Windows receiver.
//! Wire format: https://docs.kernel.org/usb/usbip_protocol.html
use super::hid::{HidKey, KeyboardState, hid_key};
use input_event::KeyboardEvent;
use std::{collections::VecDeque, io, net::Ipv4Addr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use windows::core::GUID;

type Report = [u8; 8];
type Header = [u8; 48];

pub(super) struct Keyboard {
    state: KeyboardState,
    reports: mpsc::Sender<Option<Report>>,
    task: JoinHandle<()>,
}

impl Keyboard {
    pub(super) async fn attach() -> io::Result<Self> {
        let program_files = std::env::var_os("ProgramFiles")
            .ok_or_else(|| io::Error::other("missing ProgramFiles"))?;
        let client = PathBuf::from(program_files).join(r"USBip\usbip.exe");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port().to_string();
        // Only the client we start should know which device to import.
        let id = GUID::new().map_err(io::Error::other)?.to_u128();
        let bus = format!("1-{:024x}", id >> 32);
        let mut child = Command::new(client)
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
            .kill_on_drop(true)
            .spawn()?;
        let (keyboard, ready) = Self::start(listener, bus);
        timeout(Duration::from_secs(8), async {
            if !child.wait().await?.success() {
                return Err(io::Error::other("usbip attach failed"));
            }
            ready
                .await
                .map_err(|_| io::Error::other("no USB keyboard poll"))
        })
        .await??;
        Ok(keyboard)
    }

    fn start(listener: TcpListener, bus: String) -> (Self, oneshot::Receiver<()>) {
        let (reports, rx) = mpsc::channel(64);
        let (ready, wait) = oneshot::channel();
        let task = tokio::spawn(async move {
            if let Err(error) = serve(listener, &bus, rx, ready).await {
                log::debug!("USB/IP keyboard stopped: {error}");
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

    pub(super) fn consume(&mut self, event: KeyboardEvent) -> io::Result<bool> {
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
                .map_err(|_| io::Error::other("USB/IP report queue closed or full"))?;
        }
        Ok(true)
    }

    pub(super) async fn close(self) {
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
const DEVICE: &[u8] = &[18, 1, 0, 2, 0, 0, 0, 64, 0x09, 0x12, 1, 0, 0, 1, 0, 0, 0, 1];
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
    let mut header = [0; 48];
    let mut filled = 0;
    loop {
        // Retain partial headers when a queued key wins the select.
        tokio::select! {
            report = reports.recv(), if !polls.is_empty() => {
                let closing = !matches!(report, Some(Some(_)));
                let report = report.flatten().unwrap_or_default();
                controls.report = report;
                reply(&mut stream, 3, polls.pop_front().unwrap(), 0, 8, &report).await?;
                if closing { return Ok(()); }
                continue;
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
