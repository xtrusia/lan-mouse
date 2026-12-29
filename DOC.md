# General Software Architecture

## Events

Each instance of lan-mouse can emit and receive events, where
an event is either a mouse or keyboard event for now.

The general Architecture is shown in the following flow chart:
```mermaid
graph TD
    A[Wayland Backend] -->|WaylandEvent| D{Input}
    B[X11 Backend] -->|X11Event| D{Input}
    C[Windows Backend] -->|WindowsEvent| D{Input}
    D -->|Abstract Event| E[Emitter]
    E -->|Udp Event| F[Receiver]
    F -->|Abstract Event| G{Dispatcher}
    G -->|Wayland Event| H[Wayland Backend]
    G -->|X11 Event| I[X11 Backend]
    G -->|Windows Event| J[Windows Backend]
```

### Input
The input component is responsible for translating inputs from a given backend
to a standardized format and passing them to the event emitter.

### Emitter
The event emitter serializes events and sends them over the network
to the correct client.

### Receiver
The receiver receives events over the network and deserializes them into
the standardized event format.

### Dispatcher
The dispatcher component takes events from the event receiver and passes them
to the correct backend corresponding to the type of client.


## Requests

// TODO this currently works differently

Aside from events, requests can be sent via a simple protocol.
For this, a simple tcp server is listening on the same port as the udp
event receiver and accepts requests for connecting to a device or to
request the keymap of a device.

```mermaid
sequenceDiagram
    Alice->>+Bob: Request Connection (secret)
    Bob-->>-Alice: Ack (Keyboard Layout)
```

## Problems
The general Idea is to have a bidirectional connection by default, meaning
any connected device can not only receive events but also send events back.

This way when connecting e.g. a PC to a Laptop, either device can be used
to control the other.

It needs to be ensured, that whenever a device is controlled the controlled
device does not transmit the events back to the original sender.
Otherwise events are multiplied and either one of the instances crashes.

To keep the implementation of input backends simple this needs to be handled
on the server level.

## Device State - Active and Inactive
To solve this problem, each device can be in exactly two states:

Either events are sent or received.

This ensures that
- a) Events can never result in a feedback loop.
- b) As soon as a virtual input enters another client, lan-mouse will stop receiving events,
which ensures clients can only be controlled directly and not indirectly through other clients.


### Reachable clients

Lan Mouse connects to active clients in the background and checks every second whether they respond and accept input. The barrier at the edge of the screen exists only while the client is reachable, so the pointer never leaves towards a device that is turned off. Both devices can configure each other as clients to allow control in both directions.

### Place of the pointer at the edge

`Enter` contains the place where the pointer left the screen, as a fraction of the edge that it crossed, and the other device moves its pointer to the same fraction of its own edge. Only the monitors at the outermost edge count, so the full height of a small screen corresponds to the full height of a large one. The capture backends for macOS and Windows support this. `Enter` without this value, for example from an older version, leaves the pointer where it was.

`Leave` does not contain the place. If only one device has configured the other one as a client, the pointer therefore returns at the height where it left.

### Clipboard sharing

The listening side accepts TLS 1.3 connections on the TCP port with the same number as the UDP input port. Both sides present the certificate that they use for input and accept only fingerprints from `authorized_fingerprints`. Clipboard data has its own connection, so a large image does not delay input.

Every 500 ms the connecting side sends either its new clipboard content or a poll, and the listening side answers with its own new content. If both clipboards changed in between, the connecting side wins. Content that was copied before the connection was established is not sent. Content that macOS applications mark as `org.nspasteboard.ConcealedType`, such as passwords, is not read. Clipboard content is never written to the log.

