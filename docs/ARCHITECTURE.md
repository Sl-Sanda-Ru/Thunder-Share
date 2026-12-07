# thunder-share Architecture

## Goals and constraints

- Native, lightweight file sharing between Windows and Linux over the OS-provided Thunderbolt/USB4 IP adapter. Ordinary Ethernet is available as an opt-in fallback.
- No kernel drivers, no cloud, no telemetry, no web runtime.
- Plain IP sockets over the OS adapter, with our own protocol.

## Workspace

```
crates/
  tshare-core/   library: everything except UI
  tshare-gui/    `tshare-gui` binary (egui/eframe)
packaging/       desktop file, icon, Debian/RPM/AppImage/Windows installer scripts
docs/            this documentation
```

## tshare-core modules

| Module | Responsibility |
|---|---|
| `proto` | Wire types (`Msg`, `BlockHeader`, `Entry`), framing, limits, codec |
| `tls` | rustls 1.3 client/server configs, fingerprint-pinning verifiers, pairing code (TLS exporter) |
| `identity` | Self-signed ECDSA certificate, device ID = BLAKE3(cert) |
| `trust` | Paired-device store (JSON) |
| `netif` | Interface enumeration and Thunderbolt classification (sysfs / `GetAdaptersAddresses`), link info |
| `discovery` | UDP beacons: IPv6 link-local multicast plus IPv4 directed broadcast |
| `pathsafe` | Remote path validation, Windows sanitisation, symlink-safe placement, conflict naming |
| `transfer` | Shared types: `TransferInfo`, `TransferState`, block `Bitmap`, manifest scan, validation, hash |
| `sender` | Shared work queue, per-stream pipeline (blocking reader → bounded channel → async TLS writer) |
| `receiver` | `Incoming` state: block verify and write, `.part` files, resumable `state.json`, finalisation |
| `node` | Orchestrator: listener, control connections, pairing, offers, data streams, resume, history, events. Split into `node/mod.rs` (types, lock order, getters, user controls, persistence), `control.rs` (connections, handshake, control channel, speed test, discovery, housekeeping), `pairing.rs`, `outgoing.rs`, `incoming.rs` |
| `config` | `Settings`, on-disk `Paths` (overridable with `TSHARE_HOME`) |
| `history`, `util` | Transfer history; formatting, rate meter, positional I/O, atomic writes |

## Runtime model

```
          +--------------------------- Node (Arc<Inner>) ----------------------------+
UI  --->  | async API: connect/pair/send/accept/pause/cancel      snapshots: peers(), |
(GUI)     |                                                       transfers(), ...    |
  <---    | broadcast<NodeEvent>                                                      |
          |                                                                           |
          |  accept_loop ── handle_inbound ─┬─ Control → run_control (reader+writer)  |
          |                                 └─ Data    → run_data_receiver            |
          |  discovery::run (UDP v4/v6)  →  sighting_loop                             |
          |  housekeeping (250 ms): rates, interface poll (2 s), state save, expiry,  |
          |                         auto-reconnect for interrupted transfers          |
          +---------------------------------------------------------------------------+
```

- **Tokio** multi-threaded runtime for all network I/O.
- **File I/O** runs on blocking threads, so async workers are never blocked by disk:
  - Sender: one blocking reader per stream does positional read + BLAKE3 and feeds a 3-deep channel to the async writer. Buffers are recycled.
  - Receiver: per data stream, the async reader hands frames to one long-lived blocking writer through a 4-deep bounded channel (`blocking_recv` on the writer side, so there is no per-block task spawn). The writer verifies, `pwrite`s and updates the bitmap under a short `std::sync::Mutex`. Finalising a file (optional re-read verification, fsync, rename into place) runs **outside** that mutex: `Incoming::begin_finalize` takes the handle under the lock, `FinalizeJob::run` does the I/O, `Incoming::end_finalize` records the result.
  - Receiver state: every 2 s the housekeeping task takes a `StateSnapshot` under the lock (block bitmaps of partial files and small lists; the manifest is serialised once per transfer and shared). A blocking task then `sync_data`s the `.part` files that received blocks since the last save and writes `state.json` atomically. Snapshots carry a sequence number, so an older one never overwrites a newer one, and none is written after cleanup.
