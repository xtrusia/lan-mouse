use crate::capture_test::TestCaptureArgs;
use crate::configure::ConfigureArgs;
use crate::emulation_test::TestEmulationArgs;
#[cfg(any(target_os = "macos", windows))]
use crate::pairing::PairArgs;
use clap::{Parser, Subcommand, ValueEnum};
use notify::{EventKind, RecommendedWatcher, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env::{self, VarError};
use std::fmt::Display;
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::{collections::HashSet, io};
use thiserror::Error;
use toml;
use toml_edit::{self, DocumentMut};

use lan_mouse_cli::CliArgs;
use lan_mouse_ipc::{DEFAULT_PORT, Position};

use input_event::scancode::{
    self,
    Linux::{KeyLeftAlt, KeyLeftCtrl, KeyLeftMeta, KeyLeftShift},
};

use shadow_rs::shadow;

shadow!(build);

const CONFIG_FILE_NAME: &str = "config.toml";
const CERT_FILE_NAME: &str = "lan-mouse.pem";

fn default_path() -> Result<PathBuf, VarError> {
    #[cfg(unix)]
    let default_path = {
        let xdg_config_home =
            env::var("XDG_CONFIG_HOME").unwrap_or(format!("{}/.config", env::var("HOME")?));
        format!("{xdg_config_home}/lan-mouse/")
    };

    #[cfg(not(unix))]
    let default_path = {
        let app_data =
            env::var("LOCALAPPDATA").unwrap_or(format!("{}/.config", env::var("USERPROFILE")?));
        format!("{app_data}\\lan-mouse\\")
    };
    Ok(PathBuf::from(default_path))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
struct ConfigToml {
    capture_backend: Option<CaptureBackend>,
    emulation_backend: Option<EmulationBackend>,
    port: Option<u16>,
    release_bind: Option<Vec<scancode::Linux>>,
    cert_path: Option<PathBuf>,
    clipboard: Option<ClipboardMode>,
    receive_only: Option<bool>,
    macos_f13_as_right_alt: Option<IpAddr>,
    clients: Option<Vec<TomlClient>>,
    authorized_fingerprints: Option<HashMap<String, String>>,
}

/// Clipboard sharing needs one listening and one connecting side.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardMode {
    /// accept connections from authorized devices
    Listen,
    /// connect to all clients that are activated on startup
    Connect,
}

#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
struct TomlClient {
    hostname: Option<String>,
    host_name: Option<String>,
    ips: Option<Vec<IpAddr>>,
    port: Option<u16>,
    position: Option<Position>,
    activate_on_startup: Option<bool>,
    enter_hook: Option<String>,
}

impl ConfigToml {
    fn new(path: &Path) -> Result<ConfigToml, ConfigError> {
        let config = fs::read_to_string(path)?;
        Ok(toml::from_str::<_>(&config)?)
    }
}

#[derive(Parser, Debug)]
#[command(author, version=build::CLAP_LONG_VERSION, about, long_about = None)]
struct Args {
    /// the listen port for lan-mouse
    #[arg(short, long)]
    port: Option<u16>,

    /// non-default config file location
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// capture backend override
    #[arg(long)]
    capture_backend: Option<CaptureBackend>,

    /// emulation backend override
    #[arg(long)]
    emulation_backend: Option<EmulationBackend>,

    /// path to non-default certificate location
    #[arg(long)]
    cert_path: Option<PathBuf>,

    /// subcommands
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Clone, Debug, Eq, PartialEq)]
pub enum Command {
    /// test input emulation
    TestEmulation(TestEmulationArgs),
    /// test input capture
    TestCapture(TestCaptureArgs),
    /// Lan Mouse commandline interface
    Cli(CliArgs),
    /// run in daemon mode
    Daemon,
    /// change the configuration file and print the result
    Configure(ConfigureArgs),
    /// Internal process of the setup windows that finds and pairs devices.
    #[cfg(any(target_os = "macos", windows))]
    #[command(hide = true)]
    Pair(PairArgs),
    /// Internal process of the install script that asks for the Accessibility permission.
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    RequestPermission,
    /// Internal daemon managed by the Windows service; no frontend IPC.
    #[cfg(windows)]
    #[command(hide = true)]
    ServiceDaemon,
    /// Internal clipboard process that the Windows service starts as the logged-in user.
    #[cfg(windows)]
    #[command(hide = true)]
    ClipboardAgent(ClipboardAgentArgs),
}

