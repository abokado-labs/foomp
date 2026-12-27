# Foomp

Send files between nearby computers and phones, without a cloud, an account or
a cable. Foomp runs on Mac and Windows and works with every device that runs
[LocalSend](https://localsend.org), including Android and iPhone.

- Drag files onto a device. That is all.
- Send folders, texts and links, too.
- Right-click a file in Finder or File Explorer: **Send with Foomp**.
- A phone without an app? It scans a code and downloads in its browser.
- Files go straight from one device to the other, encrypted. Nobody else
  gets them. See [PRIVACY.md](PRIVACY.md).

## Get it

Downloads are at [abokadolabs.com/foomp](https://abokadolabs.com/foomp/).

**Mac** (macOS 12 or later, Apple and Intel): open the `.zip` and drag Foomp to
Applications. macOS asks once whether Foomp may find devices on the local
network. Say yes; it cannot work without.

**Windows** (10 or 11, 64-bit): run the installer. It is not signed, because a
certificate costs more than this free app can carry, so Windows warns about an
unknown publisher. Choose **More info**, then **Run anyway**. Each release
lists the installer's SHA-256 checksum, so you can check that you have the
original:

    Get-FileHash Foomp_x64-setup.exe

At the end the installer asks for administrator rights. That is for one thing:
letting other computers on your network in through Windows Firewall.

From then on, Foomp says when there is a newer version, on both systems. You can
turn that off in Settings.

## When a device does not show up

- Open Foomp or LocalSend there, too, and keep its screen on.
- Both have to be on the same network. Guest, hotel and office networks often
  keep devices apart, and so does a VPN.
- Still nothing? **Add device** takes the other device's address, which it shows
  in the same place.

## Build it yourself

- `core/` finds devices, sends and receives. It has no interface.
- `src-tauri/` is the app around it: windows, menu-bar icon, commands.
- `ui/` is the interface, in plain HTML, CSS and JavaScript.
- `menu/` and `store/` are for the Microsoft Store package.
- `vendor/localsend/` is LocalSend's engine, unmodified.

**Mac** (needs [Rust](https://rustup.rs) and Xcode's command line tools):

    cargo install tauri-cli --version 2.13.1 --locked
    cargo tauri build --bundles app

The app is in `target/release/bundle/macos/`.

**Windows** (Intel or AMD). Install these two once, in PowerShell:

    winget install --id Rustlang.Rustup
    winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"

Then double-click `build-windows.cmd`. It puts the installer next to itself.
From a terminal, `.\build-windows.cmd -Test` runs the tests first.

See [CONTRIBUTING.md](CONTRIBUTING.md) before you send a change.

## Licence

[Apache 2.0](LICENSE). Foomp is built on LocalSend's engine, but is not made or
endorsed by LocalSend.