The Windows service reads `clipboard` from its own configuration and runs either the listening or the connecting side in a separate process with the privileges of the logged-in user. This process uses the certificate in `%LOCALAPPDATA%\lan-mouse`, which must be the one the other device has authorized, and logs to `clipboard.log` in the same directory. For [two Windows PCs](README.md#two-windows-pcs), set one service to `clipboard = "listen"` and the other to `clipboard = "connect"`. The listener uses the port from the service configuration. Windows defaults to connecting when paired with a Mac.

### Pairing

The setup windows in `tools/setup` run `lan-mouse pair`, which finds the other device and exchanges the certificate fingerprints. Afterwards they pass the result to the install script, which changes the configuration with `lan-mouse configure`.

By default Windows sends a UDP broadcast to port 4243 every second and the Mac answers it. Windows opens a TLS 1.3 connection on the same TCP port regardless of which device requested pairing.

For a Windows pair, one setup window runs `pair --listen` and answers in place of the Mac. While listening, the installer allows TCP and UDP on port 4243 for the setup copy of `lan-mouse.exe` from the local subnet. Leaving that mode closes the helper’s input and removes its two rules. On confirmation, the listener gets `-Clipboard listen` and the other PC gets `-Clipboard connect`. Either PC can initiate pairing.

At this point both sides accept any certificate. The six digit code shows whether somebody relays the connection: it is a hash of both certificate fingerprints and of one random number from each side. The connecting side first sends only a hash of its number, so nobody can search for numbers that result in equal codes. Nothing is saved before both users have confirmed the code. Beacons are not authenticated, so only addresses that the other device also sent over this connection are saved.

### macOS display sleep

Display sleep releases remote input and held keys. After wake, a previously captured pointer returns to the main Mac display, with refreshed display bounds. `CaptureEvent::End` reports a backend release to the service; it does not change the network protocol.

### Mouse button release

Input emulation tracks held mouse buttons per client and releases them when that client leaves, disconnects, or emulation terminates. Button-up events without a recorded button-down are still forwarded, so they can clear a held button after a reconnect.

### Windows HID input

With the signed FakerInput 0.1.1 driver installed, set `emulation_backend = "windows-fakerinput"` to send mouse movement, buttons, scrolling and supported keyboard keys through HID. Keyboard reports preserve left/right modifiers and up to six simultaneous ordinary keys; Windows handles key repeat. Media and volume keys use the driver's consumer report. Keys outside the driver's descriptor, including F13–F24 and dedicated Hangul/Hanja keys, retain the normal Windows input path.

This mode requires the driver and fails to start if its control interface cannot be opened. Omit the setting or select `windows` to restore the default backend. Closing the backend releases its mouse buttons and keyboard keys. Stop clients using FakerInput before uninstalling it through its installer.

### Windows USB/IP keyboard

For private testing, set `emulation_backend = "windows-usbip"` on the Windows receiver and restart Lan Mouse. The backend requires FakerInput and looks for the [usbip-win2](https://github.com/vadimgrn/usbip-win2) client at `%ProgramFiles%\USBip\usbip.exe`. It uses [test ID 1209:0001](https://pid.codes/1209/0001/), which is not unique. Do not distribute devices with this ID.

Lan Mouse opens one loopback connection to a virtual keyboard. The physical keyboard stays on the sender. The receiver waits for the client to attach and poll the keyboard before forwarding modifiers and up to six ordinary keys. Mouse and media input still use FakerInput. Leaving the screen releases held keys without disconnecting the virtual keyboard.

Check the log for `USB/IP keyboard ready`. Lan Mouse attaches in the background and retries after startup failures, disconnects, a full queue or a report waiting three seconds for a host poll. Retries start after one second and back off to 30 seconds. Mouse input continues during attachment. Keyboard input uses FakerInput until the keyboard is ready and any keys pressed through FakerInput have been released. After a disconnect, release and press any held keys again. Old keystrokes are never replayed on a new connection.

If a new attach fails and Windows still lists the virtual keyboard, Lan Mouse checks for an orphaned device. A controller restart requires the Lan Mouse USB serial `LANMOUSEKBD01`, a dedicated `usbip2_ude` controller with only that keyboard, and a successful `usbip port` check showing no imports. The worker targets that controller instance at most once a minute. Other devices or an inconclusive check prevent a restart. To disable the experiment, restore `windows-fakerinput` and restart Lan Mouse.
