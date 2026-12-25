// Window that pairs this Mac with a Windows device, installs Lan Mouse and
// changes its settings. `lan-mouse pair`, `lan-mouse configure` and
// install-macos.sh do the work, they are in the resources of the bundle.

import Combine
import SwiftUI

let isKorean = Locale.preferredLanguages.first?.hasPrefix("ko") ?? false

func text(_ korean: String, _ english: String) -> String {
    isKorean ? korean : english
}

// MARK: - Output of lan-mouse

enum Side: String, Codable, CaseIterable {
    case left, right, top, bottom

    var label: String {
        switch self {
        case .left: return text("왼쪽", "Left")
        case .right: return text("오른쪽", "Right")
        case .top: return text("위", "Above")
        case .bottom: return text("아래", "Below")
        }
    }
}

/// printed by `lan-mouse configure`
struct Settings: Decodable {
    struct Device: Decodable {
        let addresses: [String]
        var position: Side
    }

    var devices: [Device]
    var names: [String]
    var clipboard: Bool

    func changes(from saved: Settings) -> [String] {
        var arguments = [String]()
        if devices.count == 1, let device = devices.first, device.position != saved.devices.first?.position {
            arguments += ["--position", device.position.rawValue]
        }
        if clipboard != saved.clipboard {
            arguments += ["--clipboard", String(clipboard)]
        }
        return arguments
    }
}

/// printed by `lan-mouse pair`, every event has one of the keys
struct PairEvent: Decodable {
    struct Device: Decodable, Identifiable {
        let id: String
        let name: String
        let address: String
    }

    struct Code: Decodable {
        let code: String
        let name: String
        let choosePosition: Bool
    }

    struct Peer: Decodable {
        let name: String
        let fingerprint: String
        let addresses: [String]
        let position: Side
    }

    var ready: [String]?
    var devices: [Device]?
    var code: Code?
    var paired: Peer?
    var failed: String?
}

// MARK: - Child processes

enum Files {
    static let program = Bundle.main.resourceURL!.appendingPathComponent("lan-mouse")
    static let script = Bundle.main.resourceURL!.appendingPathComponent("install-macos.sh")
    // the same paths as in install-macos.sh
    static let installed = home("Library/Application Support/Lan Mouse/lan-mouse")
    static let log = home("Library/Logs/lan-mouse.log")

    private static func home(_ path: String) -> URL {
        URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent(path)
    }
}

/// Child process whose output lines are handled on the main thread.
@MainActor
final class Child {
    private let process = Process()
    private let input = Pipe()

    init(
        _ executable: URL, _ arguments: [String],
        onLine: @escaping @MainActor (String) -> Void,
        onExit: @escaping @MainActor (Int32) -> Void
    ) throws {
        let output = Pipe()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = input
        process.standardOutput = output
        process.standardError = output
        try process.run()
        let process = process
        Task.detached {
            do {
                for try await line in output.fileHandleForReading.bytes.lines {
                    await onLine(line)
                }
            } catch {
                await onLine("ERROR: \(error.localizedDescription)")
            }
            process.waitUntilExit()
            let status = process.terminationStatus
            await onExit(status)
        }
    }

    func send(_ command: some Encodable) {
        guard let line = try? JSONEncoder().encode(command) else { return }
        // fails if the process has ended, which is handled by onExit
        try? input.fileHandleForWriting.write(contentsOf: line + Data("\n".utf8))
    }

    func closeInput() {
        try? input.fileHandleForWriting.close()
    }
}

// MARK: - Model

@MainActor
final class Model: ObservableObject {
    enum Screen {
        case portInUse
        case find
        case code(PairEvent.Code)
        case waiting(String)
        case working
        case permission
        case settings
    }

    enum Connection {
        case connected, disconnected, permissionMissing
    }

    @Published var screen = Screen.find
    @Published var message: String?
    @Published var settings: Settings?
    private var savedSettings: Settings?

    var changes: [String] {
        guard let settings, let savedSettings else { return [] }
        return settings.changes(from: savedSettings)
    }

    func discardChanges() {
        settings = savedSettings
    }

    @Published var connection = Connection.disconnected
    @Published var updateAvailable = false

    // search
    @Published var addresses: [String] = []
    @Published var devices: [PairEvent.Device] = []
    @Published var connectingTo: PairEvent.Device?
    @Published var networkBlocked = false
    @Published var side = Side.left

