# Installs both Windows versions on a throwaway computer, such as GitHub's, and
# checks what they set up. It changes the firewall and the registry: do not run
# it on a computer you use.
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
$failed = 0
function Check($what, $ok) {
  if ($ok) { "ok      $what" } else { "FAILED  $what"; $script:failed++ }
}
# Foomp only answers devices that show a certificate, so this looks at the port
# instead: it opens after the settings, keys and network have been set up.
function Listens {
  foreach ($try in 1..30) {
    Start-Sleep 1
    $owner = Get-NetTCPConnection -LocalPort 53317 -State Listen -ErrorAction Ignore | Select-Object -First 1 -ExpandProperty OwningProcess
    if ($owner -and (Get-Process -Id $owner -ErrorAction Ignore).ProcessName -eq "foomp") {
      Start-Sleep 5
      return $null -ne (Get-Process -Id $owner -ErrorAction Ignore)
    }
  }
  $false
}
function Rules($program) {
  Get-NetFirewallApplicationFilter -Program $program -ErrorAction Ignore | Get-NetFirewallRule
}
function Stop-Foomp { Get-Process foomp -ErrorAction Ignore | Stop-Process -Force; Start-Sleep 2 }

"== The installer"
$setup = Get-Item "$root/target/release/bundle/nsis/*-setup.exe"
Start-Process $setup.FullName "/S" -Wait
$app = "$env:LOCALAPPDATA\Foomp\foomp.exe"
$classes = "Registry::HKEY_CURRENT_USER\Software\Classes"
Check "installed" (Test-Path $app)
foreach ($kind in "*", "Directory") {
  $command = (Get-Item -LiteralPath "$classes\$kind\shell\Foomp\command" -ErrorAction Ignore).GetValue("")
  Check "right-click entry for ${kind}: $command" ($command -eq "`"$app`" `"%1`"")
}
$link = "$([Environment]::GetFolderPath('SendTo'))\Foomp.lnk"
Check "Send to entry" (Test-Path $link)
# What Windows leaves behind when its own question is dismissed.
New-NetFirewallRule -DisplayName "foomp.exe" -Direction Inbound -Program $app -Action Block | Out-Null
$code = (Start-Process $app "--allow-firewall" -Wait -PassThru).ExitCode
$rules = @(Rules $app)
Check "firewall changed (exit code $code)" ($code -eq 0)
Check "one rule, which allows" ($rules.Count -eq 1 -and $rules[0].Action -eq "Allow" -and $rules[0].Enabled -eq "True")
$rules | Get-NetFirewallAddressFilter | ForEach-Object { "        from: $($_.RemoteAddress -join ', ')" }
Start-Process $app
Check "the app runs and listens" (Listens)
Stop-Foomp
Start-Process $app "--forget-firewall" -Wait
Check "firewall rule removed again" (@(Rules $app).Count -eq 0)
Start-Process "$env:LOCALAPPDATA\Foomp\uninstall.exe" "/S" -Wait
Start-Sleep 8
Check "right-click entries gone" (-not (Test-Path -LiteralPath "$classes\*\shell\Foomp") -and -not (Test-Path "$classes\Directory\shell\Foomp"))
Check "Send to entry gone" (-not (Test-Path $link))

"== The Store package"
New-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" AllowDevelopmentWithoutDevLicense -Value 1 -PropertyType DWord -Force | Out-Null
Add-AppxPackage -Register "$root/target/store/package/AppxManifest.xml"
$package = Get-AppxPackage Foomp.Test
Check "registered: $($package.PackageFullName)" ($null -ne $package)
Start-Process "shell:AppsFolder\$($package.PackageFamilyName)!Foomp"
Check "the app runs and listens" (Listens)
$running = Get-Process foomp -ErrorAction Ignore | Select-Object -First 1
Check "it runs from the package: $($running.Path)" ($running.Path -like "*target\store\package*")
Stop-Foomp
$manifest = [xml](Get-Content "$root/store/AppxManifest.xml" -Raw)
$class = $manifest.GetElementsByTagName("com:Class")[0].Id
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
[ComImport, Guid("a08ce4d0-fa25-44ab-b57c-c7b1c323e0b9"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IExplorerCommand {
  void GetTitle([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.LPWStr)] out string title);
  void GetIcon([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.LPWStr)] out string icon);
  void GetToolTip([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.LPWStr)] out string tip);
  void GetCanonicalName(out Guid name);
  void GetState([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.Bool)] bool slow, out uint state);
  void Invoke([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.IUnknown)] object context);
}
public static class Menu {
  [DllImport("shell32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
  static extern void SHCreateItemFromParsingName(string path, IntPtr context, ref Guid id, [MarshalAs(UnmanagedType.IUnknown)] out object item);
  [DllImport("shell32.dll", PreserveSig = false)]
  static extern void SHCreateShellItemArrayFromShellItem([MarshalAs(UnmanagedType.IUnknown)] object item, ref Guid id, [MarshalAs(UnmanagedType.IUnknown)] out object items);
  public static string Use(string guid, string path) {
    var command = (IExplorerCommand)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid(guid)));
    var item = new Guid("43826d1e-e718-42ee-bc55-a1e261c37bfe");
    var array = new Guid("b63ea76d-1f85-456f-a19c-48159efa858b");
    object one, items; string title;
    SHCreateItemFromParsingName(path, IntPtr.Zero, ref item, out one);
    SHCreateShellItemArrayFromShellItem(one, ref array, out items);
    command.GetTitle(items, out title);
    command.Invoke(items, null);
    return title;
  }
}
"@
try {
  $title = [Menu]::Use($class, "$root\LICENSES.txt")
  Check "right-click entry: $title" ($title -eq "Send with Foomp")
  Check "it starts the app" (Listens)
  $line = (Get-CimInstance Win32_Process -Filter "Name='foomp.exe'" | Select-Object -First 1).CommandLine
  Check "with the file: $line" ($line -like "*LICENSES.txt*")
} catch { Check "right-click entry: $_" $false }
Stop-Foomp
Remove-AppxPackage $package.PackageFullName

if ($failed) { throw "$failed checks failed" }
"All good."
