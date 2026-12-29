use super::*;
use crate::{
    Emulation, InputEmulation,
    windows::{WindowsEmulation, hid::HidInput},
};
use input_event::{Event, scancode::Linux};

fn key(key: Linux, state: u8) -> KeyboardEvent {
    KeyboardEvent::Key {
        time: 0,
        key: key as u32,
        state,
    }
}

async fn connect(bus: &str) -> (Keyboard, TcpStream, oneshot::Receiver<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (keyboard, ready) = Keyboard::start(listener, "1-2".into());
    let mut host = TcpStream::connect(addr).await.unwrap();
    host.set_nodelay(true).unwrap();
    let mut import = [0; 40];
    import[..4].copy_from_slice(&[1, 0x11, 0x80, 3]);
    import[8..8 + bus.len()].copy_from_slice(bus.as_bytes());
    host.write_all(&import).await.unwrap();
    (keyboard, host, ready)
}

async fn read<const N: usize>(host: &mut TcpStream) -> [u8; N] {
    let mut data = [0; N];
    timeout(Duration::from_secs(2), host.read_exact(&mut data))
        .await
        .unwrap()
        .unwrap();
    data
}

fn poll(seq: u8) -> Header {
    let mut header = [0; 48];
    header[3] = 1;
    header[7] = seq;
    header[9] = 1;
    header[11] = 1;
    header[15] = 1;
    header[19] = 1;
    header[27] = 8;
    header
}