- **Backpressure**: bounded channels on both sides, so TCP flow control propagates to the reader. Memory per stream is about `(channel depth + 2) × block_size`. With the defaults (4 streams × 4 MiB) the measured peak RSS for both nodes together is about 185 MiB (see `BENCHMARKS.md`). Memory does not grow with file size.
- **No `MutexGuard` across `.await`** (std mutexes only guard short critical sections). Lock order is `outgoing/incoming map → transfer state → Incoming`; all other mutexes are leaves (see the comment above `Inner` in `node/mod.rs`). Never lock inside the scrutinee of `if let`/`match`/`while let` when the body may lock again: in edition 2021 the guard lives for the whole statement (this caused a receiver deadlock when `FileFailed` arrived for the last outstanding file). The receiver's `Incoming` is held in a `OnceLock`, set once on accept, so reading it takes no lock at all.
- **Handshake slots**: 16 inbound handshakes may run at once. The slot is released right after `HelloAck`, so long data or speed-test sessions never block new control connections. The receiver tracks the data streams of each incoming transfer (cap 16), which also tells it when everything has drained after `SenderDone`.
- **Control messages that must arrive** (`FileDone`, `FileFailed`, `TransferComplete`, `Reject`, `Cancel`) are queued with backpressure (`send().await`, or `blocking_send` from the writer threads); only `Pong` uses `try_send`.

## Data flow of one transfer

1. Sender: `scan_sources` walks the selection without following symlinks and builds the manifest.
2. `Offer` + `OfferEntries` pages go over the control connection.
3. The receiver validates the manifest, asks the user (or auto-accepts for paired devices if enabled), creates directories and empty files, and replies `Accept` with resume information.
4. The sender builds the work queue, minus blocks the receiver already has, and opens N data connections. Each connection drains the shared queue.
5. The receiver verifies each block, writes it to `.part`, and marks it in the bitmap. A complete file is finalised and moved into place, and the receiver sends `FileDone` (or `FileFailed` with the OS error if it cannot be stored).
6. Sender `SenderDone` → the receiver waits until all of the transfer's data streams have drained (no fixed delay; 120 s without progress at most), then sends `TransferComplete`, or `Accept` again for any missing blocks. After 3 such rounds it fails the transfer with a reason that says whether blocks failed verification or never arrived.

## Thunderbolt specifics

