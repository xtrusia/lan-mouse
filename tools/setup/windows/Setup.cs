// Window that pairs this Windows device with a Mac or PC, installs Lan Mouse and
// changes its settings. `lan-mouse pair`, `lan-mouse configure` and
// install-windows.ps1 do the work, they are embedded in this program.
//
// Compiled with the C# 5 compiler that is part of Windows, see build.ps1.

using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Management;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Reflection;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Markup;
using System.Windows.Threading;

using Json = System.Collections.Generic.Dictionary<string, object>;

// shown by the UAC prompt
[assembly: AssemblyTitle("Lan Mouse Setup")]
[assembly: AssemblyVersion("0.11.0")]

static class Files
{
    // only administrators can write here, so nobody can replace the extracted programs
    public static string Extracted = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Lan Mouse Setup");
    // the same port and paths as in install-windows.ps1
    public static int Port = 4242;
    public static string Installed = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), @"Lan Mouse UAC\lan-mouse.exe");
    public static string Data = @"C:\ProgramData\lan-mouse";
    public static string Certificate = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"lan-mouse\lan-mouse.pem");

    public static string Program { get { return Path.Combine(Extracted, "lan-mouse.exe"); } }
    public static string Script { get { return Path.Combine(Extracted, "install-windows.ps1"); } }

    public static void Extract()
    {
        Directory.CreateDirectory(Extracted);
        foreach (var path in new[] { Program, Script })
        {
            using (var resource = Assembly.GetExecutingAssembly().GetManifestResourceStream(Path.GetFileName(path)))
            using (var file = File.Create(path))
            {
                resource.CopyTo(file);
            }
        }
    }

    public static void Clean()
    {
        try
        {
            Directory.Delete(Extracted, true);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { } // a program is still running
    }
}

/// Child process whose output lines are handled on the thread of the window.
class Child
{
    readonly Process process;

    public Child(string program, string arguments, Encoding encoding, Json environment,
        Action<string> onLine, Action<int> onExit)
    {
        var dispatcher = Dispatcher.CurrentDispatcher;
        var info = new ProcessStartInfo(program, arguments)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = encoding,
            StandardErrorEncoding = encoding,
        };
        foreach (var variable in environment)
        {
            info.EnvironmentVariables[variable.Key] = (string)variable.Value;
        }
        process = new Process { StartInfo = info };
        DataReceivedEventHandler handler = (sender, e) =>
        {
            if (e.Data != null) dispatcher.BeginInvoke(onLine, e.Data);
        };
        process.OutputDataReceived += handler;
        process.ErrorDataReceived += handler;
        process.Start();
        process.BeginOutputReadLine();
        process.BeginErrorReadLine();
        new Thread(() =>
        {
            process.WaitForExit(); // also waits for the remaining output
            dispatcher.BeginInvoke(onExit, process.ExitCode);
        }) { IsBackground = true }.Start();
    }

    public void Send(object command)
    {
        // StandardInput would use the code page of the console
        var line = Encoding.UTF8.GetBytes(new JavaScriptSerializer().Serialize(command) + "\n");
        try
        {
            process.StandardInput.BaseStream.Write(line, 0, line.Length);
            process.StandardInput.BaseStream.Flush();
        }
        catch (IOException) { } // the process has ended, see onExit
    }

    public void CloseInput()
    {
        try
        {
            process.StandardInput.Close();
        }
        catch (IOException) { }
    }
}

/// Places the other device next to this one.
class SidePicker
{
    static readonly string[] Sides = { "top", "left", "right", "bottom" };
    static readonly int[,] Cells = { { 0, 1 }, { 1, 0 }, { 1, 2 }, { 2, 1 } };

    readonly RadioButton[] buttons;
    bool updating;

    public readonly Grid Grid = new Grid();
    public string Device = "";
    public event Action<string> Changed;