    private var pairing: Child?
    private var installer: Child?
    private var logSize: UInt64 = 0

    var isInstalled: Bool {
        FileManager.default.fileExists(atPath: Files.installed.path)
    }

    var peerName: String {
        // the configuration does not tell which name belongs to a device
        if let names = settings?.names, names.count == 1 { return names[0] }
        return settings?.devices.first?.addresses.first ?? text("다른 컴퓨터", "the other computer")
    }

    func start() {
        if isInstalled { showSettings() } else { find() }
    }

    // MARK: Search and pairing

    func find() {
        // the installation would fail after the other device has changed its configuration
        guard isInstalled || inputPortIsFree() else {
            screen = .portInUse
            return
        }
        screen = .find
        devices = []
        connectingTo = nil
        guard pairing == nil else { return }
        let name = Host.current().localizedName ?? "Mac"
        do {
            pairing = try Child(
                Files.program, ["pair", "--name=\(name)"],
                onLine: { [weak self] line in self?.handlePairing(line) },
                onExit: { [weak self] status in
                    guard let self, status != 0 else { return }
                    self.pairing = nil
                    self.message = text(
                        "컴퓨터 찾기가 중단되었습니다. 이 창을 닫고 다시 여세요.",
                        "The search has stopped. Close and reopen this window.")
                })
        } catch {
            message = error.localizedDescription
        }
    }

    func stopFinding() {
        pairing?.closeInput()
        pairing = nil
    }

    func connect(_ device: PairEvent.Device) {
        message = nil
        connectingTo = device
        pairing?.send(["connect": device.id])
    }

    func accept(_ code: PairEvent.Code) {
        pairing?.send(["accept": code.choosePosition ? side.rawValue : nil])
        screen = .waiting(code.name)
    }

    func cancelPairing() {
        pairing?.send("cancel")
        screen = .find
        connectingTo = nil
    }

    private func handlePairing(_ line: String) {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        if line == "\"blocked\"" {
            networkBlocked = true
        }
        // other lines are log messages
        guard pairing != nil, let event = try? decoder.decode(PairEvent.self, from: Data(line.utf8))
        else { return }
        if let addresses = event.ready {
            self.addresses = addresses
        } else if let devices = event.devices {
            self.devices = devices
            networkBlocked = networkBlocked && devices.isEmpty
        } else if let code = event.code {
            message = nil
            screen = .code(code)
        } else if let peer = event.paired {
            stopFinding()
            install([
                "--peer", peer.addresses.joined(separator: ","), "--fingerprint", peer.fingerprint,
                "--position", peer.position.rawValue, "--name", peer.name,
            ])
        } else if let failure = event.failed {
            let name = connectingTo?.name ?? text("다른 컴퓨터", "The other computer")
            screen = .find
            connectingTo = nil
            switch failure {
            case "unreachable":
                message = text("\(name)에서 응답이 없습니다.", "\(name) does not answer.")
            case "rejected":
                message = text("다른 컴퓨터에서 취소했습니다.", "Canceled on the other computer.")
            case "timeout":
                message = text("확인 시간이 지났습니다.", "The confirmation timed out.")
            default:
                message = text("연결이 끊어졌습니다. 다시 시도하세요.", "The connection was lost. Try again.")
            }
        }
    }

    // MARK: Installation and settings

    /// Without arguments this only updates the program.
    func install(_ arguments: [String]) {
        guard installer == nil else { return }
        message = nil
        var failure: String?
        if case .settings = screen {} else { screen = .working }
        do {
            installer = try Child(
                URL(fileURLWithPath: "/bin/bash"), [Files.script.path] + arguments,
                onLine: { [weak self] line in
                    if line.hasPrefix("ERROR: ") { failure = String(line.dropFirst(7)) }
                    if line.hasPrefix("Waiting for the permission") { self?.screen = .permission }
                },
                onExit: { [weak self] status in
                    guard let self else { return }
                    self.installer = nil
                    self.start()
                    if status != 0 { self.message = self.describe(failure) }
                })
            // the script would ask for the other device on a terminal
            installer?.closeInput()
        } catch {
            start()
            message = error.localizedDescription
        }
    }

    var isInstalling: Bool { installer != nil }

    private func describe(_ failure: String?) -> String {
        guard let failure else {
            return text("설치하지 못했습니다.", "The installation failed.")
        }
        return failure
    }