#[cfg(windows)]
#[derive(clap::Args, Clone, Debug, Eq, PartialEq)]
pub struct ClipboardAgentArgs {
    /// TCP port from the service configuration (not the user profile)
    #[arg(long, conflicts_with = "peers")]
    pub listen: Option<u16>,
    /// addresses of one peer, separated by commas
    #[arg(long = "peer", required_unless_present = "listen")]
    pub peers: Vec<String>,
    /// certificate fingerprints of accepted peers
    #[arg(long = "fingerprint", required = true)]
    pub fingerprints: Vec<String>,
}

#[cfg(windows)]
impl Display for ClipboardAgentArgs {
    /// command line including the name of the subcommand
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "clipboard-agent")?;
        if let Some(port) = self.listen {
            write!(f, " --listen {port}")?;
        }
        for peer in &self.peers {
            write!(f, " --peer \"{peer}\"")?;
        }
        for fingerprint in &self.fingerprints {
            write!(f, " --fingerprint \"{fingerprint}\"")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum CaptureBackend {
    #[cfg(libei_capture)]
    #[serde(rename = "input-capture-portal")]
    InputCapturePortal,
    #[cfg(layer_shell_capture)]
    #[serde(rename = "layer-shell")]
    LayerShell,
    #[cfg(x11_capture)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl Display for CaptureBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => write!(f, "input-capture-portal"),
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => write!(f, "layer-shell"),
            #[cfg(x11_capture)]
            CaptureBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            CaptureBackend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => write!(f, "MacOS"),
            CaptureBackend::Dummy => write!(f, "dummy"),
        }
    }
}

