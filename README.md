# Lan Mouse

[![CI](https://github.com/feschber/lan-mouse/actions/workflows/rust.yml/badge.svg)](https://github.com/feschber/lan-mouse/actions/workflows/rust.yml) [![Cachix](https://github.com/feschber/lan-mouse/actions/workflows/cachix.yml/badge.svg)](https://github.com/feschber/lan-mouse/actions/workflows/cachix.yml) [![Release](https://github.com/feschber/lan-mouse/actions/workflows/release.yml/badge.svg)](https://github.com/feschber/lan-mouse/actions/workflows/release.yml)

[![crates.io](https://img.shields.io/crates/v/lan-mouse.svg)](https://crates.io/crates/lan-mouse)  [![license](https://img.shields.io/crates/l/lan-mouse.svg)](https://github.com/feschber/lan-mouse/blob/main/Cargo.toml)

Lan Mouse is a *cross-platform* mouse and keyboard sharing software similar to universal-control on Apple devices.
It allows for using multiple PCs via a single set of mouse and keyboard.
This is also known as a Software KVM switch.

Goal of this project is to be an open-source alternative to proprietary tools like [Synergy 2/3](https://symless.com/synergy), [Share Mouse](https://www.sharemouse.com/de/)
and other open source tools like [Deskflow](https://github.com/deskflow/deskflow) or [Input Leap](https://github.com/input-leap) (Synergy fork).

Focus lies on performance, ease of use and a maintainable implementation that can be expanded to support additional backends for e.g. Android, iOS, ... in the future.

***blazingly fast™*** because it's written in rust.

- _Now with a gtk frontend_

<picture>
    <source media="(prefers-color-scheme: dark)" srcset="/screenshots/dark.png?raw=true">
    <source media="(prefers-color-scheme: light)" srcset="/screenshots/light.png?raw=true">
    <img alt="Screenshot of Lan-Mouse" srcset="/screenshots/dark.png">
</picture>


## Encryption

Lan Mouse encrypts all network traffic using the DTLS implementation provided by [WebRTC.rs](https://github.com/webrtc-rs/webrtc).
There are currently no mitigations in place for timing side-channel attacks.

## OS Support

Most current desktop environments and operating systems are fully supported, this includes
- GNOME >= 45
- KDE Plasma >= 6.1
- Most wlroots based compositors, including Sway (>= 1.8), Hyprland and Wayfire
- Windows
- MacOS


### Caveats / Known Issues

> [!Important]
> - **X11** currently only has support for input emulation, i.e. can only be used on the receiving end.
>
> - **Sway / wlroots**: Wlroots based compositors without libei support on the receiving end currently do not handle modifier events on the client side.
> This results in CTRL / SHIFT / ALT / SUPER keys not working with a sending device that is NOT using the `layer-shell` backend
>
> - **Wayfire**: If you are using [Wayfire](https://github.com/WayfireWM/wayfire), make sure to use a recent version (must be newer than October 23rd) and **add `shortcuts-inhibit` to the list of plugins in your wayfire config!**
> Otherwise input capture will not work.
>
> - **Windows**: The mouse cursor will be invisible when sending input to a Windows system if
> there is no real mouse connected to the machine.

For more detailed information about os support see [Detailed OS Support](#detailed-os-support)

### Copy and paste shortcuts

With build 4 or later on both computers, use Ctrl+C and Ctrl+V on a Windows keyboard when controlling a Mac. On a Mac keyboard use Command+C and Command+V when controlling Windows. Lan Mouse translates the modifier for these two shortcuts. Windows-to-Windows Win+V still opens clipboard history. In a Mac terminal, remote Ctrl+C now copies instead of sending an interrupt.

### Korean input on a Mac

When controlling a Mac from Windows, tap right Alt by itself for up to 350 ms to switch between the enabled Korean and English input sources. Hold it or combine it with another key to use Option. The Mac uses the input sources selected by macOS for each language and leaves other input sources unchanged. This requires both devices to run build 4 or later. Local Mac keyboard shortcuts do not change.

### Korean input on Windows from a Mac

If macOS maps right Command to F13 for switching input sources, you can use the same key on a Windows PC whose Korean keyboard layout uses right Alt for Hangul. Add `macos_f13_as_right_alt = "192.0.2.1"` above the first section in the Mac's `config.toml`, replacing the example with the Windows PC's IP address. Restart Lan Mouse on the Mac.

This sends F13 as right Alt only to that address, including presses of a physical F13 key. Local Mac shortcuts and other peers keep their usual behavior. Remove the setting and restart to restore normal F13 forwarding.

### Windows HID input (FakerInput)

This fork includes an optional `windows-fakerinput` backend that sends mouse and keyboard input through HID for applications that reject Win32-injected input.
Build this fork and separately install the signed [FakerInput 0.1.1 x64 driver](https://github.com/Ryochan7/FakerInput/releases/tag/v0.1.1), then add this top-level setting to the receiving Windows PC's configuration:

```toml
emulation_backend = "windows-fakerinput"
```

The configuration is `%LOCALAPPDATA%\lan-mouse\config.toml`, or `C:\ProgramData\lan-mouse\config.toml` when using this fork's Windows service. Restart Lan Mouse after changing it. The driver is required and is not bundled with Lan Mouse.

Mouse movement, buttons, scrolling, modifiers and media keys use HID. Up to six ordinary keys can be held at once; F13–F24 and dedicated Hangul/Hanja keys retain the normal Windows input path. Omit the setting or select `windows` to restore the default backend. See [HID behavior and cleanup](DOC.md#windows-hid-input) for details.

### Receive mouse and keyboard input only

On a secondary Windows PC, check **Receive mouse and keyboard input only** in Lan Mouse Setup and choose **Apply**. Leave it unchecked on the computer you control the mouse from. You can also run `install-windows.ps1 -ReceiveOnly true` or set `receive_only = true` at the top of the receiving device's `config.toml`. The default is off.

Move back across the same edge to return control. The pointer on the first computer returns at the height where it left. The secondary PC keeps its own pointer and local mouse movements and keystrokes stay on that PC. Clipboard sharing still works in both directions with its existing settings.

### Clipboard sharing (macOS and Windows)

This fork can share copied text and images between two Windows PCs or between macOS and Windows. The setup windows enable sharing when you pair. For manual configuration it is off by default. Set one of these top-level options on each device:

```toml
clipboard = "listen"   # accept connections from authorized devices
```

```toml
clipboard = "connect"  # connect to every client with activate_on_startup = true
```

Both devices must list each other's fingerprint in `authorized_fingerprints`, and the listening device must accept TCP connections on the configured port (4242 by default). Restart Lan Mouse after changing the option. Text is limited to 8 MiB and PNG images to 16 MiB. Files are not shared. See [how clipboard sharing works](DOC.md#clipboard-sharing) for details.

#### Two Windows PCs

Open [Lan Mouse Setup](https://github.com/xtrusia/lan-mouse/releases/tag/integrated-0.11.0-9) on both PCs. For a new pair, choose **Accept connections on this PC** on one PC only. On the other PC, select **Connect** next to its name. Compare the six digits, choose the screen position and confirm on both PCs. Setup assigns both clipboard roles automatically.

If the PCs already share input, keep the pairing. Under **Share clipboard**, select **Accept connections on this PC** on one PC and **Connect to other computer** on the other. Choose **Apply** on each PC where you changed a setting. Either PC can copy and paste.

<details>
<summary>PowerShell alternative</summary>

Use `lan-mouse.exe` and [install-windows.ps1](tools/install/install-windows.ps1) from the same build on both PCs.

For a new pair, run `.\install-windows.ps1` in an administrator PowerShell on each PC. Exchange the displayed addresses and certificate fingerprints, choose opposite screen edges and enter `listen` on one PC and `connect` on the other at the clipboard prompt. Pairing replaces the existing device on each PC.

If the two PCs already share input, keep their pairing and run just one command per PC from the extracted folder:

```powershell
# First PC
.\install-windows.ps1 -Clipboard listen
# Second PC
.\install-windows.ps1 -Clipboard connect
```

The installer allows inbound clipboard TCP traffic only on the listening PC for the configured peer addresses and Lan Mouse executable. Use `-Clipboard false` to disable sharing. To turn it back on, repeat the command for that PC.
</details>

### Android & IOS

A proof of concept for an Android / IOS Application by [rohitsangwan01](https://github.com/rohitsangwan01) can be found [here](https://github.com/rohitsangwan01/lan-mouse-mobile).
It can be used as a remote control for any device supported by Lan Mouse.

## Installation

<details>
    <summary>Arch Linux</summary>

Lan Mouse can be installed from the [official repositories](https://archlinux.org/packages/extra/x86_64/lan-mouse/):

```sh
pacman -S lan-mouse
```

The prerelease version (following `main`) is available on the AUR:

```sh
paru -S lan-mouse-git
```
</details>


<details>
    <summary>Nix (OS)</summary>

- nixpkgs: [search.nixos.org](https://search.nixos.org/packages?channel=unstable&show=lan-mouse&from=0&size=50&sort=relevance&type=packages&query=lan-mouse)
- flake: [README.md](./nix/README.md)
</details>

<details>
    <summary>Fedora</summary>
You can install Lan Mouse from the [Terra Repository](https://terra.fyralabs.com).


After enabling Terra:

```sh
dnf install lan-mouse
```
</details>

<details>
    <summary>MacOS</summary>

- Download the package for your Mac (Intel or ARM) from the releases page
- Unzip it
- Remove the quarantine with `xattr -rd com.apple.quarantine "Lan Mouse.app"`
- Launch the app
- Use the menu bar item to open the settings window or quit Lan Mouse. Bundled macOS builds run as a menu bar app and do not keep a Dock icon visible.
- Grant accessibility permissions in System Preferences

</details>


<details>
    <summary>MacOS and Windows with clipboard sharing (this fork)</summary>

The [prerelease](https://github.com/xtrusia/lan-mouse/releases/tag/integrated-0.11.0-9) has a setup window for Apple Silicon Macs and one for Windows x64. They connect a Mac and a Windows PC or [two Windows PCs](#two-windows-pcs), enable [clipboard sharing](#clipboard-sharing-macos-and-windows) and start Lan Mouse automatically.

1. For a Mac and a Windows PC, unpack `lan-mouse-setup-macos-arm64.zip` and move **Lan Mouse Setup** to Applications. Open the app and run `lan-mouse-setup-windows-x86_64.exe` on Windows. Both are not signed by a registered developer: on the Mac choose "Open Anyway" under System Settings > Privacy & Security, on Windows "More info" and "Run anyway".
2. Allow local network access when macOS asks. The devices find each other while both windows are open. If they do not, enter the address shown on the Mac in the Windows window.
3. Connect from either device, compare the number on both screens, choose the position of the other device and confirm on both.
4. Enable `lan-mouse` under Privacy & Security > Accessibility when the window on the Mac asks for it.

Build 4 uses a dedicated self-signed identity for the Mac daemon. When migrating from an older ad-hoc build, you may have to remove the old Accessibility entry and grant access once. Later updates check the installed signing requirement before stopping the daemon. The build is not notarized by Apple.

Reopen **Lan Mouse Setup** from Applications on Mac or Start on Windows. Choose a screen edge and clipboard setting, then select **Apply** to restart sharing once. **Cancel** discards pending changes. For an update, open the downloaded build and select **Update** to keep your pairing. **Change computer** replaces the old pairing when you confirm. Removing the service keeps your settings and the setup window for reinstallation.

- MacOS: the program runs as the LaunchAgent `local.lan-mouse-daemon`.
- Windows: the program runs as the [service](tools/windows-service/README.md) `lan-mouse`, which also controls UAC prompts, and reads `C:\ProgramData\lan-mouse\config.toml`. The firewall accepts input only from the address of the other device. If the FakerInput driver is installed, input is sent through it.

#### Without the setup windows

The windows use one install script for each system, which also work in a terminal. Without options they show the address and the certificate fingerprint of the device and then ask for those of the other one, so keep both terminals open.

MacOS:
```sh
mkdir -p ~/Downloads/lan-mouse && cd ~/Downloads/lan-mouse
url=https://github.com/xtrusia/lan-mouse/releases/download/integrated-0.11.0-9
curl -fLO $url/lan-mouse-macos-arm64.tar.gz -fLO $url/install-macos.sh
tar -xzf lan-mouse-macos-arm64.tar.gz
bash install-macos.sh
```

Windows, in a PowerShell window opened with "Run as administrator":
```powershell
$ProgressPreference = 'SilentlyContinue'
$url = 'https://github.com/xtrusia/lan-mouse/releases/download/integrated-0.11.0-9'
mkdir -Force "$HOME\Downloads\lan-mouse" | Set-Location
iwr -UseBasicParsing "$url/lan-mouse-windows-x86_64.zip" -OutFile lan-mouse.zip
iwr -UseBasicParsing "$url/install-windows.ps1" -OutFile install-windows.ps1
Expand-Archive -Force lan-mouse.zip .
powershell -ExecutionPolicy Bypass -File .\install-windows.ps1
```

Run the script again to update the program or to change a setting, for example `install-macos.sh --position left` or `install-windows.ps1 -Clipboard false`. `install-macos.sh --uninstall` and `install-windows.ps1 -Uninstall` remove the program and keep configuration and certificate for a later installation.
</details>


<details>
    <summary>Manual Installation</summary>

First make sure to [install the necessary dependencies](#installing-dependencies-for-development--compiling-from-source).

Precompiled release binaries for Windows, MacOS and Linux are available in the [releases section](https://github.com/feschber/lan-mouse/releases).
For Windows, the depenedencies are included in the .zip file, for other operating systems see [Installing Dependencies](#installing-dependencies-for-development--compiling-from-source).

Alternatively, the `lan-mouse` binary can be compiled from source (see below).

### Installing desktop file, app icon and firewall rules (optional)
```sh
# install lan-mouse (replace path/to/ with the correct path)
sudo cp path/to/lan-mouse /usr/local/bin/

# install app icon
sudo mkdir -p /usr/local/share/icons/hicolor/scalable/apps
sudo cp lan-mouse-gtk/resources/de.feschber.LanMouse.svg /usr/local/share/icons/hicolor/scalable/apps

# update icon cache
gtk-update-icon-cache /usr/local/share/icons/hicolor/

# install desktop entry
sudo mkdir -p /usr/local/share/applications
sudo cp de.feschber.LanMouse.desktop /usr/local/share/applications

# when using firewalld: install firewall rule
sudo cp firewall/lan-mouse.xml /etc/firewalld/services
# -> enable the service in firewalld settings
```

Instead of downloading from the releases, the `lan-mouse` binary
can be easily compiled via cargo or nix:

### Compiling and installing manually:
```sh
# compile in release mode
cargo build --release

# install lan-mouse
sudo cp target/release/lan-mouse /usr/local/bin/
```

### Compiling and installing via cargo:
```sh
# will end up in ~/.cargo/bin
cargo install lan-mouse
```

### Compiling and installing via nix:
```sh
# you can find the executable in result/bin/lan-mouse
nix-build
```
### Conditional compilation
Support for other platforms is omitted automatically based on the active
rust toolchain.

Additionally, available backends and frontends can be configured manually via
[cargo features](https://doc.rust-lang.org/cargo/reference/features.html).

E.g. if only support for sway is needed, the following command produces
an executable with support for only the `layer-shell` capture backend
and `wlroots` emulation backend:
```sh
cargo build --no-default-features --features layer_shell_capture,wlroots_emulation
```
For a detailed list of available features, checkout the [Cargo.toml](./Cargo.toml)
</details>



## Development

### Git pre-commit hook

This repository includes a local git hooks directory `.githooks/` with a `pre-commit` script that enforces formatting, lints, and tests before allowing a commit.  It is optional to enable it, but it will prevent you from committing code with failing unit tests or that needs clippy/fmt fixes. To enable the hook locally:

1. Make the hook executable:

```sh
chmod +x .githooks/pre-commit
```

2. Point git to the hooks directory (one-time per clone):

```sh
git config core.hooksPath .githooks
```

The `pre-commit` script runs `cargo fmt --all` (and fails if files were modified), `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and `cargo test --workspace --all-features`.

### Dependencies & Compiling from Source
<details>
    <summary>MacOS</summary>

```sh
# Install dependencies
brew install libadwaita pkg-config imagemagick
cargo install cargo-bundle
# Create the macOS icon file
scripts/makeicns.sh
# Create the .app bundle
cargo bundle
# Copy all dynamic libraries into the bundle, and update the bundle to find them there
scripts/copy-macos-dylib.sh
```
</details>

<details>
    <summary>Ubuntu and derivatives</summary>

```sh
sudo apt install libadwaita-1-dev libgtk-4-dev libx11-dev libxtst-dev
```
</details>

<details>
    <summary>Arch and derivatives</summary>

```sh
sudo pacman -S libadwaita gtk libx11 libxtst
```
</details>

<details>
    <summary>Fedora and derivatives</summary>

```sh
sudo dnf install libadwaita-devel libXtst-devel libX11-devel
```
</details>
<details>
    <summary>Nix</summary>

```sh
nix-shell .
```
</details>
<details>
    <summary>Nix (flake)</summary>

```sh
nix develop
```
</details>

<details>
    <summary>Windows</summary>

- First install [Rust](https://www.rust-lang.org/tools/install).

- Then follow the instructions at [gtk-rs.org](https://gtk-rs.org/gtk4-rs/stable/latest/book/installation_windows.html)

*TLDR:*

Build gtk from source

- The following commands should be run in an **admin power shell** instance:
```sh
# install chocolatey
Set-ExecutionPolicy Bypass -Scope Process -Force; iex ((New-Object System.Net.WebClient).DownloadString('https://community.chocolatey.org/install.ps1'))

# install gvsbuild dependencies
choco install python git msys2 visualstudio2022-workload-vctools
```

- The following commands should be run in a **regular power shell** instance:

```sh
# install gvsbuild with python
python -m pip install --user pipx
python -m pipx ensurepath
```

- Relaunch your powershell instance so the changes in the environment are reflected.
```sh
pipx install gvsbuild

# build gtk + libadwaita
gvsbuild build gtk4 libadwaita librsvg adwaita-icon-theme
```

- **Make sure to add the directory** `C:\gtk-build\gtk\x64\release\bin`
[**to the `PATH` environment variable**]((https://learn.microsoft.com/en-us/previous-versions/office/developer/sharepoint-2010/ee537574(v=office.14))). Otherwise the project will fail to build.

To avoid building GTK from source, it is possible to disable
the gtk frontend (see conditional compilation).
</details>

## Usage
<details>
    <summary>Gtk Frontend</summary>

By default the gtk frontend will open when running `lan-mouse`.

To connect a device you want to control, simply click the `Add` button and enter the hostname
of the device.

On the *remote* device, authorize your *local* device for incoming traffic using the `Authorize` button
under the "Incoming Connections" section.
The fingerprint for authorization can be found under the general section of your *local* device.
It is of the form "aa:bb:cc:..."

Authorized devices can be persisted using the configuration file (see [Configuration](#configuration)).

If the device still can not be entered, make sure you have UDP port `4242` (or the one selected) opened up in your firewall.
</details>

<details>
    <summary>Command Line Interface</summary>

The cli interface can be accessed by passing `cli` as a commandline argument.
Use
```sh
lan-mouse cli help
```
 to list the available commands and
```sh
lan-mouse cli <cmd> help
```
for information on how to use a specific command.

</details>

<details>
    <summary>Daemon Mode</summary>

Lan Mouse can be launched in daemon mode to keep it running in the background (e.g. for use in a systemd-service).

To do so, use the `daemon` subcommand:

```sh
lan-mouse daemon
```

The daemon logs its own certificate fingerprint at startup. Add it to `authorized_fingerprints` on the other device (see [Configuration](#configuration)).
</details>

## Systemd Service

In order to start lan-mouse with a graphical session automatically,
the [systemd-service](service/lan-mouse.service) can be used:

Copy the file to `~/.config/systemd/user/` and enable the service:

```sh
cp service/lan-mouse.service ~/.config/systemd/user
systemctl --user daemon-reload
systemctl --user enable --now lan-mouse.service
```
> [!Important]
> Make sure to point `ExecStart=/usr/bin/lan-mouse daemon` to the actual `lan-mouse` binary (in case it is not under `/usr/bin`, e.g. when installed manually.


## Configuration
To automatically load clients on startup, the file `$XDG_CONFIG_HOME/lan-mouse/config.toml` is parsed.
`$XDG_CONFIG_HOME` defaults to `~/.config/`.

To create this file you can copy the following example config:

### Example config
> [!TIP]
> key symbols in the release bind are named according
> to their names in [input-event/src/scancode.rs#L172](input-event/src/scancode.rs#L176).
> This is bound to change

```toml
# example configuration

# configure release bind
release_bind = [ "KeyA", "KeyS", "KeyD", "KeyF" ]

# optional port (defaults to 4242)
port = 4242

# optional clipboard sharing on macOS and Windows ("listen" or "connect")
# clipboard = "listen"

# list of authorized tls certificate fingerprints that
# are accepted for incoming traffic
[authorized_fingerprints]
"bc:05:ab:7a:a4:de:88:8c:2f:92:ac:bc:b8:49:b8:24:0d:44:b3:e6:a4:ef:d7:0b:6c:69:6d:77:53:0b:14:80" = "iridium"

# define a client on the right side with host name "iridium"
[[clients]]
# position (left | right | top | bottom)
position = "right"
# hostname
hostname = "iridium"
# activate this client immediately when lan-mouse is started
activate_on_startup = true
# optional list of (known) ip addresses
ips = ["192.168.178.156"]

# define a client on the left side with IP address 192.168.178.189
[[clients]]
position = "left"
# The hostname is optional: When no hostname is specified,
# at least one ip address needs to be specified.
hostname = "thorium"
# ips for ethernet and wifi
ips = ["192.168.178.189", "192.168.178.172"]
# optional port
port = 4242
```

Where `left` can be either `left`, `right`, `top` or `bottom`.

## Roadmap
- [x] Graphical frontend (gtk + libadwaita)
- [x] respect xdg-config-home for config file location.
- [x] IP Address switching
- [x] Liveness tracking Automatically ungrab mouse when client unreachable
- [x] Liveness tracking: Automatically release keys, when server offline
- [x] MacOS KeyCode Translation
- [x] Libei Input Capture
- [x] MacOS Input Capture
- [x] Windows Input Capture
- [x] Encryption
- [ ] X11 Input Capture
- [ ] Latency measurement and visualization
- [ ] Bandwidth usage measurement and visualization
- [x] Clipboard support (macOS and Windows)
- [ ] Clipboard support on Linux


## Detailed OS Support

In order to use a device for sending events, an **input-capture** backend is required, while receiving events requires
a supported **input-emulation** *and* **input-capture** backend.

A suitable backend is chosen automatically based on the active desktop environment / compositor.

The following sections detail the emulation and capture backends provided by lan-mouse and their support in desktop environments / operating systems.

### Input Emulation Support

| Desktop / Backend         | wlroots                  | libei                    | remote-desktop portal    | windows                  |   macos                                | x11                |
|---------------------------|--------------------------|--------------------------|--------------------------|--------------------------|----------------------------------------|--------------------|
| Wayland (wlroots)         | :heavy_check_mark:       |                          |                          |                          |                                        |                    |
| Wayland (KDE)             |                          | :heavy_check_mark:       | :heavy_check_mark:       |                          |                                        |                    |
| Wayland (Gnome)           |                          | :heavy_check_mark:       | :heavy_check_mark:       |                          |                                        |                    |
| Windows                   |                          |                          |                          | :heavy_check_mark:       |                                        |                    |
| MacOS                     |                          |                          |                          |                          |   :heavy_check_mark:                   |                    |
| X11                       |                          |                          |                          |                          |                                        | :heavy_check_mark: |

- `wlroots`: This backend makes use of the [wlr-virtual-pointer-unstable-v1](https://wayland.app/protocols/wlr-virtual-pointer-unstable-v1) and [virtual-keyboard-unstable-v1](https://wayland.app/protocols/virtual-keyboard-unstable-v1) protocols and is supported by most wlroots based compositors.
- `libei`: This backend uses [libei](https://gitlab.freedesktop.org/libinput/libei) and is supported by GNOME >= 45 or KDE Plasma >= 6.1.
- `xdp`: This backend uses the [freedesktop remote-desktop-portal](https://flatpak.github.io/xdg-desktop-portal/#gdbus-org.freedesktop.portal.RemoteDesktop) and is supported on GNOME and Plasma.
- `x11`: Backend for X11 sessions.
- `windows`: Backend for Windows.
- `windows-fakerinput`: Optional Windows HID mouse and keyboard backend; requires the [FakerInput driver and configuration](#windows-hid-input-fakerinput).
- `windows-usbip` (private testing only) routes keyboard input through a local [USB/IP keyboard](DOC.md#windows-usbip-keyboard) and uses FakerInput for mouse and media keys.
- `macos`: Backend for MacOS.



### Input Capture Support

| Desktop / Backend         | layer-shell              | libei                    | windows                  |   macos                                | x11 |
|---------------------------|--------------------------|--------------------------|--------------------------|----------------------------------------|-----|
| Wayland (wlroots)         | :heavy_check_mark:       |                          |                          |                                        |     |
| Wayland (KDE)             | :heavy_check_mark:       | :heavy_check_mark:       |                          |                                        |     |
| Wayland (Gnome)           |                          | :heavy_check_mark:       |                          |                                        |     |
| Windows                   |                          |                          | :heavy_check_mark:       |                                        |     |
| MacOS                     |                          |                          |                          |   :heavy_check_mark:                   |     |
| X11                       |                          |                          |                          |                                        | WIP |

- `layer-shell`: This backend creates a single pixel wide window on the edges of Displays to capture the cursor using the [layer-shell protocol](https://wayland.app/protocols/wlr-layer-shell-unstable-v1).
- `libei`: This backend uses [libei](https://gitlab.freedesktop.org/libinput/libei) and is supported by GNOME >= 45 or KDE Plasma >= 6.1.
- `windows`: Backend for input capture on Windows.
- `macos`: Backend for input capture on MacOS.
- `x11`: TODO (not yet supported)

### Local Windows secure desktop support

This checkout contains an experimental Windows service backport for UAC input. See [installation, rollback and verification limits](tools/windows-service/README.md). The normal user daemon does not acquire secure desktop access.