    public SidePicker(Style style)
    {
        for (var i = 0; i < 3; i++)
        {
            Grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            Grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        }
        var center = new Border
        {
            BorderThickness = new Thickness(1),
            BorderBrush = SystemColors.GrayTextBrush,
            CornerRadius = new CornerRadius(4),
            Margin = new Thickness(3),
            Child = new TextBlock
            {
                Text = SetupWindow.T("이 PC", "This PC"),
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Center,
            },
        };
        Grid.SetRow(center, 1);
        Grid.SetColumn(center, 1);
        Grid.Children.Add(center);
        buttons = Sides.Select((side, i) =>
        {
            var button = new RadioButton { Style = style };
            AutomationProperties.SetName(button, Label(side));
            Grid.SetRow(button, Cells[i, 0]);
            Grid.SetColumn(button, Cells[i, 1]);
            button.Checked += delegate
            {
                ShowLabels();
                if (!updating && Changed != null) Changed(side);
            };
            Grid.Children.Add(button);
            return button;
        }).ToArray();
        Side = "right";
    }

    public string Side
    {
        get { return Sides[Array.FindIndex(buttons, b => b.IsChecked == true)]; }
        set
        {
            updating = true;
            buttons[Array.IndexOf(Sides, value)].IsChecked = true;
            updating = false;
            ShowLabels();
        }
    }

    void ShowLabels()
    {
        for (var i = 0; i < buttons.Length; i++)
        {
            buttons[i].Content = buttons[i].IsChecked == true ? Device : Label(Sides[i]);
        }
    }

    static string Label(string side)
    {
        switch (side)
        {
            case "left": return SetupWindow.T("왼쪽", "Left");
            case "right": return SetupWindow.T("오른쪽", "Right");
            case "top": return SetupWindow.T("위", "Above");
            default: return SetupWindow.T("아래", "Below");
        }
    }
}

class SetupWindow
{
    static readonly bool Korean = CultureInfo.CurrentUICulture.TwoLetterISOLanguageName == "ko";
    static readonly Json NoVariables = new Json();