impl From<CaptureBackend> for input_capture::Backend {
    fn from(backend: CaptureBackend) -> Self {
        match backend {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => Self::InputCapturePortal,
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => Self::LayerShell,
            #[cfg(x11_capture)]
            CaptureBackend::X11 => Self::X11,
            #[cfg(windows)]
            CaptureBackend::Windows => Self::Windows,
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => Self::MacOs,
            CaptureBackend::Dummy => Self::Dummy,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum EmulationBackend {
    #[cfg(wlroots_emulation)]
    #[serde(rename = "wlroots")]
    Wlroots,
    #[cfg(libei_emulation)]
    #[serde(rename = "libei")]
    Libei,
    #[cfg(rdp_emulation)]
    #[serde(rename = "xdp")]
    Xdp,
    #[cfg(x11_emulation)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(windows)]
    #[serde(rename = "windows-fakerinput")]
    #[value(name = "windows-fakerinput")]
    WindowsFakerInput,
    #[cfg(windows)]
    #[serde(rename = "windows-usbip")]
    #[value(name = "windows-usbip")]
    WindowsUsbIp,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl From<EmulationBackend> for input_emulation::Backend {
    fn from(backend: EmulationBackend) -> Self {
        match backend {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => Self::Wlroots,
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => Self::Libei,
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => Self::Xdp,
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => Self::X11,
            #[cfg(windows)]
            EmulationBackend::Windows => Self::Windows,
            #[cfg(windows)]
            EmulationBackend::WindowsFakerInput => Self::WindowsFakerInput,
            #[cfg(windows)]
            EmulationBackend::WindowsUsbIp => Self::WindowsUsbIp,
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => Self::MacOs,
            EmulationBackend::Dummy => Self::Dummy,
        }
    }
}

impl Display for EmulationBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => write!(f, "wlroots"),
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => write!(f, "libei"),
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => write!(f, "xdg-desktop-portal"),
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            EmulationBackend::Windows => write!(f, "windows"),
            #[cfg(windows)]
            EmulationBackend::WindowsFakerInput => write!(f, "windows-fakerinput"),
            #[cfg(windows)]
            EmulationBackend::WindowsUsbIp => write!(f, "windows-usbip"),
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => write!(f, "macos"),
            EmulationBackend::Dummy => write!(f, "dummy"),
        }
    }
}

#[derive(Debug)]
pub struct Config {
    /// command line arguments
    args: Args,
    /// path to the certificate file used
    cert_path: PathBuf,
    /// path to the config file used
    config_path: PathBuf,
    /// path to config directory (parent of above)
    config_dir: PathBuf,
    /// the (optional) toml config and it's path
    config_toml: Option<ConfigToml>,
    // filesystem watcher
    watcher: notify::RecommendedWatcher,
    // channel for filesystem events
    watch_rx: tokio::sync::mpsc::Receiver<Result<notify::Event, notify::Error>>,
}

pub struct ConfigClient {
    pub ips: HashSet<IpAddr>,
    pub hostname: Option<String>,
    pub port: u16,
    pub pos: Position,
    pub active: bool,
    pub enter_hook: Option<String>,
}

impl From<TomlClient> for ConfigClient {
    fn from(toml: TomlClient) -> Self {
        let active = toml.activate_on_startup.unwrap_or(false);
        let enter_hook = toml.enter_hook;
        let hostname = toml.hostname;
        let ips = HashSet::from_iter(toml.ips.into_iter().flatten());
        let port = toml.port.unwrap_or(DEFAULT_PORT);
        let pos = toml.position.unwrap_or_default();
        Self {
            ips,
            hostname,
            port,
            pos,
            active,
            enter_hook,
        }
    }
}

impl ConfigClient {
    /// all configured addresses including the port
    pub fn addresses(&self) -> Vec<String> {
        let ips = self.ips.iter().map(|&ip| SocketAddr::new(ip, self.port));
        let hostname = self.hostname.iter().map(|h| format!("{h}:{}", self.port));
        ips.map(|a| a.to_string()).chain(hostname).collect()
    }
}

impl From<ConfigClient> for TomlClient {
    fn from(client: ConfigClient) -> Self {
        let hostname = client.hostname;
        let host_name = None;
        let mut ips = client.ips.into_iter().collect::<Vec<_>>();
        ips.sort();
        let ips = Some(ips);
        let port = if client.port == DEFAULT_PORT {
            None
        } else {
            Some(client.port)
        };
        let position = Some(client.pos);
        let activate_on_startup = if client.active { Some(true) } else { None };
        let enter_hook = client.enter_hook;
        Self {
            hostname,
            host_name,
            ips,
            port,
            position,
            activate_on_startup,
            enter_hook,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Var(#[from] VarError),
    #[error(transparent)]
    Watcher(#[from] notify::Error),
}

const DEFAULT_RELEASE_KEYS: [scancode::Linux; 4] =
    [KeyLeftCtrl, KeyLeftShift, KeyLeftMeta, KeyLeftAlt];

/// Arguments of the clipboard process that the Windows service has to start
/// according to the configuration at `path`.
#[cfg(windows)]
pub(crate) fn clipboard_agent_args(path: &Path) -> Result<Option<ClipboardAgentArgs>, ConfigError> {
    let config = ConfigToml::new(path)?;
    let Some(mode) = config.clipboard else {
        return Ok(None);
    };
    let fingerprints = config.authorized_fingerprints.unwrap_or_default();
    if fingerprints.is_empty() {
        return Ok(None);
    }
    let mut args = ClipboardAgentArgs {
        listen: None,
        peers: Vec::new(),
        fingerprints: fingerprints.into_keys().collect(),
    };
    match mode {
        ClipboardMode::Listen => args.listen = Some(config.port.unwrap_or(DEFAULT_PORT)),
        ClipboardMode::Connect => {
            args.peers = config
                .clients
                .into_iter()
                .flatten()
                .map(ConfigClient::from)
                .filter(|c| c.active)
                .map(|c| c.addresses().join(","))
                .filter(|p| !p.is_empty())
                .collect();
            if args.peers.is_empty() {
                return Ok(None);
            }
        }
    }
    Ok(Some(args))
}

impl Config {
    pub fn new() -> Result<Self, ConfigError> {
        let args = Args::parse();

        // --config <file> overrules default location
        let config_path = args
            .config
            .clone()
            .unwrap_or(default_path()?.join(CONFIG_FILE_NAME));
        let config_dir = config_path
            .parent()
            .expect("config directory")
            .to_path_buf();

        // Ensure the config directory exists and write a default config file
        // if none is present. Runs on every Config::new(), regardless of which
        // entry path (GUI main, spawned daemon, CLI, test commands) we're on,
        // so a fresh Mac never hits "No such file or directory" on config.toml
        // and notify::Watcher (which requires the dir to exist on macOS
        // FSEvents and some Linux backends) has a concrete path to watch.
        fs::create_dir_all(&config_dir)?;
        if !config_path.exists() {
            let default_toml = toml::to_string_pretty(&ConfigToml::default())
                .expect("default ConfigToml serialization cannot fail");
            fs::write(&config_path, default_toml)?;
        }

        let config_toml = match ConfigToml::new(&config_path) {
            Err(e) => {
                log::warn!("{config_path:?}: {e}");
                log::warn!("Continuing without config file ...");
                None
            }
            Ok(c) => Some(c),
        };

        // --cert-path <file> overrules default location
        let cert_path = args
            .cert_path
            .clone()
            .or(config_toml.as_ref().and_then(|c| c.cert_path.clone()))
            .unwrap_or(default_path()?.join(CERT_FILE_NAME));

        let (tx, watch_rx) = tokio::sync::mpsc::channel(16);
        let watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.blocking_send(res);
            },
            notify::Config::default(),
        )?;
        let mut config = Config {
            args,
            cert_path,
            config_path,
            config_dir,
            config_toml,
            watcher,
            watch_rx,
        };
        config.watch()?;
        Ok(config)
    }

    fn watch(&mut self) -> Result<(), notify::Error> {
        self.watcher
            .watch(&self.config_dir, notify::RecursiveMode::NonRecursive)?;
        Ok(())
    }

    fn unwatch(&mut self) -> Result<(), notify::Error> {
        self.watcher.unwatch(&self.config_dir)?;
        Ok(())
    }

    pub async fn changed(&mut self) -> Result<(), notify::Error> {
        loop {
            let event = self.watch_rx.recv().await.expect("channel closed");
            let event = event.expect("filesystem event");
            if event.paths.contains(&self.config_path)
                && matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                )
                && self.read_from_disk()?
            {
                return Ok(());
            }
        }
    }

    /// the command to run
    pub fn command(&self) -> Option<Command> {
        self.args.command.clone()
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// public key fingerprints authorized for connection
    pub fn authorized_fingerprints(&self) -> HashMap<String, String> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.authorized_fingerprints.clone())
            .unwrap_or_default()
    }

