use std::{env, fs, process::Command};

// Unix lets each test daemon have its own frontend socket. Windows uses a fixed port.
#[cfg(unix)]
#[tokio::test]
async fn selected_peer_gets_no_reverse_input_connection_until_enabled() {
    use std::time::Duration;
    use tokio::{net::UdpSocket, time::timeout};

    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = peer.local_addr().unwrap().port();
    let dir = env::temp_dir().join(format!("lm-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(dir.join("Library/Caches")).unwrap();
    let config = dir.join("config.toml");
    let settings = format!(
        "port = 0\ncapture_backend = 'dummy'\nemulation_backend = 'dummy'\n\
         [[clients]]\nips = ['127.0.0.1']\nport = {port}\nposition = 'left'\nactivate_on_startup = true\n"
    );
    fs::write(&config, format!("receive_only = true\n{settings}")).unwrap();
    let mut daemon = tokio::process::Command::new(env!("CARGO_BIN_EXE_lan-mouse"))
        .env("HOME", &dir)
        .env("XDG_RUNTIME_DIR", &dir)
        .env("LAN_MOUSE_LOG_LEVEL", "error")
        .arg("--config")
        .arg(&config)
        .arg("--cert-path")
        .arg(dir.join("cert.pem"))
        .arg("daemon")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut buf = [0; 1024];
    let silent = timeout(Duration::from_secs(2), peer.recv(&mut buf))
        .await
        .is_err();
    fs::write(&config, settings).unwrap();
    let outgoing = timeout(Duration::from_secs(5), peer.recv(&mut buf)).await;
    daemon.kill().await.unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(silent, "receiver initiated a reverse connection");
    assert!(
        outgoing.unwrap().unwrap() > 0,
        "peer must be reachable after reload"
    );
}

#[test]
fn receive_only_preserves_pairing_and_clipboard() {
    let dir = env::temp_dir().join(format!("lan-mouse-receiver-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = dir.join("config.toml");
    let configure = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_lan-mouse"))
            .arg("--config")
            .arg(&config)
            .arg("--cert-path")
            .arg(dir.join("cert.pem"))
            .arg("configure")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()
    };
    let fingerprint = ["ab"; 32].join(":");
    let peer = configure(&[
        "--peer",
        "127.0.0.1",
        "--position",
        "right",
        "--fingerprint",
        &fingerprint,
        "--clipboard-mode",
        "connect",
    ]);
    assert_eq!(peer["receive_only"], false);
    let mut receiver = peer.clone();
    receiver["receive_only"] = true.into();
    assert_eq!(configure(&["--receive-only", "true"]), receiver);
    assert_eq!(configure(&[]), receiver);
    let file: toml::Value = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(
        file["clients"][0]["activate_on_startup"].as_bool(),
        Some(true)
    );
    assert_eq!(configure(&["--receive-only", "false"]), peer);
    fs::remove_dir_all(dir).unwrap();
}
