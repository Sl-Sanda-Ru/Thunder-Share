# Thunder Share

**Fast, private file sharing between two computers over a Thunderbolt or USB4 cable, on Windows and Linux.**

Plug a Thunderbolt 4/5 or USB4 cable between two PCs, open Thunder Share on both, and send files and folders straight across the cable. There is no cloud, no account and no network setup. Transfers are encrypted end to end and checked block by block. If the cable is pulled or an app restarts, they resume on their own.

Thunder Share is a native Rust application with no web runtime. It uses the host-to-host network adapter that Windows and Linux already create for Thunderbolt and USB4 connections, so no driver is needed, and a Windows PC can send to a Linux PC and back.

## Contents

- [Features](#features)
- [Requirements](#requirements)
- [Install](#install)
- [Using Thunder Share](#using-thunder-share)
- [Performance](#performance)
- [Security](#security)
- [Troubleshooting](#troubleshooting)
- [Building from source](#building-from-source)
- [Project layout](#project-layout)
- [Documentation](#documentation)
- [License](#license)

## Features

**Connect**
- Detects the Thunderbolt/USB4 link automatically and shows its lanes and speed where the OS reports them.
- Finds the other computer by itself over IPv6 link-local multicast and IPv4 broadcast, so there are no IP addresses to type.
- Pairs automatically when the computers are connected by cable. Otherwise both screens show the same 6-digit code to compare. Paired computers are remembered.

**Transfer**
- Files and whole folders, including empty folders and empty files, in both directions at the same time.
- Any file size, with memory use that doesn't grow with the file.
- Several encrypted streams in parallel (4 by default) to fill fast links.
- Every 4 MiB block is checked with BLAKE3, with optional re-read verification after writing.
- Pause, resume and cancel. Interrupted transfers continue by themselves after a cable pull, a link reset, or a restart of either app.
- Name conflicts: keep both (`name (1).ext`), replace, or skip.
- Every incoming transfer asks for approval first. You choose where to save it, or turn on auto-accept for paired computers.

**App**
- Step-by-step wizard: Connect, Choose, Review, Transfer, Done.
- Drag and drop files or use the file pickers.
- Progress ring, live speed graph, time remaining, time taken and average speed.
- Activity view for all transfers, transfer history, light and dark themes, desktop notifications.
- Built-in link speed test (upload, download, latency) that doesn't touch the disk.
- Runs as a normal user, and never asks for administrator or root rights when it starts.

## Requirements

| | Windows | Linux |
|---|---|---|
| OS | Windows 11, which provides the USB4 connection manager | A recent distribution with the `thunderbolt-net` driver (kernel 4.15 or newer; most distributions load it automatically) |
| Network adapter | "USB4(TM) P2P Network Adapter", created when the cable is connected | `thunderbolt0` interface |
| Graphics | OpenGL 2.0 | OpenGL 2.0 / EGL, X11 or Wayland |
| CPU | x86-64 | x86-64 |

You need a Thunderbolt 3/4/5 or USB4 cable between Thunderbolt or USB4 ports on both computers. Charging-only and USB 3 cables don't work.

On Windows 10, only Intel's older "Thunderbolt(TM) Networking" driver can be used.

## Install

Download the latest build from the [Releases](https://github.com/Sl-Sanda-Ru/Thunder-Share/releases) page.

### Windows

- **Installer** (`ThunderShare-<version>-setup.exe`) installs the app, a Start menu entry and the Windows Firewall rules it needs.
- **Portable ZIP** (`thunder-share-<version>-windows-x64.zip`): unzip anywhere and run `tshare-gui.exe`. Allow the app when Windows Firewall asks the first time, or right-click `firewall.cmd` and choose **Run as administrator**.

### Linux

| Package | Install |
|---|---|
| Debian, Ubuntu | `sudo apt install ./thunder-share_<version>_amd64.deb` |
| Fedora, openSUSE | `sudo dnf install ./thunder-share-<version>-1.x86_64.rpm` |
| Any distribution | AppImage: `chmod +x Thunder_Share-<version>-x86_64.AppImage`, then run it |
| Any distribution | Tarball: extract it and run `tshare-gui` |

The `.deb` and `.rpm` packages also set up the Thunderbolt link. See [Linux link setup](#linux-link-setup).

## Using Thunder Share

1. Connect the two computers with a Thunderbolt or USB4 cable.
2. Open Thunder Share on **both** computers. The other computer appears under **Connected computers** within a few seconds.
3. Select it. Over a cable the computers pair automatically. Otherwise, check that both screens show the same 6-digit code and confirm.
4. Drop files or folders onto the window, or choose them. Review the list and press **Send**.
5. Accept the transfer on the other computer. Both sides show progress, speed and time remaining.

You can leave a transfer running in the background and start another, and follow everything in **Activity**. Finished transfers are kept in **History**.

**Settings** cover the download folder, name conflicts, auto-accept, automatic pairing, the number of parallel streams, verification, notifications and the theme. To try the app without Thunderbolt hardware, turn on **Use Ethernet / Wi-Fi as fallback**.

### Windows Firewall

The first time the app runs, Windows asks whether to allow it. Allow it. If the rules go missing or something blocks them later, a card appears on the Connect page, and **Allow through firewall** fixes them with one administrator prompt. The card only appears when there is a problem.

The app uses TCP port **47100** for transfers and UDP port **47101** for discovery.

### Linux link setup

The `.deb` and `.rpm` packages install a few small system files. They apply only to `thunderbolt*` interfaces.

- **Link-local address** (`/usr/lib/NetworkManager/system-connections/thunder-share-thunderbolt.nmconnection`). Without it, NetworkManager can leave the link up with no IP address after the cable is replugged, and then no computer is found.
- **Receive tuning** (`/usr/lib/udev/rules.d/60-thunder-share.rules`, which runs `/usr/lib/thunder-share/tune-thunderbolt-net`). `thunderbolt-net` handles all incoming traffic on one CPU core, and on hybrid Intel CPUs that is often a slower efficiency core. The script moves this work to a performance core and spreads it across cores, which makes Windows → Linux transfers faster and steadier.
- **Larger network backlog** (`/usr/lib/sysctl.d/60-thunder-share.conf`).

The AppImage and tarball can't install system files. If you use them, copy the files from [`packaging/linux/system/`](packaging/linux/system).

On Wayland desktops the app runs through XWayland so that drag and drop works. Set `TSHARE_WAYLAND=1` to run natively on Wayland; drag and drop is then unavailable, but the file pickers still work.

## Performance

Measured on a real cable between a Linux laptop and a Windows 11 PC. The link negotiated one lane at 20 Gb/s.

| Direction | Throughput |
|---|---|
| Linux → Windows, 8 GiB file | **898 MiB/s (7.5 Gbit/s)** |
| Linux → Windows, link speed test (memory to memory) | 14.5 Gbit/s |
| Windows → Linux, 4 GiB file | 447 MiB/s (3.8 Gbit/s), measured before the Linux receive tuning |

A transfer can't be faster than the receiving disk. Many laptop SSDs, especially QLC drives, slow down to a few hundred MB/s once their cache is full. On Linux, Thunder Share writes received data to disk continuously, so a long transfer runs steadily at disk speed instead of stalling. The link speed test shows what the cable itself can do.

More results, including loopback benchmarks, are in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).

## Security

- **Encrypted and authenticated.** Every connection uses TLS 1.3 with mutual authentication. Each installation has its own key, and the key's fingerprint is the device ID.
- **Pairing.** The 6-digit code is derived from the TLS session, so a man in the middle can't make both screens match. Automatic pairing applies only when both ends are on the same Thunderbolt link, and it can be turned off in Settings.
- **Approval.** Nothing is written until you accept, unless you turn on auto-accept for paired computers.
- **Safe paths.** Incoming names are checked for path traversal, absolute paths, Windows reserved names and symlinks. Files are written as `.part` and moved into place only when they are complete and verified.
- **Limits.** Connections from computers that aren't paired get strict limits on time, message size and number.
- **No cloud.** There are no servers, accounts or telemetry. By default only Thunderbolt/USB4 links are used.

The threat model is in [`docs/SECURITY.md`](docs/SECURITY.md).

## Troubleshooting

**The other computer doesn't appear**
- Make sure Thunder Share is open on both computers and the cable is a Thunderbolt/USB4 data cable.
- Windows: Device Manager → Network adapters should list "USB4(TM) P2P Network Adapter". Allow the app through Windows Firewall for the network type in use, which is often **Public**.
- Linux: `ip -br addr show thunderbolt0` should show an `fe80::` address. If it shows none, install the `.deb` or `.rpm`, or give the link a link-local address yourself:
  ```sh
  sudo nmcli con add type ethernet ifname thunderbolt0 con-name thunderbolt0 \
       ipv4.method link-local ipv6.method link-local connection.autoconnect yes
  ```

**Transfers are slow or uneven**
- Run the speed test in the app. If the link is fast but transfers are slow, the receiving disk is the limit.
- On Linux receiving from Windows, install the `.deb` or `.rpm` to get the receive tuning described above.

**Pairing fails**
- The error stays on the Connect page. Check the firewall on **both** computers, then select the computer again.

## Building from source

You need Rust 1.85 or newer and a C compiler (gcc or clang on Linux, MSVC Build Tools on Windows).

```sh
git clone https://github.com/Sl-Sanda-Ru/Thunder-Share.git
cd Thunder-Share
cargo build --release          # target/release/tshare-gui
cargo test --workspace         # unit, loopback integration and robustness tests
```

Packages:

```sh
scripts/package-linux.sh                                  # dist/: .deb, AppImage, tarball (+ .rpm if rpmbuild is installed)
CARGO_TARGET_DIR=target/xwin scripts/cross-windows.sh     # Windows .exe built on Linux with llvm-mingw
```

On Windows, `packaging/windows/package-portable.ps1` builds the ZIP and `packaging/windows/thunder-share.iss` (Inno Setup 6) builds the installer. Pushing a `v*` tag runs the release workflow, which builds every package and creates a draft GitHub release.

Full instructions are in [`docs/BUILD.md`](docs/BUILD.md).

## Project layout

```
crates/
  tshare-core/    networking, discovery, pairing and the transfer engine (library)
  tshare-gui/     desktop app (egui/eframe)
packaging/        Linux desktop entry, icons, RPM spec and system files; Windows installer and portable ZIP
scripts/          packaging and cross-compilation scripts
fuzz/             cargo-fuzz targets for the protocol decoders
docs/             architecture, protocol, security, build, testing and benchmarks
```

## Documentation

| Topic | File |
|---|---|
| Architecture | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Wire protocol (TSP/1) | [`docs/PROTOCOL_SPECIFICATION.md`](docs/PROTOCOL_SPECIFICATION.md) |
| Security model | [`docs/SECURITY.md`](docs/SECURITY.md) |
| Building and packaging | [`docs/BUILD.md`](docs/BUILD.md) |
| Tests | [`docs/TESTING.md`](docs/TESTING.md) |
| Benchmarks | [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) |

## License

Licensed under either of

- Apache License, Version 2.0 ([`LICENSE`](LICENSE))
- MIT license ([`LICENSE-MIT`](LICENSE-MIT))

at your option.

Thunderbolt™ is a trademark of Intel Corporation. USB4® is a trademark of USB Implementers Forum. Thunder Share is an independent project. It is not affiliated with or endorsed by Intel, and it does not work with Intel® Thunderbolt™ Share.