    private func inputPortIsFree() -> Bool {
        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = in_port_t(4242).bigEndian
        let descriptor = socket(AF_INET, SOCK_DGRAM, 0)
        defer { close(descriptor) }
        return withUnsafeBytes(of: &address) { bytes in
            let pointer = bytes.bindMemory(to: sockaddr.self).baseAddress
            return bind(descriptor, pointer, socklen_t(bytes.count)) == 0
        }
    }

    func uninstall() {
        install(["--uninstall"])
    }

    func showSettings() {
        screen = .settings
        stopFinding()
        savedSettings = nil
        settings = nil
        logSize = 0
        updateStatus()
        updateAvailable = !FileManager.default.contentsEqual(
            atPath: Files.program.path, andPath: Files.installed.path)
        var output = ""
        _ = try? Child(
            Files.program, ["configure"],
            onLine: { line in if line.hasPrefix("{") { output = line } },
            onExit: { [weak self] _ in
                guard let self else { return }
                self.settings = try? JSONDecoder().decode(Settings.self, from: Data(output.utf8))
                self.savedSettings = self.settings
                if self.settings == nil {
                    self.message = text(
                        "설정 파일을 읽을 수 없습니다.", "The configuration file cannot be read.")
                }
            })
    }

    /// The daemon logs when the other device appears and disappears.
    func updateStatus() {
        let attributes = try? FileManager.default.attributesOfItem(atPath: Files.log.path)
        guard let size = attributes?[.size] as? UInt64, size != logSize else { return }
        logSize = size
        guard let data = try? Data(contentsOf: Files.log) else { return }
        let events = [
            "is reachable", "is not reachable", "permission is required", "certificate fingerprint:",
        ]
        let lines = String(decoding: data, as: UTF8.self).split(separator: "\n")
        switch lines.last(where: { line in events.contains { line.contains($0) } }) {
        case let line? where line.contains("is reachable"): connection = .connected
        case let line? where line.contains("permission is required"): connection = .permissionMissing
        default: connection = .disconnected
        }
    }
}

// MARK: - Views

/// Places the other device next to this Mac.
struct SidePicker: View {
    let name: String
    @Binding var side: Side

    var body: some View {
        Grid(horizontalSpacing: 6, verticalSpacing: 6) {
            GridRow { gap; place(.top); gap }
            GridRow {
                place(.left)
                Text(text("이 Mac", "This Mac"))
                    .frame(width: 108, height: 52)
                    .overlay(RoundedRectangle(cornerRadius: 6).stroke(.secondary))
                place(.right)
            }
            GridRow { gap; place(.bottom); gap }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(text("\(name)의 위치", "Position of \(name)"))
    }

    private var gap: some View {
        Color.clear.frame(width: 108, height: 52)
    }

    private func place(_ place: Side) -> some View {
        Button {
            side = place
        } label: {
            Text(place == side ? name : place.label)
                .lineLimit(2)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 6)
                .frame(width: 108, height: 52)
                .foregroundStyle(place == side ? Color.white : Color.secondary)
                .background(
                    place == side ? AnyShapeStyle(Color.accentColor) : AnyShapeStyle(.quaternary),
                    in: RoundedRectangle(cornerRadius: 6))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(place.label)
        .accessibilityAddTraits(place == side ? .isSelected : [])
    }
}

struct PortInUseView: View {
    @EnvironmentObject var model: Model