    /// path to certificate
    pub fn cert_path(&self) -> &Path {
        &self.cert_path
    }

    /// optional input-capture backend override
    pub fn capture_backend(&self) -> Option<CaptureBackend> {
        self.args
            .capture_backend
            .or(self.config_toml.as_ref().and_then(|c| c.capture_backend))
    }

    /// optional input-emulation backend override
    pub fn emulation_backend(&self) -> Option<EmulationBackend> {
        self.args
            .emulation_backend
            .or(self.config_toml.as_ref().and_then(|c| c.emulation_backend))
    }

    /// the port to use (initially)
    pub fn port(&self) -> u16 {
        self.args
            .port
            .or(self.config_toml.as_ref().and_then(|c| c.port))
            .unwrap_or(DEFAULT_PORT)
    }

    /// list of configured clients
    pub fn clients(&self) -> Vec<ConfigClient> {
        self.config_toml
            .as_ref()
            .map(|c| c.clients.clone())
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(From::<TomlClient>::from)
            .collect()
    }

    /// whether and how to share the clipboard
    pub fn clipboard(&self) -> Option<ClipboardMode> {
        self.config_toml.as_ref().and_then(|c| c.clipboard)
    }

    pub(crate) fn macos_f13_as_right_alt(&self) -> Option<IpAddr> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.macos_f13_as_right_alt)
    }

    /// Keep local input on this device, independent of the clipboard role.
    pub fn receive_only(&self) -> bool {
        self.config_toml
            .as_ref()
            .and_then(|c| c.receive_only)
            .unwrap_or(false)
    }

    /// release bind for returning control to the host
    pub fn release_bind(&self) -> Vec<scancode::Linux> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.release_bind.clone())
            .unwrap_or(Vec::from_iter(DEFAULT_RELEASE_KEYS.iter().cloned()))
    }

    /// set configured clients
    pub fn set_clients(&mut self, clients: Vec<ConfigClient>) {
        if clients.is_empty() {
            return;
        }
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml.as_mut().expect("config").clients =
            Some(clients.into_iter().map(|c| c.into()).collect::<Vec<_>>());
    }

    /// whether the configuration file was read successfully
    pub fn is_valid(&self) -> bool {
        self.config_toml.is_some()
    }

    /// set whether and how to share the clipboard
    pub fn set_clipboard(&mut self, clipboard: Option<ClipboardMode>) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .clipboard = clipboard;
    }

    pub fn set_receive_only(&mut self, enabled: bool) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .receive_only = enabled.then_some(true);
    }

    /// set the input-emulation backend, `None` selects it automatically
    pub fn set_emulation_backend(&mut self, backend: Option<EmulationBackend>) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .emulation_backend = backend;
    }

    /// set authorized keys
    pub fn set_authorized_keys(&mut self, fingerprints: HashMap<String, String>) {
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml
            .as_mut()
            .expect("config")
            .authorized_fingerprints = Some(fingerprints);
    }

    pub fn read_from_disk(&mut self) -> Result<bool, io::Error> {
        log::info!("reading config from {:?}", &self.config_path);

        let current_config = fs::read_to_string(&self.config_path)?;
        let current_config = match current_config.parse::<DocumentMut>() {
            Ok(c) => c,
            Err(e) => {
                log::warn!("{:?} {e}", self.config_path());
                return Ok(false);
            }
        };
        let mut changed = false;
        match toml_edit::de::from_document::<ConfigToml>(current_config) {
            Ok(current_config) => {
                changed = self
                    .config_toml
                    .as_ref()
                    .is_none_or(|c| c != &current_config);
                self.config_toml.replace(current_config);
            }
            Err(e) => log::warn!("{:?} {e}", self.config_path()),
        };
        Ok(changed)
    }

    pub fn write_back(&mut self) -> Result<(), io::Error> {
        log::info!("writing config to {:?}", &self.config_path);
        /* the new config */
        let new_config = self.config_toml.clone().unwrap_or_default();
        let new_config = toml_edit::ser::to_string_pretty(&new_config).expect("config");

        /*
         * TODO merge with current config file to preserve comments
         * => eventually we might want to split this up into clients configured
         * via the config file and clients managed through the GUI / frontend.
         * The latter should be saved to $XDG_DATA_HOME instead of $XDG_CONFIG_HOME,
         * and clients configured through .config could be made permanent.
         * For now we just override the config file.
         */

        let _ = self.unwatch();
        /* write new config to file */
        if let Some(p) = self.config_path().parent() {
            fs::create_dir_all(p)?;
        }
        {
            let mut f = File::create(self.config_path())?;
            f.write_all(new_config.as_bytes())?;
            f.sync_all()?;
        }

        let _ = self.watch();

        Ok(())
    }
}

