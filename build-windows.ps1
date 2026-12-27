# Builds the Windows installer and puts it next to this file.
#   build-windows.cmd         build the installer
#   build-windows.cmd -Test   also run the automated tests first
# It installs nothing system-wide except Tauri's build tool, in your user folder.
param([switch]$Test)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot

function Stop-With([string]$Message) {
    Write-Host ''
    Write-Host $Message -ForegroundColor Yellow
    exit 1
}
function Invoke-Cargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) { Stop-With "This step failed: cargo $args" }
}

if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') {
    Stop-With 'This PC has an ARM processor. This script is only set up for Intel and AMD PCs.'
}

# A terminal that was open while Rust was installed does not know about it yet.
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if (Test-Path -LiteralPath $cargoBin) { $env:PATH = "$cargoBin;$env:PATH" }
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Stop-With 'Rust is missing. Install it (see README.md), then run this again.'
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$tools = $null
if (Test-Path -LiteralPath $vswhere) {
    $tools = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (-not $tools) {
    Stop-With 'The Microsoft C++ build tools are missing. Install them (see README.md), then run this again.'
}

# Short, and outside folders that OneDrive syncs.
$env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'FoompBuild'

if ($Test) {
    Write-Host 'Running the tests. If Windows asks about network access, allow it.'
    Invoke-Cargo test -p foomp-core --locked
}

Write-Host "Getting Tauri's build tool (slow the first time)"
Invoke-Cargo install tauri-cli --version 2.13.1 --locked

Write-Host 'Building Foomp'
$output = Join-Path $env:CARGO_TARGET_DIR 'release\bundle\nsis'
if (Test-Path -LiteralPath $output) { Remove-Item -Path (Join-Path $output '*.exe') }
Invoke-Cargo tauri build --bundles nsis

$installer = Get-ChildItem -Path (Join-Path $output '*.exe') | Select-Object -First 1
if (-not $installer) { Stop-With "The build finished, but there is no installer in $output" }
Copy-Item -LiteralPath $installer.FullName -Destination $PSScriptRoot -Force
Write-Host ''
Write-Host "Done: $(Join-Path $PSScriptRoot $installer.Name)" -ForegroundColor Green