- Adapter detection: Linux driver `thunderbolt-net`, or a name starting with `thunderbolt*`. Windows descriptions `USB4(TM) P2P Network Adapter*` / `Thunderbolt(TM) Networking*`.
- IPv6 link-local is preferred because both OSes configure it automatically. Windows IPv6 scopes and multicast use `Ipv6IfIndex`, independently of the IPv4 interface index. Pairing, send, speed tests and reconnects try alternate discovered addresses if the preferred route fails, checking the selected peer’s certificate identity before trusting or registering the connection. IPv4 APIPA is used when present.
- Default `NetworkMode::ThunderboltOnly` is enforced in four places: discovery send, discovery receive, outgoing connect (`addr_allowed`), and inbound accept (`netif::thunderbolt_link_of`: the socket's local address must be on an up Thunderbolt interface **and** the remote address on the same link, by on-link prefix or IPv6 scope ID). Auto-pair uses the same check plus a refusal when the remote address is also on-link through another interface.
- Link details (lanes, per-lane speed, remote host name) come from sysfs on Linux. Windows shows only its fixed adapter-reported speed, labelled as such.
- Cable unplug: the adapter disappears or its pings stop. After 6 s the control connection is dropped, and transfers become `Interrupted` and keep their partial state. When the cable returns, discovery or the last known address triggers a reconnect and an automatic resume.

## Disk throughput on Windows receivers (hypothesis; needs hardware validation)

Observation: Linux → Windows over Thunderbolt reaches about 7.5 Gbit/s writing files, against 14.5 Gbit/s memory to memory (speed test).

Hypothesis: NTFS keeps a *valid data length* (VDL) per file. A write that starts beyond the VDL makes NTFS zero-fill the gap first. The receiver pre-extends each `.part` file with `set_len`, which moves end-of-file but not the VDL. With 4 streams, the blocks of one file arrive slightly out of order (the sender's shared queue hands out blocks file by file in ascending order, and every stream pops the next block as soon as it has room, so the streams run in tight lockstep, but completion order within a window of about `streams` blocks is arbitrary). Each time block `k + 3` lands before `k`, NTFS zero-fills the blocks in between and the real data then overwrites them. In the worst case every byte is written twice, which matches the observed halving.

What was checked and changed:

- The sender already dispatches each file's blocks in ascending order across streams in lockstep (`WorkQueue` is a single FIFO ordered by file, then block; readers prefetch at most 3 blocks each). No sender change.
- Not changed: dropping `set_len` on Windows would not help, because a write beyond end-of-file zero-fills the gap in the same way. `SetFileValidData` would avoid the zero-fill but needs `SE_MANAGE_VOLUME_NAME` (administrator) and exposes stale disk contents, so it is not used.
- Not changed yet: the mitigation that needs no privileges is a per-file in-order write sequencer on the receiver (park a block that is ahead of the file's contiguous high-water mark in a small bounded buffer, write it once the gap is filled, and fall back to an out-of-order write when the buffer is full or a stream stalls). It is not implemented because it cannot be validated without Windows + Thunderbolt hardware. Linux is unaffected either way (ext4/xfs/btrfs extend files sparsely and do not zero-fill on write).

Validation plan: on the Windows receiver, compare a 10 GiB transfer with `streams = 1` and `streams = 4` (single stream writes strictly in order), and watch disk write bytes vs. network bytes in Resource Monitor. If disk writes are about twice the network bytes with 4 streams but not with 1, the hypothesis holds and the sequencer is worth implementing.

## GUI

egui/eframe (glow renderer), laid out as a **wizard**: ① Connect (link status, connected computers) → ② Choose (drop zone and file pickers) → ③ Review (sender → receiver, selected items, total size) → ④ Transfer (progress ring, speed, ETA, throughput graph, pause/cancel) → ⑤ Done (summary). Activity, History and Settings are full-page overlays opened from the top bar. Incoming offers and pairing codes appear as modal cards.

Design system (`crates/tshare-gui/src/theme.rs`), chosen with the ui-ux-pro-max guidance:
- Flat style.
- Inter typeface: Regular for body text, SemiBold for headings (bundled, SIL OFL; `assets/fonts/`).
- Blue accent with a tonal variant per mode: `#2563EB` light, `#5B8CFF` dark.
- Slate neutrals; muted text `#475569` on light for at least 4.5:1 contrast.
- Semantic colours: success `#22C55E`, warning `#F59E0B`, error `#EF4444`.
- 16 px card radius, interactive targets at least 44 px, a step indicator for the multi-step flow.

egui was chosen over Iced for its smaller dependency tree, immediate-mode simplicity and built-in drag-and-drop. Its custom painter draws the progress ring, toggles and graphs.

The UI thread only reads snapshots. Every action is spawned on the background runtime, and results come back as toasts or events. Repaints are requested on node events, and every 100 ms while a transfer is active.

## Choices evaluated

| Candidate | Decision | Reason |
|---|---|---|
| Tokio | used | mature async networking |
| socket2 | used | dual-stack listener, multicast interface selection, keep-alive, buffer sizes |
| rustls + ring | used | TLS 1.3, pure-Rust protocol, hardware-accelerated AES-GCM/ChaCha via ring. ring builds with a C compiler only (no CMake) |
| BLAKE3 | used | per-block integrity, device IDs, manifest hash. SIMD, several GB/s |
| serde + postcard | used | compact, deterministic, documented wire format |
| windows-sys | used | `GetAdaptersAddresses`. Lighter than windows-rs |
| rtnetlink | not used | sysfs + `if-addrs` + 2 s polling is enough, and needs no netlink permissions or extra deps |
| QUIC (quinn) | not used | TCP + TLS is simpler. Kernel TSO/GRO on thunderbolt-net favours TCP |
| Compression | not used | the link is faster than general-purpose compressors on typical (already compressed) media. Can be added as a negotiated feature later |
| Zero-copy (`sendfile`/`TransmitFile`) | not used | incompatible with TLS record encryption in user space. kTLS is Linux-only and would split the code paths |
| egui vs Iced | egui | see above |