    var body: some View {
        VStack(spacing: 12) {
            Text(
                text(
                    "다른 Lan Mouse가 이미 실행 중입니다. 그 프로그램을 종료한 뒤 다시 시도하세요.",
                    "Another Lan Mouse is already running. Quit it and try again.")
            ).multilineTextAlignment(.center)
            Button(text("다시 시도", "Try Again")) { model.find() }
                .keyboardShortcut(.defaultAction)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct FindView: View {
    @EnvironmentObject var model: Model

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(text("연결할 컴퓨터", "Connect a computer")).font(.title2.bold())
            if model.settings?.devices.isEmpty == false {
                Text(text("새 연결을 확인하면 기존 연결이 교체됩니다.",
                          "Pairing a new computer replaces the current one."))
            }
            if model.networkBlocked {
                Text(
                    text(
                        "컴퓨터를 찾으려면 로컬 네트워크에서 Lan Mouse Setup을 켜세요.",
                        "Enable Lan Mouse Setup under Local Network to find computers."))
                Button(text("시스템 설정 열기", "Open System Settings")) {
                    openSettings("Privacy_LocalNetwork")
                }
            } else if model.devices.isEmpty {
                Spacer()
                VStack(spacing: 10) {
                    ProgressView()
                    Text(
                        text(
                            "윈도우 컴퓨터에서도 Lan Mouse Setup을 여세요.",
                            "Open Lan Mouse Setup on the Windows computer, too."))
                }
                .frame(maxWidth: .infinity)
            } else {
                ForEach(model.devices) { device in
                    HStack {
                        Image(systemName: "pc").accessibilityHidden(true)
                        VStack(alignment: .leading) {
                            Text(device.name)
                            Text(device.address).font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if model.connectingTo?.id == device.id {
                            ProgressView().controlSize(.small)
                        } else {
                            Button(text("연결", "Connect")) { model.connect(device) }
                                .disabled(model.connectingTo != nil)
                        }
                    }
                }
            }
            Spacer()
            HStack {
                // to be entered on Windows if broadcasts do not arrive
                if let address = model.addresses.first {
                    Text(text("이 Mac의 주소: \(address)", "Address of this Mac: \(address)"))
                        .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                }
                Spacer()
                if model.isInstalled {
                    Button(text("취소", "Cancel")) {
                        model.message = nil
                        model.showSettings()
                    }
                        .keyboardShortcut(.cancelAction)
                }
            }
        }
    }
}

struct CodeView: View {
    @EnvironmentObject var model: Model
    let code: PairEvent.Code

    var body: some View {
        VStack(spacing: 14) {
            Text(
                text(
                    "\(code.name)에도 같은 번호가 보이나요?",
                    "Does \(code.name) show the same number?")
            ).font(.headline)
            Text(code.code.prefix(3) + " " + code.code.suffix(3))
                .font(.system(size: 40, weight: .semibold).monospacedDigit())
                .textSelection(.enabled)
            if code.choosePosition {
                Text(text("\(code.name)의 위치", "Position of \(code.name)"))
                SidePicker(name: code.name, side: $model.side)
            }
            Spacer()
            HStack {
                Button(text("아니요", "No")) { model.cancelPairing() }
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button(text("같습니다", "Yes, connect")) { model.accept(code) }
                    .keyboardShortcut(.defaultAction)
            }
        }
    }
}

struct WaitingView: View {
    @EnvironmentObject var model: Model
    let name: String

    var body: some View {
        VStack(spacing: 12) {
            Spacer()
            ProgressView()
            Text(text("\(name)에서도 확인하세요.", "Confirm on \(name), too."))
            Spacer()
            Button(text("취소", "Cancel")) { model.cancelPairing() }
                .keyboardShortcut(.cancelAction)
        }
        .frame(maxWidth: .infinity)
    }
}

struct PermissionView: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(text("손쉬운 사용 권한", "Accessibility permission")).font(.title2.bold())
            Text(
                text(
                    "시스템 설정 → 개인정보 보호 및 보안 → 손쉬운 사용에서 lan-mouse를 켜세요.",
                    "Open System Settings → Privacy & Security → Accessibility and enable lan-mouse."
                ))
            Text(
                text(
                    "목록에 없으면 Finder에서 아래 파일을 찾아 권한 목록에 끌어다 놓으세요.",
                    "If lan-mouse is missing, drag this file from Finder into the list."))
            Text("~/Library/Application Support/Lan Mouse/lan-mouse")
                .font(.system(.caption, design: .monospaced))
                .textSelection(.enabled)
            HStack {
                Button(text("시스템 설정 열기", "Open System Settings")) {
                    openSettings("Privacy_Accessibility")
                }
                Button(text("Finder에서 보기", "Show in Finder")) {
                    NSWorkspace.shared.activateFileViewerSelecting([Files.installed])
                }
            }
            Text(text("이전 버전에서 이미 켰는데 계속 대기 중이면 기존 항목을 지우고 위 파일을 다시 추가하세요.",
                      "If access was enabled for an older version and setup still waits, remove the old entry and add this file again."))
                .font(.caption).foregroundStyle(.secondary)
            Spacer()
            HStack {
                ProgressView().controlSize(.small)
                Text(text("권한을 허용하면 자동으로 계속합니다.", "Setup continues when access is granted."))
                    .foregroundStyle(.secondary)
            }
        }
    }
}

