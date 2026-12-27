//! Changes the configuration file without touching unrelated settings.

use std::{collections::HashMap, io, net::IpAddr};

use lan_mouse_ipc::{DEFAULT_PORT, Position};
use serde::Serialize;
use thiserror::Error;

#[cfg(windows)]
use crate::config::EmulationBackend;
use crate::{
    config::{ClipboardMode, Config, ConfigClient},
    crypto,
};

#[derive(Debug, Error)]
pub enum ConfigureError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Certificate(#[from] crypto::Error),
    #[error("{0} is not a valid configuration file")]
    InvalidConfig(String),
    #[error("--position without --peer requires exactly one configured device")]
    NoSingleDevice,
}

#[derive(clap::Args, Clone, Debug, Eq, PartialEq)]
pub struct ConfigureArgs {
    /// addresses of the other device, separated by commas; replaces the configured devices
    #[arg(long, value_delimiter = ',', requires_all = ["fingerprint", "position"])]
    pub peer: Vec<IpAddr>,
    /// certificate fingerprint of the other device
    #[arg(long, requires = "peer", value_parser = parse_fingerprint)]
    pub fingerprint: Option<String>,
    /// position of the other device: left, right, top or bottom
    #[arg(long)]
    pub position: Option<Position>,
    /// name of the other device
    #[arg(long, requires = "peer")]
    pub name: Option<String>,
    /// share the clipboard, enabled by default for a new device
    #[arg(long, value_name = "true|false")]
    pub clipboard: Option<bool>,
    /// enable clipboard sharing in a specific role
    #[arg(long, value_enum, conflicts_with = "clipboard")]
    pub clipboard_mode: Option<ClipboardMode>,
    /// receive mouse and keyboard input without forwarding local input
    #[arg(long, value_name = "true|false")]
    pub receive_only: Option<bool>,
    /// send input through the FakerInput driver
    #[cfg(windows)]
    #[arg(long, value_name = "true|false")]
    pub fakerinput: Option<bool>,
}

fn parse_fingerprint(s: &str) -> Result<String, String> {
    let s = s.to_lowercase();
    let mut bytes = 0;
    for byte in s.split(':') {
        if byte.len() != 2 || !byte.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("not a certificate fingerprint".into());
        }
        bytes += 1;
    }
    if bytes != 32 {
        return Err("not a certificate fingerprint".into());
    }
    Ok(s)
}

/// printed for the install scripts and the setup windows
#[derive(Serialize)]
struct Summary {
    /// of this device
    fingerprint: String,
    devices: Vec<Device>,
    /// names of all authorized devices
    names: Vec<String>,
    clipboard: bool,
    clipboard_mode: Option<ClipboardMode>,
    receive_only: bool,
    port: u16,
    #[cfg(windows)]
    fakerinput: bool,
}

#[derive(Serialize)]
struct Device {
    addresses: Vec<IpAddr>,
    position: Position,
}

pub fn run(mut config: Config, args: ConfigureArgs) -> Result<(), ConfigureError> {
    if !config.is_valid() {
        let path = config.config_path().display().to_string();
        return Err(ConfigureError::InvalidConfig(path));
    }
    if apply(&mut config, args)? {
        config.write_back()?;
    }
    let cert = crypto::load_or_generate_key_and_cert(config.cert_path())?;
    let device = |client: ConfigClient| {
        let mut addresses = Vec::from_iter(client.ips);
        addresses.sort();
        Device {
            addresses,
            position: client.pos,
        }
    };
    let summary = Summary {
        fingerprint: crypto::certificate_fingerprint(&cert),
        devices: config.clients().into_iter().map(device).collect(),
        names: config.authorized_fingerprints().into_values().collect(),
        clipboard: config.clipboard().is_some(),
        clipboard_mode: config.clipboard(),
        receive_only: config.receive_only(),
        port: config.port(),
        #[cfg(windows)]
        fakerinput: matches!(
            config.emulation_backend(),
            Some(EmulationBackend::WindowsFakerInput | EmulationBackend::WindowsUsbIp)
        ),
    };
    println!("{}", ascii_json(&summary));
    Ok(())
}

/// PowerShell decodes the output with the code page of the console.
fn ascii_json(value: &impl Serialize) -> String {
    let mut json = String::new();
    for c in serde_json::to_string(value).expect("valid json").chars() {
        if c.is_ascii() {
            json.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                json.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    json
}

/// returns whether something was changed
fn apply(config: &mut Config, args: ConfigureArgs) -> Result<bool, ConfigureError> {
    let mut changed = false;
    let mut mode = config.clipboard();
    let default_mode = if cfg!(windows) {
        ClipboardMode::Connect
    } else {
        ClipboardMode::Listen
    };
    if let (Some(fingerprint), Some(pos)) = (args.fingerprint, args.position) {
        config.set_authorized_keys(HashMap::from([(
            fingerprint,
            args.name.unwrap_or_else(|| args.peer[0].to_string()),
        )]));
        config.set_clients(vec![ConfigClient {
            ips: args.peer.into_iter().collect(),
            hostname: None,
            port: DEFAULT_PORT,
            pos,
            active: true,
            enter_hook: None,
        }]);
        mode = Some(default_mode);
        changed = true;
    } else if let Some(pos) = args.position {
        let mut clients = config.clients();
        let [client] = clients.as_mut_slice() else {
            return Err(ConfigureError::NoSingleDevice);
        };
        client.pos = pos;
        config.set_clients(clients);
        changed = true;
    }
    if let Some(role) = args.clipboard_mode {
        mode = Some(role);
    } else if let Some(enabled) = args.clipboard {
        mode = enabled.then_some(mode.unwrap_or(default_mode));
    }
    if mode != config.clipboard() {
        config.set_clipboard(mode);
        changed = true;
    }
    if let Some(enabled) = args.receive_only {
        config.set_receive_only(enabled);
        changed = true;
    }
    #[cfg(windows)]
    if let Some(fakerinput) = args.fakerinput {
        if fakerinput && config.emulation_backend() == Some(EmulationBackend::WindowsUsbIp) {
            return Ok(changed);
        }
        config.set_emulation_backend(fakerinput.then_some(EmulationBackend::WindowsFakerInput));
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints() {
        let fingerprint = ["AB"; 32].join(":");
        assert_eq!(
            parse_fingerprint(&fingerprint).unwrap(),
            fingerprint.to_lowercase()
        );
        for invalid in ["", "ab", &["ab"; 31].join(":"), &["xy"; 32].join(":")] {
            assert!(parse_fingerprint(invalid).is_err());
        }
    }

    #[test]
    fn output_is_ascii() {
        let name = "서영’s PC 🖱 \"";
        let json = ascii_json(&name);
        assert!(json.is_ascii());
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), name);
    }
}