    readonly Window window;
    readonly SidePicker codePicker, settingsPicker;
    readonly DispatcherTimer timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(1) };
    readonly bool hasFakerInput;

    Child pairing, pairingRules;
    bool listening;
    string connectingTo; // id of the device
    string deviceName = ""; // of the connection attempt
    bool choosesPosition;
    bool installing;
    bool updateAvailable;
    Json saved;
    string peerName = "";
    bool hasDevice;
    string connection = "";
    bool incomingConnected;
    long logPosition;

    public static string T(string korean, string english)
    {
        return Korean ? korean : english;
    }

    public SetupWindow()
    {
        using (var xaml = Assembly.GetExecutingAssembly().GetManifestResourceStream("Setup.xaml"))
        {
            window = (Window)XamlReader.Load(xaml);
        }
        var style = (Style)window.Resources["Side"];
        codePicker = new SidePicker(style);
        settingsPicker = new SidePicker(style);
        Find<ContentControl>("CodePicker").Content = codePicker.Grid;
        Find<ContentControl>("SettingsPicker").Content = settingsPicker.Grid;
        hasFakerInput = HasFakerInput();

        Text("FindTitle", T("연결할 컴퓨터", "Connect a computer"));
        Text("AddressHint", T("목록에 없으면 상대 컴퓨터에 표시된 주소를 입력하세요.", "Not listed? Enter the address shown on the other computer."));
        Text("PortInUseText", T("다른 Lan Mouse가 이미 실행 중입니다. 그 프로그램을 종료한 뒤 다시 시도하세요.",
            "Another Lan Mouse is already running. Quit it and try again."));
        AutomationProperties.SetName(Find<TextBox>("Address"), T("상대 컴퓨터 주소", "Other computer's address"));
        Button("SwitchRole", "", () => { StopSearch(); listening = !listening; ShowMessage(null); Search(); });
        Button("PortInUseRetry", T("다시 시도", "Try Again"), Search);
        Button("AddressFind", T("찾기", "Find"), FindAddress);
        Button("FindCancel", T("취소", "Cancel"), () => { ShowMessage(null); ShowSettings(); });
        Button("CodeNo", T("아니요", "No"), CancelPairing);
        Button("CodeYes", T("같습니다", "Yes, connect"), Accept);
        Button("WaitCancel", T("취소", "Cancel"), CancelPairing);
        Button("Remove", T("제거…", "Remove…"), Uninstall);
        Button("Apply", "", () => Install(Changes(), NoVariables));
        Button("Discard", T("취소", "Cancel"), () => ShowOptions(saved));
        Button("ConnectOther", T("다른 컴퓨터 연결", "Change computer"), () => { ShowMessage(null); Search(); });
        settingsPicker.Changed += side => RefreshApply();
        var receiveOnly = Find<CheckBox>("ReceiveOnly");
        receiveOnly.Content = T("마우스와 키보드 입력만 받기", "Receive mouse and keyboard input only");
        receiveOnly.Click += delegate { RefreshApply(); };
        var clipboard = Find<ComboBox>("Clipboard");
        var label = T("클립보드 공유", "Share clipboard");
        Text("ClipboardLabel", label);
        AutomationProperties.SetName(clipboard, label);
        clipboard.Items.Add(T("끔", "Off"));
        clipboard.Items.Add(T("다른 컴퓨터에 연결", "Connect to other computer"));
        clipboard.Items.Add(T("이 PC에서 연결 받기", "Accept connections on this PC"));
        clipboard.SelectionChanged += delegate { RefreshApply(); };
        var faker = Find<CheckBox>("FakerInput");
        faker.Content = T("FakerInput 드라이버로 입력", "Use the FakerInput driver");
        faker.Click += delegate { RefreshApply(); };
        Find<TextBox>("Address").GotFocus += delegate { Find<Button>("AddressFind").IsDefault = true; };
        Find<TextBox>("Address").LostFocus += delegate { Find<Button>("AddressFind").IsDefault = false; };
        timer.Tick += delegate { UpdateStatus(); };
        window.Closing += (sender, e) =>
        {
            // the script would leave a half finished installation
            e.Cancel = installing;
        };
        window.Closed += delegate { StopSearch(); };
    }

    public Window Window { get { return window; } }

    public void Start()
    {
        if (IsInstalled) ShowSettings(); else Search();
    }

    static bool IsInstalled { get { return File.Exists(Files.Installed); } }

    static bool HasFakerInput()
    {
        var query = "SELECT Name FROM Win32_PnPEntity WHERE Name = 'FakerInput Device'";
        using (var devices = new ManagementObjectSearcher(query).Get())
        {
            return devices.Count > 0;
        }
    }

    // --- controls

    T Find<T>(string name) where T : class
    {
        return (T)window.FindName(name);
    }

    void Text(string name, string text)
    {
        Find<TextBlock>(name).Text = text;
    }

    void Button(string name, string text, Action action)
    {
        Find<Button>(name).Content = text;
        Find<Button>(name).Click += delegate { action(); };
    }

    void Show(string name, bool visible)
    {
        Find<UIElement>(name).Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
    }

    void ShowPage(string page)
    {
        foreach (var name in new[] { "PortInUsePage", "FindPage", "CodePage", "WaitPage", "SettingsPage" })
        {
            Show(name, name == page);
        }
        timer.IsEnabled = page == "SettingsPage";
    }

    void ShowMessage(string message)
    {
        Text("Message", message ?? "");
        Show("Message", message != null);
    }

    void ShowWait(string text, bool cancelable)
    {
        Text("WaitText", text);
        Show("WaitCancel", cancelable);
        ShowPage("WaitPage");
    }

    // --- search and pairing

    void Search()
    {
        // the installation would fail after the other device has changed its configuration
        if (!IsInstalled && IPGlobalProperties.GetIPGlobalProperties().GetActiveUdpListeners().Any(l => l.Port == Files.Port))
        {
            ShowPage("PortInUsePage");
            return;
        }
        connectingTo = null;
        Show("ManualAddress", !listening);
        Show("LocalAddress", listening);
        Text("LocalAddress", "");
        Text("FindHint", IsInstalled && hasDevice
            ? T("새 연결을 확인하면 기존 연결이 교체됩니다.", "Pairing a new computer replaces the current one.")
            : T("두 컴퓨터에서 Lan Mouse Setup을 여세요.", "Open Lan Mouse Setup on both computers."));
        Text("SearchingText", listening ? T("다른 PC에서 이 PC를 선택하세요.", "Select this PC on the other computer.")
            : T("주변 컴퓨터 찾는 중…", "Looking for computers…"));
        Text("ListenHint", listening
            ? T("이 창이 열려 있는 동안 같은 네트워크의 PC가 연결을 요청할 수 있습니다.",
                "Nearby PCs on this network can request pairing while this window is open.")
            : T("Windows PC 두 대라면 한쪽에서만 아래 버튼을 누르세요.",
                "For two Windows PCs, press the button below on one PC only."));
        Find<Button>("SwitchRole").Content = listening ? T("검색으로 돌아가기", "Back to search")
            : T("이 PC에서 연결 받기", "Accept connections on this PC");
        ShowDevices(new object[0]);
        Show("FindCancel", IsInstalled);
        ShowPage("FindPage");
        if (listening)
        {
            // Only the listening PC needs inbound discovery and pairing traffic.
            Child rules = null;
            rules = new Child("powershell.exe",
                "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"" + Files.Script + "\" -PairingWindow",
                Encoding.UTF8, NoVariables,
                line => { if (rules == pairingRules && line == "READY") StartPairing(); },
                status =>
                {
                    if (rules != pairingRules) return;
                    StopSearch();
                    listening = false;
                    Search();
                    ShowMessage(T("연결을 받을 수 없습니다. 다른 PC에서 연결 받기를 선택하세요.",
                        "Cannot accept connections. Try accepting on the other PC."));
                });
            pairingRules = rules;
        }
        else StartPairing();
    }

    void StartPairing()
    {
        var name = Environment.MachineName;
        Child child = null;
        child = new Child(Files.Program,
            "--cert-path \"" + Files.Certificate + "\" pair \"--name=" + name + "\"" + (listening ? " --listen" : ""),
            Encoding.UTF8, NoVariables,
            line => { if (child == pairing) HandlePairing(line); },
            status =>
            {
                if (child != pairing) return;
                StopSearch();
                ShowPage("FindPage");
                ShowMessage(T("컴퓨터 찾기가 중단되었습니다. 이 창을 닫고 다시 여세요.",
                    "The search has stopped. Close and reopen this window."));
            });
        pairing = child;
    }

    void StopSearch()
    {
        if (pairing != null) pairing.CloseInput();
        pairing = null;
        if (pairingRules != null) pairingRules.CloseInput();
        pairingRules = null;
    }

    void Send(string command, object argument)
    {
        if (pairing != null) pairing.Send(new Json { { command, argument } });
    }

    void FindAddress()
    {
        IPAddress address;
        var valid = IPAddress.TryParse(Find<TextBox>("Address").Text.Trim(), out address)
            && address.AddressFamily == AddressFamily.InterNetwork;
        ShowMessage(valid ? null : T("주소는 192.168.0.10 같은 형식입니다.", "An address looks like 192.168.0.10."));
        if (valid) Send("find", address.ToString());
    }

    void ShowDevices(IEnumerable devices)
    {
        var list = Find<StackPanel>("Devices");
        list.Children.Clear();
        foreach (Json device in devices)
        {
            var id = (string)device["id"];
            var name = (string)device["name"];
            var button = new Button
            {
                Content = T("연결", "Connect"),
                IsEnabled = connectingTo == null,
                VerticalAlignment = VerticalAlignment.Center,
            };
            AutomationProperties.SetName(button, T(name + " 연결", "Connect " + name));
            button.Click += delegate
            {
                ShowMessage(null);
                connectingTo = id;
                deviceName = name;
                Send("connect", id);
                ShowWait(T(name + "에 연결하는 중", "Connecting to " + name), true);
            };
            var text = new StackPanel();
            text.Children.Add(new TextBlock { Text = name });
            text.Children.Add(new TextBlock
            {
                Text = (string)device["address"],
                Style = (Style)window.Resources["Hint"],
            });
            var row = new DockPanel { Margin = new Thickness(0, 0, 0, 12) };
            DockPanel.SetDock(button, Dock.Right);
            row.Children.Add(button);
            row.Children.Add(text);
            list.Children.Add(row);
        }
        Show("Searching", list.Children.Count == 0);
    }

    void CancelPairing()
    {
        if (pairing != null) pairing.Send("cancel");
        connectingTo = null;
        foreach (DockPanel row in Find<StackPanel>("Devices").Children) row.Children[0].IsEnabled = true;
        ShowPage("FindPage");
    }

    void Accept()
    {
        Send("accept", choosesPosition ? codePicker.Side : null);
        ShowWait(T(deviceName + "에서도 확인하세요.", "Confirm on " + deviceName + ", too."), true);
    }

    void HandlePairing(string line)
    {
        // other lines are log messages
        if (!line.StartsWith("{")) return;
        var e = new JavaScriptSerializer().Deserialize<Json>(line).First();
        switch (e.Key)
        {
            case "ready":
                var address = ((IEnumerable)e.Value).Cast<string>().FirstOrDefault();
                if (listening && address != null) Text("LocalAddress", T("이 PC 주소  ", "This PC  ") + address);
                break;
            case "devices":
                ShowDevices((IEnumerable)e.Value);
                break;
            case "code":
                var code = (Json)e.Value;
                var digits = (string)code["code"];
                deviceName = (string)code["name"];
                choosesPosition = (bool)code["choose_position"];
                codePicker.Device = deviceName;
                codePicker.Side = codePicker.Side;
                Text("CodeQuestion", T(deviceName + "에도 같은 번호가 보이나요?", "Does " + deviceName + " show the same number?"));
                Text("Code", digits.Substring(0, 3) + " " + digits.Substring(3));
                Text("CodeSide", T(deviceName + "의 위치", "Position of " + deviceName));
                Show("CodeSide", choosesPosition);
                Show("CodePicker", choosesPosition);
                ShowMessage(null);
                ShowPage("CodePage");
                window.Activate();
                break;
            case "paired":
                StopSearch();
                var peer = (Json)e.Value;
                var addresses = string.Join(",", ((IEnumerable)peer["addresses"]).Cast<string>());
                Install("-PeerAddress '" + addresses + "' -PeerFingerprint '" + peer["fingerprint"]
                    + "' -Position " + peer["position"] + " -PeerName $env:LAN_MOUSE_PEER"
                    + (listening ? " -Clipboard listen" : " -Clipboard connect")
                    // an installation keeps its setting
                    + (hasFakerInput && !IsInstalled ? " -FakerInput true" : ""),
                    new Json { { "LAN_MOUSE_PEER", peer["name"] } });
                break;
            case "failed":
                CancelPairing();
                ShowMessage(Describe((string)e.Value));
                break;
        }
    }

    string Describe(string failure)
    {
        switch (failure)
        {
            case "unreachable": return T(deviceName + "에서 응답이 없습니다.", deviceName + " does not answer.");
            case "rejected": return T("다른 컴퓨터에서 취소했습니다.", "Canceled on the other computer.");
            case "timeout": return T("확인 시간이 지났습니다.", "The confirmation timed out.");
            default: return T("연결이 끊어졌습니다. 다시 시도하세요.", "The connection was lost. Try again.");
        }
    }

    // --- installation and settings

    /// The arguments must not contain input of the user or of other devices.
    void Install(string arguments, Json variables)
    {
        if (installing) return;
        installing = true;
        ShowMessage(null);
        if (Find<UIElement>("SettingsPage").IsVisible || timer.IsEnabled)
        {
            Find<UIElement>("SettingsPage").IsEnabled = false;
            Text("Status", T("적용하는 중", "Applying"));
            timer.Stop();
        }
        else
        {
            ShowWait(T("설정하는 중", "Setting up"), false);
        }
        // Without arguments the script only updates the program, but it asks for the other device.
        if (arguments == "") arguments = "-KeepConfiguration";
        variables = new Json(variables) { { "LAN_MOUSE_SETUP_PATH", Assembly.GetExecutingAssembly().Location } };
        arguments += " -SetupPath $env:LAN_MOUSE_SETUP_PATH";
        var command = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"try { & '" + Files.Script + "' " + arguments
            + " } catch { [Console]::Error.WriteLine('ERROR: ' + $_); exit 1 }\"";
        string error = null;
        var codePage = Encoding.GetEncoding(CultureInfo.CurrentCulture.TextInfo.OEMCodePage);
        new Child("powershell.exe", command, codePage, variables,
            line => { if (line.StartsWith("ERROR: ")) error = line.Substring(7); },
            status =>
            {
                installing = false;
                Find<UIElement>("SettingsPage").IsEnabled = true;
                Start();
                if (status != 0)
                {
                    ShowMessage(error ?? T("설치하지 못했습니다.", "The installation failed."));
                }
            });
    }

    void Uninstall()
    {
        var answer = MessageBox.Show(window, T("연결 설정과 시작 메뉴의 Lan Mouse Setup은 남습니다.",
            "Your settings and Lan Mouse Setup in the Start menu will be kept."),
            T("Lan Mouse를 제거할까요?", "Remove Lan Mouse?"), MessageBoxButton.OKCancel, MessageBoxImage.None, MessageBoxResult.Cancel);
        if (answer == MessageBoxResult.OK) Install("-Uninstall", NoVariables);
    }

    void ShowSettings()
    {
        StopSearch();
        listening = false;
        saved = null;
        Show("Options", false);
        updateAvailable = !File.ReadAllBytes(Files.Program).SequenceEqual(File.ReadAllBytes(Files.Installed));
        RefreshApply();
        ShowPage("SettingsPage");
        ShowStatus();
        string output = null;
        new Child(Files.Program,
            "--config \"" + Path.Combine(Files.Data, "config.toml") + "\" --cert-path \"" + Files.Certificate + "\" configure",
            Encoding.UTF8, NoVariables,
            line => { if (line.StartsWith("{")) output = line; },
            status =>
            {
                if (output == null)
                {
                    ShowMessage(T("설정 파일을 읽을 수 없습니다.", "The configuration file cannot be read."));
                    return;
                }
                ShowOptions(new JavaScriptSerializer().Deserialize<Json>(output));
            });
    }

    void ShowOptions(Json settings)
    {
        var devices = ((IEnumerable)settings["devices"]).Cast<Json>().ToArray();
        var names = ((IEnumerable)settings["names"]).Cast<string>().ToArray();
        hasDevice = devices.Length > 0;
        // the configuration does not tell which name belongs to a device
        peerName = names.Length == 1 ? names[0]
            : devices.SelectMany(d => ((IEnumerable)d["addresses"]).Cast<string>()).FirstOrDefault()
            ?? T("다른 컴퓨터", "the other computer");
        saved = null;
        settingsPicker.Device = peerName;
        if (hasDevice) settingsPicker.Side = (string)devices[0]["position"];
        Find<CheckBox>("ReceiveOnly").IsChecked = (bool)settings["receive_only"];
        var role = (string)settings["clipboard_mode"];
        Find<ComboBox>("Clipboard").SelectedIndex = role == "listen" ? 2 : role == "connect" ? 1 : 0;
        Find<CheckBox>("FakerInput").IsChecked = (bool)settings["fakerinput"];
        saved = settings;
        RefreshApply();
        Text("SideHint", T("위치를 바꾸면 " + peerName + "에서도 반대쪽으로 바꾸세요.",
            "After a change, select the opposite side on " + peerName + "."));
        Show("SideOptions", devices.Length == 1);
        Show("FakerInput", hasFakerInput);
        Show("Options", hasDevice);
        UpdateStatus();
        ShowStatus();
    }

    string Changes()
    {
        if (saved == null || !hasDevice) return "";
        var arguments = new List<string>();
        var devices = ((IEnumerable)saved["devices"]).Cast<Json>().ToArray();
        if (devices.Length == 1 && (string)devices[0]["position"] != settingsPicker.Side)
            arguments.Add("-Position " + settingsPicker.Side);
        bool receiveOnly = Find<CheckBox>("ReceiveOnly").IsChecked == true;
        if (receiveOnly != (bool)saved["receive_only"]) arguments.Add("-ReceiveOnly " + (receiveOnly ? "true" : "false"));
        int index = Find<ComboBox>("Clipboard").SelectedIndex;
        string mode = index == 2 ? "listen" : index == 1 ? "connect" : null;
        if (mode != (string)saved["clipboard_mode"]) arguments.Add("-Clipboard " + (mode ?? "false"));
        bool faker = Find<CheckBox>("FakerInput").IsChecked == true;
        if (hasFakerInput && faker != (bool)saved["fakerinput"]) arguments.Add("-FakerInput " + (faker ? "true" : "false"));
        return string.Join(" ", arguments);
    }

    void RefreshApply()
    {
        var apply = Find<Button>("Apply");
        bool changed = Changes() != "";
        apply.IsEnabled = changed || updateAvailable;
        apply.Content = !updateAvailable ? T("적용", "Apply")
            : changed ? T("업데이트 및 적용", "Update and apply") : T("업데이트", "Update");
        Show("ConnectOther", !changed);
        Show("Discard", changed);
        int index = Find<ComboBox>("Clipboard").SelectedIndex;
        Text("ClipboardHint", index == 2
            ? T("다른 PC에서는 ‘다른 컴퓨터에 연결’을 선택하세요.", "On the other PC, select “Connect to other computer”.")
            : index == 1 ? T("Mac은 공유를 켜고, Windows는 ‘이 PC에서 연결 받기’를 선택하세요.",
                "Enable sharing on the Mac or select “Accept connections on this PC” on Windows.")
            : T("마우스와 키보드만 공유합니다.", "Only the mouse and keyboard are shared."));
    }

    /// The daemon logs when the other device appears and disappears.
    void UpdateStatus()
    {
        try
        {
            var path = Path.Combine(Files.Data, "daemon.log");
            using (var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
            {
                if (file.Length == logPosition) return;
                // a new file or the first call
                if (file.Length < logPosition) logPosition = 0;
                file.Position = logPosition;
                logPosition = file.Length;
                using (var reader = new StreamReader(file, Encoding.UTF8))
                {
                    for (var line = reader.ReadLine(); line != null; line = reader.ReadLine())
                    {
                        if (line.Contains("is reachable")) connection = "connected";
                        else if (line.Contains("is not reachable") || line.Contains("certificate fingerprint:")) connection = "";
                        if (line.Contains("dtls client connected,")) incomingConnected = true;
                        else if (line.Contains("dtls client disconnected") || line.Contains("not responding!")
                            || line.Contains("certificate fingerprint:")) incomingConnected = false;
                    }
                }
            }
        }
        catch (IOException)
        {
            connection = "";
            incomingConnected = false;
        }
        ShowStatus();
    }

    void ShowStatus()
    {
        bool connected = saved != null && (bool)saved["receive_only"] ? incomingConnected : connection == "connected";
        Text("Status", !hasDevice ? T("연결된 컴퓨터가 없습니다.", "No computer is connected.")
            : connected ? "✔ " + T(peerName + "에 연결됨", "Connected to " + peerName)
            : T(peerName + "에 연결되지 않음", "Not connected to " + peerName));
    }
}

static class Program
{
    [STAThread]
    static void Main()
    {
        bool isFirst;
        using (new Mutex(true, @"Global\LanMouseSetup", out isFirst))
        {
            if (!isFirst) return;
            try
            {
                Files.Extract();
                var setup = new SetupWindow();
                setup.Window.Loaded += delegate { setup.Start(); };
                new Application().Run(setup.Window);
            }
            catch (Exception e)
            {
                MessageBox.Show(e.Message, "Lan Mouse Setup", MessageBoxButton.OK, MessageBoxImage.Error);
            }
            finally
            {
                Files.Clean();
            }
        }
    }
}
