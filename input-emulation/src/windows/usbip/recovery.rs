//! usbip-win2 can leave a keyboard in PnP after losing its imported port.
use super::{SERIAL, command};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    task::spawn_blocking,
    time::{Instant, timeout},
};
use windows::{
    Win32::Devices::DeviceAndDriverInstallation::{
        CM_DRP_SERVICE, CM_Get_Child, CM_Get_DevNode_Registry_PropertyW, CM_Get_Device_IDW,
        CM_Get_Parent, CM_Get_Sibling, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW,
        CR_NO_SUCH_DEVNODE, CR_SUCCESS, MAX_DEVICE_ID_LEN,
    },
    core::HSTRING,
};

fn service_is(node: u32, expected: &str) -> bool {
    let mut buf = [0u16; 32];
    let mut bytes = size_of_val(&buf) as u32;
    // CM_DRP_SERVICE is a null-terminated UTF-16 string. The size is in bytes.
    let status = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_SERVICE,
            None,
            Some(buf.as_mut_ptr().cast()),
            &mut bytes,
            0,
        )
    };
    status == CR_SUCCESS
        && String::from_utf16_lossy(&buf)
            .trim_end_matches('\0')
            .eq_ignore_ascii_case(expected)
}

fn only_child(parent: u32) -> Option<u32> {
    let (mut child, mut sibling) = (0, 0);
    // Fail closed on lookup errors, including a topology change mid-query.
    unsafe {
        (CM_Get_Child(&mut child, parent, 0) == CR_SUCCESS
            && CM_Get_Sibling(&mut sibling, child, 0) == CR_NO_SUCH_DEVNODE)
            .then_some(child)
    }
}

fn exclusive_parent(node: u32, service: &str) -> Option<u32> {
    let mut parent = 0;
    (unsafe { CM_Get_Parent(&mut parent, node, 0) } == CR_SUCCESS
        && only_child(parent) == Some(node)
        && service_is(parent, service))
    .then_some(parent)
}

fn dedicated_controller() -> Option<String> {
    // The test VID/PID alone is shared. Require our serial and the entire
    // exclusive keyboard -> hub -> usbip-win2 chain before touching a controller.
    let id = HSTRING::from(format!(r"USB\VID_1209&PID_0001\{SERIAL}"));
    let mut usb = 0;
    if unsafe { CM_Locate_DevNodeW(&mut usb, &id, CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS
        || !service_is(usb, "HidUsb")
        || !service_is(only_child(usb)?, "kbdhid")
    {
        return None;
    }
    let hub = exclusive_parent(usb, "USBHUB3")?;
    let controller = exclusive_parent(hub, "usbip2_ude")?;
    let mut buf = [0u16; MAX_DEVICE_ID_LEN as usize];
    if unsafe { CM_Get_Device_IDW(controller, &mut buf, 0) } != CR_SUCCESS {
        return None;
    }
    let id = String::from_utf16(&buf[..buf.iter().position(|&c| c == 0)?]).ok()?;
    id.starts_with(r"ROOT\USB\").then_some(id)
}

async fn no_imports(client: &Path) -> io::Result<bool> {
    // Any import (including another application's), unexpected output or
    // a failed check rules out restarting the controller.
    let ports = timeout(Duration::from_secs(3), command(client).arg("port").output()).await??;
    Ok(ports.status.success() && ports.stdout.is_empty() && ports.stderr.is_empty())
}

pub(super) async fn recover_orphan(client: &Path, next_restart: &mut Instant) -> io::Result<()> {
    if Instant::now() < *next_restart {
        return Ok(());
    }
    let Some(controller) = spawn_blocking(dedicated_controller).await? else {
        return Ok(());
    };
    if !no_imports(client).await? {
        return Ok(());
    }
    let root =
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?;
    let pnp = PathBuf::from(root).join(r"System32\pnputil.exe");
    *next_restart = Instant::now() + Duration::from_secs(60);
    log::warn!("USB/IP keyboard has no imported port. Restarting its dedicated virtual controller");
    let result = timeout(
        Duration::from_secs(15),
        command(&pnp)
            .args(["/restart-device", &controller])
            .output(),
    )
    .await??;
    if !result.status.success() {
        return Err(io::Error::other(format!("pnputil {}", result.status)));
    }
    log::info!("USB/IP virtual keyboard controller restarted");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a running Lan Mouse keyboard as the only usbip-win2 device"]
async fn live_keyboard_matches_its_controller_but_prevents_restart() {
    let client = PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join(r"USBip\usbip.exe");
    assert!(dedicated_controller().is_some());
    assert!(!no_imports(&client).await.unwrap());
}
