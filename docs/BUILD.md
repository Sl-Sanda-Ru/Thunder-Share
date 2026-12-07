# Building thunder-share

## Requirements

- Rust 1.85 or newer (developed with 1.93.1 and cross-checked with 1.100.1).
- A C compiler for the `ring` and `blake3` build scripts: gcc or clang on Linux, MSVC Build Tools on Windows.
- No system libraries are needed at build time. At runtime the GUI loads OpenGL/EGL and X11/Wayland libraries with `dlopen`.

## Linux

```sh
cargo build --release                 # target/release/tshare-gui
cargo test --workspace                # unit + loopback integration tests
scripts/package-linux.sh              # dist/: tar.gz, .deb, AppImage (+ .rpm if rpmbuild exists)
```

Runtime packages for the GUI:

- Debian/Ubuntu: `libgl1 libegl1 libxkbcommon0` plus `libwayland-client0` or `libx11-6 libxcursor1 libxrandr2 libxi6`.
- Fedora: `mesa-libGL mesa-libEGL libxkbcommon`.
- File dialogs use the XDG desktop portal (`xdg-desktop-portal` plus a backend such as `-gtk`, `-kde` or `-gnome`).
- Notifications use D-Bus `org.freedesktop.Notifications` through pure-Rust `zbus`, so libdbus is not needed.
- If no file chooser can open (no portal and no `zenity`), the app says so; dragging files onto the window still works.

### Wayland and drag-and-drop

winit 0.30, which the GUI uses, supports dropping files onto a window only on X11. On a Wayland session the app therefore runs through XWayland by default whenever `DISPLAY` is set, so drag-and-drop works. To use native Wayland instead (no drag-and-drop; the Choose files / Choose folder buttons still work), start it with:

```sh
TSHARE_WAYLAND=1 tshare-gui
```

Without XWayland (`DISPLAY` unset) the app uses Wayland automatically.

### Thunderbolt networking on Linux

```sh
sudo modprobe thunderbolt-net          # usually automatic when the peer is Windows/macOS
ip link show thunderbolt0              # interface appears when a host-to-host cable is connected
sudo ip link set thunderbolt0 up       # only if no network manager brings it up
```

With the interface up, IPv6 link-local works without further setup. No `boltctl` authorisation is needed for host-to-host links. Optional: enable an IPv4 link-local address in NetworkManager with `nmcli con mod <conn> ipv4.method link-local`.

## Windows

With MSVC (on Windows):

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --release -p tshare-gui
.\packaging\windows\package-portable.ps1 -BinDir target\release -Arch x64     # portable ZIP
iscc /DVersion=0.1.0 /DBinDir=..\..\target\release packaging\windows\thunder-share.iss   # installer EXE (Inno Setup 6)
```

Cross-compiling from Linux (no MSVC) with [llvm-mingw](https://github.com/mstorsjo/llvm-mingw):

```sh
rustup target add x86_64-pc-windows-gnullvm
export PATH=/path/to/llvm-mingw/bin:$PATH
scripts/cross-windows.sh
```

This route produced the x86-64 `.exe` files in this environment (`x86_64-pc-windows-gnullvm`). The `-gnu` target fails to link against llvm-mingw because it expects libgcc, so use `-gnullvm`.

Windows runtime requirements:

- Windows 11 with the inbox USB4 connection manager, which provides the "USB4(TM) P2P Network Adapter". On Windows 10, only the legacy Intel "Thunderbolt(TM) Networking" driver or the Ethernet fallback can be used.
- OpenGL 2.0+ drivers for the GUI.
- No VC++ redistributable is needed: `.cargo/config.toml` links the MSVC C runtime statically (`+crt-static`). The `-gnullvm` cross build links the UCRT, which ships with Windows 10/11.
- Firewall: the installer adds inbound rules for TCP 47100 and UDP 47101, scoped to the desktop executable (reinstalling or upgrading replaces them instead of adding duplicates; uninstalling removes them). The portable ZIP includes `firewall.cmd`; right-click it and choose **Run as administrator**. The app itself never asks for administrator rights at startup.
- Firewall card (Windows only): the Connect page and Settings show a Windows Firewall card **only when** this app's inbound rules are missing or a rule or policy blocks them. When the rules are fine, or on Linux, no card is shown. Click **Allow through firewall** and accept the Windows administrator prompt to repair permissions, including after declining the original Windows firewall prompt. The app checks the rules again afterward.

### Troubleshooting pairing

The app tries the peer’s other discovered addresses when its preferred IPv6 address fails. IPv6 link-local scopes use the IPv6 interface index on Windows. Pairing errors remain visible on the Connect page so you can inspect them and retry.

On Windows the firewall check needs no administrator rights. It runs at startup, when the window regains focus (at most once a minute), after a pairing or connection failure, when you click **Check again**, and every 5 minutes otherwise; never while the window is minimised. Only the firewall profiles of the networks currently connected (Domain, Private or Public, from `Get-NetConnectionProfile`) are evaluated; if Windows cannot list them, every enabled profile is checked. Both rules for this executable and port-scoped rules for any program that cover the app's ports count. The check reads PowerShell objects as JSON, so the Windows display language does not matter.

**Allow through firewall** starts a hidden elevated helper (one UAC prompt). It disables local inbound block rules for the current executable and adds TCP/UDP allow rules for the running app’s ports on all profiles, covering IPv4 and IPv6. If it fails, the helper's error text is shown on the card. It does not disable the firewall or modify other applications’ rules. Managed policies can still prevent access.

The status describes this computer’s app rules, not an end-to-end connectivity test. Check the other computer and third-party security software if connecting still fails. Linux firewall inspection and automatic repair are not implemented, so no firewall card is shown on Linux.

## Screenshot hook (developers)

The GUI has a screenshot hook for visual checks, compiled only with the `screenshot` cargo feature (off by default, never in release packages, because one step really sends files):

```sh
TSHARE_HOME=/tmp/ts-a TSHARE_SCREENSHOT=/tmp/shot.rgba TSHARE_SCREENSHOT_STEP=review \
TSHARE_SCREENSHOT_FILES=README.md cargo run -p tshare-gui --features screenshot
```

It writes the window as raw RGBA (u32 LE width, u32 LE height, pixels) after `TSHARE_SCREENSHOT_DELAY_MS` (default 3500) and exits. Steps: `connect`, `select`, `review`, `send`, `speed`, `settings`, `settings-dirty`, `history`, `activity`, `confirm`, each optionally with `-light`. See `crates/tshare-gui/src/debug.rs`.

## CI

`.github/workflows/ci.yml` runs, on every push and PR:

- `fmt`, `clippy -D warnings` and tests on Linux x64 and Windows x64.
- A 100 MiB loopback benchmark smoke test.
- cargo-fuzz smoke runs (60 s per target).

`.github/workflows/release.yml` (version tags and manual runs) builds the packages: Linux tar.gz, .deb (dependencies computed from the binary with `dpkg-shlibdeps`), .rpm and AppImage, and the Windows Inno Setup installer and portable ZIP, x64 only. On tags `v*` it creates a draft GitHub release with every artifact and SHA256SUMS.

## Fuzzing

```sh
cargo install cargo-fuzz
cd fuzz && cargo +nightly fuzz run decode_msg     # also: read_frame, manifest
```
