#Requires -RunAsAdministrator
# Installs the lan-mouse.exe next to this script as a Windows service, connects
# it to one other device and starts it with Windows. Without parameters the script asks
# for the other device.
param(
    # connect to this device instead of the current one, several addresses are separated by commas
    [string]$PeerAddress,
    [string]$PeerFingerprint,
    [string]$PeerName,
    # position of the other device: left, right, top or bottom
    [string]$Position,
    # On two Windows PCs use listen on one and connect on the other.
    [ValidateSet('true', 'false', 'listen', 'connect')][string]$Clipboard,
    # keep local mouse and keyboard input on this PC
    [ValidateSet('true', 'false')][string]$ReceiveOnly,
    # send input through the FakerInput driver
    [ValidateSet('true', 'false')][string]$FakerInput,
    # do not ask for the other device
    [switch]$KeepConfiguration,
    # keep the standalone settings window available from Start
    [string]$SetupPath,
    # allow local pairing while the setup window holds stdin open
    [switch]$PairingWindow,
    [switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$serviceName = 'lan-mouse'
$port = 4242
$source = Join-Path $PSScriptRoot 'lan-mouse.exe'
$installDir = Join-Path $env:ProgramFiles 'Lan Mouse UAC'
$binary = Join-Path $installDir 'lan-mouse.exe'
$command = '"' + $binary + '" win-svc'
$ruleName = 'LanMouse-UAC-Mac-UDP4242'
$clipboardRule = 'LanMouse-Clipboard-TCP'
# the service reads its configuration and certificate from this directory
$dataDir = 'C:\ProgramData\lan-mouse'
$config = Join-Path $dataDir 'config.toml'
$cert = Join-Path $dataDir 'lan-mouse.pem'
# the clipboard process of the logged-in user reads the same certificate here
$userDir = Join-Path $env:LOCALAPPDATA 'lan-mouse'
$userCert = Join-Path $userDir 'lan-mouse.pem'

if ($PairingWindow) {
    $rules = @()
    try {
        foreach ($protocol in 'UDP', 'TCP') {
            $rules += New-NetFirewallRule -DisplayName "Lan Mouse Setup ($protocol)" -Direction Inbound -Action Allow `
                -Program $source -Protocol $protocol -LocalPort 4243 -RemoteAddress LocalSubnet
        }
        Write-Output 'READY'
        [void][Console]::ReadLine()
    } finally {
        foreach ($rule in $rules) { Remove-NetFirewallRule -InputObject $rule }
    }
    return
}

function Install-SetupWindow {
    $setup = Join-Path $installDir 'Lan Mouse Setup.exe'
    if ($SetupPath -ne $setup) {
        Copy-Item -LiteralPath $SetupPath -Destination $setup -Force
    }
    $programs = [Environment]::GetFolderPath('CommonPrograms')
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $programs 'Lan Mouse Setup.lnk'))
    $shortcut.TargetPath = $setup
    $shortcut.WorkingDirectory = $installDir
    $shortcut.Save()
}

function Get-InputPortOwner {
    Get-NetUDPEndpoint -LocalPort $port -ErrorAction SilentlyContinue | ForEach-Object { Get-Process -Id $_.OwningProcess }
}

function Start-LanMouse {
    Start-Service $serviceName
    for ($i = 0; $i -lt 40; $i++) {
        if (Get-InputPortOwner | Where-Object Path -eq $binary) { return }
        Start-Sleep -Milliseconds 500
    }
    throw "Lan Mouse did not start, see winsvc.log and daemon.log in $dataDir"
}

function Stop-LanMouse {
    Stop-Service $serviceName
    Get-Process lan-mouse -ErrorAction SilentlyContinue | Where-Object Path -eq $binary | Wait-Process -Timeout 20
}

function Remove-LanMouse {
    Stop-LanMouse
    & sc.exe delete $serviceName | Out-Null
    if ($LASTEXITCODE) { throw "Cannot delete the service $serviceName" }
    Remove-NetFirewallRule -Name $ruleName -ErrorAction SilentlyContinue
    Remove-NetFirewallRule -Name $clipboardRule -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $binary
    if (-not (Get-ChildItem -LiteralPath $installDir)) { Remove-Item -LiteralPath $installDir }
}

# change the configuration with the given options and return it
function Invoke-Configure([string[]]$Options) {
    $json = & $source --config $config --cert-path $userCert configure @Options
    if ($LASTEXITCODE) { throw 'The configuration was not changed.' }
    $json | ConvertFrom-Json
}

$service = Get-CimInstance Win32_Service -Filter "Name='$serviceName'"
if ($service -and $service.PathName -ne $command) {
    throw "The service $serviceName belongs to another installation: $($service.PathName)"
}
if ($Uninstall) {
    if (-not $service) { throw 'Lan Mouse is not installed.' }
    Remove-LanMouse
    Write-Host "Lan Mouse is removed. Configuration and certificate are still in $dataDir and $userDir."
    return
}

if (-not (Test-Path -LiteralPath $source)) { throw "$source not found, extract the release archive next to this script." }
$consoleUser = (Get-CimInstance Win32_ComputerSystem).UserName
if ($consoleUser -and $consoleUser -ne [Security.Principal.WindowsIdentity]::GetCurrent().Name) {
    throw "Run this script as $consoleUser, the clipboard is shared for the logged-in user."
}
$other = Get-InputPortOwner | Where-Object Path -ne $binary | Select-Object -First 1
if ($other) { throw "UDP port $port is in use by $($other.ProcessName) ($($other.Path)), stop it first." }

# the service runs as SYSTEM, so other users must not be able to change its configuration
if (Test-Path -LiteralPath $dataDir) {
    $owner = (Get-Acl -LiteralPath $dataDir).GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($owner -notin 'S-1-5-18', 'S-1-5-32-544') { throw "$dataDir was not created by an administrator, remove it first." }
} else {
    New-Item -ItemType Directory -Path $dataDir | Out-Null
    & icacls.exe $dataDir /setowner '*S-1-5-32-544' | Out-Null
}
& icacls.exe $dataDir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE) { throw "Cannot protect $dataDir" }
New-Item -ItemType Directory -Path $installDir, $userDir -Force | Out-Null
if (-not (Test-Path -LiteralPath $userCert) -and (Test-Path -LiteralPath $cert)) {
    Copy-Item -LiteralPath $cert -Destination $userCert
}

if (-not $PSBoundParameters.Count) {
    $address = (Get-NetIPConfiguration | Where-Object IPv4DefaultGateway).IPv4Address.IPAddress -join ', '
    Write-Host "`nEnter these values on the other device:"
    Write-Host "  address:     $address"
    Write-Host "  fingerprint: $((Invoke-Configure).fingerprint)`n"
    $PeerAddress = Read-Host 'Address of the other device (empty to keep the current configuration)'
    if ($PeerAddress) {
        $PeerFingerprint = Read-Host 'Fingerprint of the other device'
        $Position = Read-Host 'Position of the other device (left, right, top, bottom)'
        $role = Read-Host 'Clipboard (Enter to connect, type listen on one PC for Windows to Windows, or false to disable)'
        if ($role) { $Clipboard = $role }
    }
}
$options = @()
if ($PeerAddress) { $options += '--peer', $PeerAddress }
if ($PeerFingerprint) { $options += '--fingerprint', $PeerFingerprint }
if ($PeerName) { $options += '--name', $PeerName }
if ($Position) { $options += '--position', $Position.ToLower() }
if ($Clipboard -in 'listen', 'connect') {
    $options += '--clipboard-mode', $Clipboard.ToLower()
} elseif ($Clipboard) {
    $options += '--clipboard', $Clipboard.ToLower()
}
if ($ReceiveOnly) { $options += '--receive-only', $ReceiveOnly.ToLower() }
if ($FakerInput) { $options += '--fakerinput', $FakerInput.ToLower() }
$backup = $null
if ($options -and (Test-Path -LiteralPath $config)) {
    $backup = "$config." + (Get-Date -Format yyyyMMddHHmmss)
    Copy-Item -LiteralPath $config -Destination $backup
}
try {
    $configured = Invoke-Configure $options
} catch {
    if ($backup) { Remove-Item -LiteralPath $backup }
    throw
}
if ($backup) { Write-Host "Previous configuration: $backup" }
Copy-Item -LiteralPath $userCert -Destination $cert

$addresses = @($configured.devices | ForEach-Object { $_.addresses } | Where-Object { $_ })
# Only the listener needs inbound TCP. Limit it to the configured peer IPs.
if (Get-NetFirewallRule -Name $clipboardRule -ErrorAction SilentlyContinue) {
    Remove-NetFirewallRule -Name $clipboardRule
}
if ($configured.clipboard_mode -eq 'listen' -and $addresses.Count) {
    New-NetFirewallRule -Name $clipboardRule -DisplayName $clipboardRule -Direction Inbound -Action Allow -Protocol TCP -LocalPort $configured.port -RemoteAddress $addresses -Program $binary -Profile Any | Out-Null
}

if ($service) { Stop-LanMouse }
Copy-Item -LiteralPath $source -Destination $binary

# an existing rule may contain more addresses, so only a new device replaces it
$rule = Get-NetFirewallRule -Name $ruleName -ErrorAction SilentlyContinue
if ($addresses -and ($PeerAddress -or -not $rule)) {
    if ($rule) { Remove-NetFirewallRule -Name $ruleName }
    New-NetFirewallRule -Name $ruleName -DisplayName $ruleName -Direction Inbound -Action Allow -Protocol UDP -LocalPort $port -RemoteAddress $addresses -Program $binary -Profile Any | Out-Null
}
if ($service) {
    Start-LanMouse
} else {
    New-Service -Name $serviceName -DisplayName 'Lan Mouse UAC' -BinaryPathName $command -StartupType Automatic | Out-Null
    try {
        Start-LanMouse
    } catch {
        Remove-LanMouse
        throw
    }
}
if ($SetupPath) { Install-SetupWindow }
Write-Host "Lan Mouse is running and starts with Windows. Logs: $dataDir"
