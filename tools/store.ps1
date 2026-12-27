# Puts together the Microsoft Store package from a finished Windows build.
# The Store signs it, so it is not signed here. Name, publisher and display
# name come from the app's page in Partner Center, "Product identity".
param(
  [string]$Name = "Foomp.Test",
  [string]$Publisher = "CN=Foomp Test",
  [string]$PublisherDisplayName = "Foomp Test"
)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
$out = "$root/target/store"
$version = (Get-Content "$root/src-tauri/tauri.conf.json" -Raw | ConvertFrom-Json).version
Remove-Item $out -Recurse -Force -ErrorAction Ignore
New-Item "$out/package/Assets" -ItemType Directory | Out-Null

$manifest = Get-Content "$root/store/AppxManifest.xml" -Raw
$values = @{ Name = $Name; Publisher = $Publisher; Version = "$version.0"; PublisherDisplayName = $PublisherDisplayName }
foreach ($key in $values.Keys) {
  $manifest = $manifest.Replace("{$key}", [Security.SecurityElement]::Escape($values[$key]))
}
Set-Content "$out/package/AppxManifest.xml" $manifest -Encoding utf8
Copy-Item "$root/target/release/foomp.exe", "$root/target/release/foomp_menu.dll", "$root/LICENSES.txt" "$out/package"
Copy-Item "$root/store/Assets/*" "$out/package/Assets"

$sdk = Get-ChildItem "${env:ProgramFiles(x86)}/Windows Kits/10/bin/10.*/x64/makeappx.exe" | Sort-Object FullName | Select-Object -Last 1
$pri = Join-Path $sdk.DirectoryName "makepri.exe"
Push-Location "$out/package"
# Lets Windows find the icons in their different sizes.
& $pri createconfig /cf "$out/priconfig.xml" /dq en-us /o | Out-Null
& $pri new /pr . /cf "$out/priconfig.xml" /of resources.pri /o | Out-Null
Pop-Location
if ($LASTEXITCODE) { throw "makepri failed" }
& $sdk.FullName pack /d "$out/package" /p "$out/Foomp_${version}_x64.msix" /o
if ($LASTEXITCODE) { throw "makeappx failed" }
