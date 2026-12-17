# Builds "Lan Mouse Setup.exe" with the given lan-mouse binary. Needs only the
# compiler that is part of Windows.
param(
    [Parameter(Mandatory)][string]$LanMouse,
    [Parameter(Mandatory)][string]$Output
)
$ErrorActionPreference = 'Stop'

$framework = Join-Path $env:windir 'Microsoft.NET\Framework64\v4.0.30319'
$script = Join-Path $PSScriptRoot '..\..\install\install-windows.ps1'
$arguments = @(
    '/nologo', '/target:winexe', '/optimize', '/warnaserror', '/codepage:65001', '/platform:x64'
    "/lib:$framework\WPF"
    '/reference:PresentationFramework.dll,PresentationCore.dll,WindowsBase.dll,System.Xaml.dll'
    '/reference:System.Web.Extensions.dll,System.Management.dll'
    "/win32manifest:$PSScriptRoot\Setup.manifest"
    "/resource:$PSScriptRoot\Setup.xaml,Setup.xaml"
    "/resource:$LanMouse,lan-mouse.exe"
    "/resource:$script,install-windows.ps1"
    "/out:$Output"
    "$PSScriptRoot\Setup.cs"
)
& "$framework\csc.exe" $arguments
if ($LASTEXITCODE) { throw 'The compiler failed.' }