struct SettingsView: View {
    @EnvironmentObject var model: Model
    @State private var confirmsRemoval = false
    private let timer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            status
            if let settings = model.settings, let device = settings.devices.first {
                if settings.devices.count == 1 {
                    SidePicker(
                        name: model.peerName,
                        side: Binding(
                            get: { device.position },
                            set: { side in
                                guard side != device.position else { return }
                                model.settings?.devices[0].position = side
                            })
                    )
                    .frame(maxWidth: .infinity)
                    Text(
                        text(
                            "위치를 바꾸면 \(model.peerName)에서도 반대쪽으로 바꾸세요.",
                            "After a change, select the opposite side on \(model.peerName)."))
                        .font(.caption).foregroundStyle(.secondary)
                }
                Toggle(
                    text("클립보드 공유 (텍스트 및 이미지)", "Share clipboard text and images"),
                    isOn: Binding(
                        get: { settings.clipboard },
                        set: { clipboard in
                            model.settings?.clipboard = clipboard
                        }))
            }
            Spacer()
            HStack {
                Button(text("제거…", "Remove…")) { confirmsRemoval = true }
                Spacer()
                if model.changes.isEmpty {
                    Button(text("다른 컴퓨터 연결", "Change computer")) {
                        model.message = nil
                        model.find()
                    }
                } else {
                    Button(text("취소", "Cancel")) { model.discardChanges() }
                        .keyboardShortcut(.cancelAction)
                }
                Button(applyLabel) { model.install(model.changes) }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!model.updateAvailable && model.changes.isEmpty)
            }
        }
        .disabled(model.isInstalling)
        .onReceive(timer) { _ in model.updateStatus() }
        .confirmationDialog(
            text("Lan Mouse를 제거할까요?", "Remove Lan Mouse?"), isPresented: $confirmsRemoval
        ) {
            Button(text("제거", "Remove"), role: .destructive) { model.uninstall() }
        } message: {
            Text(text("연결 설정은 남습니다.", "The configuration is kept."))
        }
    }

    private var applyLabel: String {
        guard model.updateAvailable else { return text("적용", "Apply") }
        return model.changes.isEmpty ? text("업데이트", "Update") : text("업데이트 및 적용", "Update and apply")
    }

    @ViewBuilder private var status: some View {
        if model.isInstalling {
            HStack {
                ProgressView().controlSize(.small)
                Text(text("적용하는 중", "Applying"))
            }
        } else if model.settings?.devices.isEmpty ?? false {
            Text(text("연결된 컴퓨터가 없습니다.", "No computer is connected.")).font(.headline)
        } else {
            switch model.connection {
            case .connected:
                Label {
                    Text(text("\(model.peerName)에 연결됨", "Connected to \(model.peerName)"))
                } icon: {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
                }.font(.headline)
            case .disconnected:
                Label(
                    text("\(model.peerName)에 연결되지 않음", "Not connected to \(model.peerName)"),
                    systemImage: "circle.dotted"
                ).font(.headline)
            case .permissionMissing:
                HStack {
                    Label(
                        text("손쉬운 사용 권한이 필요합니다.", "The Accessibility permission is missing."),
                        systemImage: "exclamationmark.triangle.fill"
                    ).font(.headline)
                    Spacer()
                    Button(text("권한 설정", "Allow access")) { model.install([]) }
                        .disabled(!model.changes.isEmpty)
                }
            }
        }
    }
}

struct ContentView: View {
    @EnvironmentObject var model: Model

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let message = model.message {
                Label(message, systemImage: "exclamationmark.triangle.fill")
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            switch model.screen {
            case .portInUse: PortInUseView()
            case .find: FindView()
            case .code(let code): CodeView(code: code)
            case .waiting(let name): WaitingView(name: name)
            case .working:
                ProgressView(text("설정하는 중", "Setting up"))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .permission: PermissionView()
            case .settings: SettingsView()
            }
        }
        .padding(20)
        .frame(width: 420, height: 400, alignment: .topLeading)
    }
}

func openSettings(_ pane: String) {
    let url = "x-apple.systempreferences:com.apple.preference.security?\(pane)"
    NSWorkspace.shared.open(URL(string: url)!)
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@main
struct SetupApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate
    @StateObject private var model = Model()

    var body: some Scene {
        Window("Lan Mouse Setup", id: "setup") {
            ContentView()
                .environmentObject(model)
                .onAppear { model.start() }
        }
        .windowResizability(.contentSize)
    }
}