async fn host() -> (Keyboard, TcpStream) {
    let (keyboard, mut host, mut ready) = connect("1-2").await;
    let reply = read::<320>(&mut host).await;
    assert_eq!(&reply[..8], &[1, 0x11, 0, 3, 0, 0, 0, 0]);
    assert_eq!(&reply[264..268], b"1-2\0");
    assert_eq!(&reply[308..312], &[0x12, 9, 0, 1]);
    assert_eq!(ready.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    host.write_all(&poll(1)).await.unwrap();
    timeout(Duration::from_secs(2), ready)
        .await
        .unwrap()
        .unwrap();
    (keyboard, host)
}

async fn check_report(host: &mut TcpStream, seq: u8, expected: Report) {
    let response = read::<56>(host).await;
    assert_eq!(&response[..8], &[0, 0, 0, 3, 0, 0, 0, seq]);
    assert_eq!(&response[20..28], &[0, 0, 0, 0, 0, 0, 0, 8]);
    assert_eq!(&response[48..], &expected);
}

#[tokio::test]
async fn rapid_tap_survives_late_poll_and_disconnect_is_reported() {
    let (mut keyboard, mut host) = host().await;
    assert!(!keyboard.consume(key(Linux::KeyVolumeUp, 1)).unwrap());
    for state in [1, 2, 0] {
        assert!(keyboard.consume(key(Linux::KeyA, state)).unwrap());
    }
    check_report(&mut host, 1, [0, 0, 4, 0, 0, 0, 0, 0]).await;
    host.write_all(&poll(2)).await.unwrap();
    check_report(&mut host, 2, [0; 8]).await;
    drop(host);
    timeout(Duration::from_secs(2), keyboard.reports.closed())
        .await
        .unwrap();
    assert!(keyboard.consume(key(Linux::KeyA, 1)).is_err());
}

#[tokio::test]
async fn stalled_host_drops_the_session_before_the_queue_fills() {
    let (mut keyboard, mut host) = host().await;
    keyboard.consume(key(Linux::KeyA, 1)).unwrap();
    check_report(&mut host, 1, [0, 0, 4, 0, 0, 0, 0, 0]).await;
    // The socket stays open, but the host never polls for the release.
    keyboard.consume(key(Linux::KeyA, 0)).unwrap();
    timeout(Duration::from_secs(5), keyboard.reports.closed())
        .await
        .expect("a stalled host must let the reconnect worker take over");
}

fn mock_client(mut fail_once: bool) -> (ReconnectingKeyboard, mpsc::Receiver<TcpStream>) {
    let current = Arc::default();
    let (tx, hosts) = mpsc::channel(1);
    let task = tokio::spawn(reconnect(Arc::clone(&current), async move || {
        if std::mem::take(&mut fail_once) {
            return Err(io::Error::other("not ready"));
        }
        let (keyboard, host) = host().await;
        tx.send(host).await.unwrap();
        Ok(keyboard)
    }));
    (ReconnectingKeyboard { current, task }, hosts)
}

async fn next_host(hosts: &mut mpsc::Receiver<TcpStream>) -> TcpStream {
    timeout(Duration::from_secs(5), hosts.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn retries_startup_and_idle_disconnect_without_splitting_chords() {
    let (keyboard, mut hosts) = mock_client(true);
    let mut backend = WindowsEmulation {
        repeat_task: None,
        hid_input: Some(HidInput::sink()),
        usb_keyboard: Some(keyboard),
    };
    let ctrl = |state| Event::Keyboard(key(Linux::KeyLeftCtrl, state));
    let a = |state| Event::Keyboard(key(Linux::KeyA, state));
    backend.consume(ctrl(1), 42).await.unwrap();
    let mut first = next_host(&mut hosts).await;
    backend.consume(a(1), 42).await.unwrap();
    backend.consume(ctrl(0), 42).await.unwrap();
    assert!(backend.hid_input.as_ref().unwrap().has_held_keys());
    backend.consume(a(0), 42).await.unwrap();
    assert!(!backend.hid_input.as_ref().unwrap().has_held_keys());
    backend.consume(ctrl(1), 42).await.unwrap();
    check_report(&mut first, 1, [1, 0, 0, 0, 0, 0, 0, 0]).await;
    drop(first);
    // No new input should be needed to attach, and no old Ctrl should be replayed.
    let mut next = next_host(&mut hosts).await;
    backend.consume(a(1), 42).await.unwrap();
    check_report(&mut next, 1, [0, 0, 4, 0, 0, 0, 0, 0]).await;
    next.write_all(&poll(2)).await.unwrap();
    backend.terminate().await;
    check_report(&mut next, 2, [0; 8]).await;
    assert!(hosts.recv().await.is_none());
}

#[tokio::test]
async fn full_queue_falls_back_and_reconnects_without_replaying_keys() {
    let (mut keyboard, mut hosts) = mock_client(false);
    let _first = next_host(&mut hosts).await;
    let reports = keyboard
        .current
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .reports
        .clone();
    for _ in 0..reports.max_capacity() {
        reports.try_send(Some([0; 8])).unwrap();
    }
    assert!(!keyboard.consume(key(Linux::KeyLeftCtrl, 1)));
    let mut next = next_host(&mut hosts).await;
    assert!(keyboard.consume(key(Linux::KeySpace, 1)));
    check_report(&mut next, 1, [0, 0, 44, 0, 0, 0, 0, 0]).await;
}

#[tokio::test]
async fn terminating_while_attaching_cancels_the_worker() {
    let (started, mut ready) = mpsc::channel(1);
    let current = Arc::default();
    let task = tokio::spawn(reconnect(Arc::clone(&current), async move || {
        started.send(()).await.unwrap();
        std::future::pending().await
    }));
    let keyboard = ReconnectingKeyboard { current, task };
    ready.recv().await.unwrap();
    timeout(Duration::from_secs(1), keyboard.close())
        .await
        .unwrap();
    assert!(ready.is_closed());
}

#[tokio::test]
async fn leaving_screen_releases_keys_without_detaching() {
    let (keyboard, mut hosts) = mock_client(false);
    let mut host = next_host(&mut hosts).await;
    let mut input = InputEmulation {
        emulation: Box::new(WindowsEmulation {
            repeat_task: None,
            hid_input: None,
            usb_keyboard: Some(keyboard),
        }),
        handles: Default::default(),
        pressed_keys: Default::default(),
        pressed_buttons: Default::default(),
    };
    input.create(42).await;
    for seq in 2..=5 {
        host.write_all(&poll(seq)).await.unwrap();
    }
    for code in [Linux::KeyLeftCtrl, Linux::KeyA] {
        input
            .consume(Event::Keyboard(key(code, 1)), 42)
            .await
            .unwrap();
    }
    input.destroy(42).await;
    check_report(&mut host, 1, [1, 0, 0, 0, 0, 0, 0, 0]).await;
    check_report(&mut host, 2, [1, 0, 4, 0, 0, 0, 0, 0]).await;
    let _first_release = read::<56>(&mut host).await;
    check_report(&mut host, 4, [0; 8]).await;
    input.terminate().await;
    check_report(&mut host, 5, [0; 8]).await;
}

#[tokio::test]
async fn cancel_poll_then_read_descriptor_and_led_output() {
    let (mut keyboard, mut host) = host().await;
    let mut cancel = [0; 48];
    cancel[3] = 2;
    cancel[7] = 2;
    cancel[23] = 1;
    host.write_all(&cancel).await.unwrap();
    let reply = read::<48>(&mut host).await;
    assert_eq!(reply[3], 4);
    assert_eq!(&reply[20..24], &(-104i32).to_be_bytes());
    let mut control = poll(3);
    control[19] = 0;
    control[27] = 64;
    control[40..].copy_from_slice(&[0x81, 6, 0, 0x22, 0, 0, 63, 0]);
    host.write_all(&control).await.unwrap();
    let desc = read::<111>(&mut host).await;
    assert_eq!(desc[27], 63);
    assert_eq!(&desc[48..54], &[5, 1, 9, 6, 0xa1, 1]);
    assert_eq!(desc[110], 0xc0);
    control[7] = 4;
    control[15] = 0;
    control[27] = 1;
    control[40..].copy_from_slice(&[0x21, 9, 0, 2, 0, 0, 1, 0]);
    host.write_all(&control).await.unwrap();
    host.write_all(&[2]).await.unwrap();
    assert_eq!(read::<48>(&mut host).await[27], 1);
    keyboard.consume(key(Linux::KeySpace, 1)).unwrap();
    host.write_all(&poll(5)).await.unwrap();
    check_report(&mut host, 5, [0, 0, 44, 0, 0, 0, 0, 0]).await;
}

#[tokio::test]
async fn wrong_bus_cannot_receive_keys() {
    let (_keyboard, _host, ready) = connect("1-3").await;
    assert!(
        timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .is_err()
    );
}

#[test]
fn keyboard_identifies_itself_to_windows_by_usb_serial() {
    let mut controls = Controls::default();
    assert_eq!(DEVICE[16], 1);
    let mut string = |index, len| {
        controls
            .request(&[0x80, 6, index, 3, 9, 4, len, 0])
            .map(Vec::from)
    };
    assert_eq!(string(0, 255).unwrap(), [4, 3, 9, 4]);
    let serial = string(1, 255).unwrap();
    assert_eq!(string(1, 2).unwrap(), [serial.len() as u8, 3]);
    assert_eq!(
        &serial[2..],
        b"L\0A\0N\0M\0O\0U\0S\0E\0K\0B\0D\0\x30\0\x31\0"
    );
    assert!(string(2, 255).is_none());
}

#[test]
fn enumeration_respects_host_lengths_and_stalls_unknown_descriptors() {
    let mut controls = Controls::default();
    let mut get = |kind, size| {
        controls
            .request(&[0x80, 6, 0, kind, 0, 0, size, 0])
            .map(Vec::from)
    };
    assert_eq!(get(1, 8).unwrap(), [18, 1, 0, 2, 0, 0, 0, 64]);
    let config = get(2, 255).unwrap();
    assert_eq!(config.len(), 34);
    assert_eq!(&config[14..17], &[3, 1, 1]);
    assert_eq!(&config[25..27], &[63, 0]);
    assert_eq!(&config[27..], &[7, 5, 0x81, 3, 8, 0, 1]);
    assert!(get(6, 10).is_none());
}

#[tokio::test]
#[ignore = "requires FakerInput installed without the USB/IP client"]
async fn missing_client_keeps_fakerinput_available() {
    let mut backend = WindowsEmulation::new(crate::Backend::WindowsUsbIp)
        .await
        .unwrap();
    let usb = backend.usb_keyboard.as_ref().unwrap();
    assert!(usb.current.lock().unwrap().is_none());
    assert!(!usb.task.is_finished());
    assert!(backend.hid_input.is_some());
    backend.terminate().await;
}