#[cfg(all(test, windows))]
#[test]
fn usbip_keyboard_is_opt_in() {
    let args = Args::try_parse_from(["lan-mouse", "--emulation-backend", "windows-usbip"]).unwrap();
    let config: ConfigToml = toml::from_str("emulation_backend = \"windows-usbip\"").unwrap();
    assert_eq!(args.emulation_backend, config.emulation_backend);
    let backend = input_emulation::Backend::from(config.emulation_backend.unwrap());
    assert_eq!(backend.to_string(), "windows-usbip");
    assert_eq!(
        Args::try_parse_from(["lan-mouse"])
            .unwrap()
            .emulation_backend,
        None
    );
}

#[cfg(all(test, windows))]
#[test]
fn service_starts_a_clipboard_listener_without_outgoing_peers() {
    let path = env::temp_dir().join(format!("lan-mouse-listener-{}.toml", std::process::id()));
    let fingerprint = ["ab"; 32].join(":");
    let mut file = File::create_new(&path).unwrap();
    writeln!(
        file,
        "clipboard = \"listen\"\nport = 4567\n[authorized_fingerprints]\n\"{fingerprint}\" = \"PC\""
    )
    .unwrap();
    drop(file);
    let args = clipboard_agent_args(&path);
    fs::remove_file(path).unwrap();
    let args = args
        .unwrap()
        .expect("a listener must run in the user session");
    assert_eq!(
        args.to_string(),
        format!("clipboard-agent --listen 4567 --fingerprint \"{fingerprint}\"")
    );
}

#[cfg(all(test, windows))]
#[test]
fn clipboard_agent_needs_one_role_and_an_authorized_peer() {
    let parse = |args: &[&str]| {
        Args::try_parse_from(
            ["lan-mouse", "clipboard-agent"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    let peer = ["--peer", "192.0.2.1:4242"];
    let listener = ["--listen", "4242"];
    let auth = ["--fingerprint", "authorized"];
    assert!(parse(&[listener, auth].concat()).is_ok());
    assert!(parse(&[peer, auth].concat()).is_ok());
    assert!(parse(&[listener, peer, auth].concat()).is_err());
    assert!(parse(&listener).is_err());
    assert!(parse(&auth).is_err());
}
