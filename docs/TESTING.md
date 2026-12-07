# Testing

```sh
cargo test --workspace            # everything below except hardware and fuzz runs
cargo test -p tshare-core --test loopback -- --nocapture
cargo run --release -p tshare-core --example bench -- --case 1g --verify
```

Status labels:

- ✅ passed in this environment (Linux x86-64, i9-13980HX, rustc 1.93.1, 2026-11-28)
- 🔲 defined but not run here
- ⚠️ requires real Thunderbolt/USB4 hardware; **not performed**

## Automated tests

| Category | Where | What | Status |
|---|---|---|---|
| Protocol serialization | `proto.rs` tests | control/data round-trip, oversize, unknown kind, length mismatch, data-on-control, block math > 100 GB, offer bounds | ✅ |
| Path safety | `pathsafe.rs` tests | traversal vectors, Windows reserved names/characters, symlink placement refusal, unique naming | ✅ |
| TLS / identity | `tls.rs`, `identity.rs` | mutual auth, device ID pinning, both sides derive the same pairing code, symmetric SAS | ✅ |
| Discovery | `discovery.rs` | beacon codec and rejects, interface classification, two instances discovering each other over loopback | ✅ |
| Interface detection | `netif.rs` | description matching, loopback enumeration, simulated XDomain sysfs tree | ✅ |
| Thunderbolt-link predicate (auto-pair, TB-only inbound) | `netif.rs` | both ends on the link: LAN peer reaching the TB address (weak host model) refused, IPv6 scope mismatch, unknown prefix fails closed, interface down, APIPA also on Wi-Fi | ✅ |
| Receiver | `receiver.rs` | blocks out of order, duplicates, bad blocks, conflict rename/skip, save/restore/resume, missing `.part` invalidation, symlinked destination refusal; snapshot writer produces the `IncomingState` layout and never lets an older snapshot overwrite a newer one | ✅ |
| Sender | `sender.rs` | queue with skip/partial, full stream encode, source-changed detection (size, and same-size edit by modification time) | ✅ |
| Trust store | `trust.rs` | forgotten device blocked from auto-pair across restarts; code pairing lifts the block | ✅ |
| Framing limits | `proto.rs` | 64 KiB control-frame cap before pairing, 16 MiB after | ✅ |
| Transfer model | `transfer.rs` | bitmap ranges, scanning (symlinks skipped, hidden files), manifest validation and hash | ✅ |
| Settings / trust / history | respective modules | persistence, clamping, limits | ✅ |
| Integration: pairing + directory transfer | `tests/loopback.rs` | unpaired send refused; nested dirs, empty dir, empty file, 300 small files, multi-block file; rename-on-conflict; history | ✅ |
| Integration: bidirectional + concurrent | `tests/loopback.rs` | 6 simultaneous transfers, 3 in each direction | ✅ |
| Integration: auto-pair | `tests/loopback.rs` | default policy does not auto-trust a non-TB (loopback) link; `auto_pair_any_network` pairs on connect and the transfer completes without codes | ✅ |
| Integration: link speed test | `tests/loopback.rs` | unpaired peer refused; paired peers get upload/download > 1 MB/s, latency, progress events ending in Done; repeated test works | ✅ |
| GUI: button inside a selectable card receives the click (regression) | `theme.rs` test | simulated pointer press/release | ✅ |
| Integration: approval | `tests/loopback.rs` | reject, accept to custom folder, cancel while awaiting approval | ✅ |
| Network interruption | `tests/loopback.rs` | pause/resume, then the control connection is dropped mid-transfer (simulated cable pull); auto-reconnect and resume; content verified | ✅ |
| Restart recovery | `tests/loopback.rs` | receiver process "crashes" mid-transfer, restarts with the same identity, resumes from disk | ✅ |
| Deadlock regression (Unix) | `tests/loopback.rs` | sender reports `FileFailed` for the last outstanding file (unreadable source); both sides complete within a watchdog timeout; done + failed = total on both sides | ✅ |
| Many data streams | `tests/loopback.rs` | 2 × 8 data streams held open (paused before accept) do not block a new control connection; a third 8-stream transfer (24 streams) and all content complete | ✅ |
| Failed send | `tests/loopback.rs` | send to an unreachable peer returns an error and leaves no transfer or saved state for auto-resume | ✅ |
| Forget device | `tests/loopback.rs` | Forget emits Disconnected, interrupts the transfer, auto-pair does not re-trust the device on reconnect (resume refused as unpaired), code pairing still works | ✅ |
| Approval across reconnect | `tests/loopback.rs` | control connection dropped while the approval prompt is open; the sender's re-offer reattaches; accept completes | ✅ |
| Unpaired limits | `tests/robustness.rs` | 9th unpaired control connection refused; a 100 KiB control frame from an unpaired peer closes it and frees the slot | ✅ |
| Malformed packets / fuzz | `tests/robustness.rs` | 60k random and mutated inputs to all decoders; manifest fuzz with hostile components | ✅ |
| Hostile peer | `tests/robustness.rs` | garbage, oversized frame, data for unknown transfer, unpaired offer, protocol violation; node keeps working | ✅ |
| Network policy | `tests/robustness.rs` | Thunderbolt-only mode refuses outgoing and incoming non-TB connections | ✅ |
| GUI | `tshare-gui` tests | responsive step indicator; firewall profile/port evaluation, block precedence, unknown status, command quoting | ✅ |
| IPv6 connection regression | `node/mod.rs`, `discovery.rs` tests | failed IPv6 route falls back to IPv4; selected peer identity checked before auto-pair; distinct Windows IPv6 scope index | ✅ |
| GUI launch | manual (`TSHARE_SCREENSHOT`) | window renders on Wayland and shows a discovered peer | ✅ |
| cargo-fuzz | `fuzz/` | libFuzzer targets `decode_msg`, `read_frame`, `manifest` | 🔲 (nightly; runs in CI) |
| Windows test suite | CI `windows-2025` | full `cargo test` | 🔲 (cross-compiled only here) |

Total: 67 automated tests (2026-12-07): 43 core unit tests, 12 loopback integration tests and 5 robustness tests (all 60 passing locally with `cargo test -p tshare-core`), plus 7 GUI tests (count from 2026-12-04; not re-run with this change). Socket-based tests require permission to use local networking.

## Performance tests

See `BENCHMARKS.md`. The loopback cases cover 1 MiB, 100 MiB, 1 GiB, 10 GiB, 100 GiB, and 5,000 small files, plus stream and block-size variations.

## Real-hardware tests (Linux ↔ Windows 11, one TB cable, 2026-11-28)

| Test | Result |
|---|---|
| Historical CLI hardware check: Windows binary runs and detects `USB4(TM) P2P Network Adapter #2` as Thunderbolt (20 Gbps reported) | ✅ |
| Linux detects `thunderbolt0` (driver `thunderbolt-net`), 20 Gb/s × 1 lane, remote "Windows USB4(TM) Connection Manager" | ✅ |
| Discovery over the TB link (Windows found the Linux peer, marked `thunderbolt`) | ✅ |
| Auto-pair on connect over Thunderbolt (both sides) | ✅ |
| Windows → Linux: 64 MiB random + folder tree (SHA-256 and contents verified), 2 GiB | ✅ |
| Linux → Windows: 2 GiB and 8 GiB random (SHA-256 verified on Windows), repeated runs with conflict rename `name (n).bin` | ✅ |
| Connection over IPv6 link-local with scope (`[fe80::…%41]:47100`) and over APIPA IPv4 | ✅ |
| Link loss mid-transfer (`thunderbolt0` down 10 s): Interrupted, auto-reconnect, resume, completed, SHA-256 match | ✅ |
| Throughput matrix 1/4/8 streams in both directions | ✅ see `BENCHMARKS.md` |
| Physical cable unplug (as opposed to interface down) | ⚠️ not performed |
| Windows GUI on the Windows host | ⚠️ not performed (SSH sessions cannot open a desktop window) |
| Windows 11 ↔ Windows 11, Linux ↔ Linux over TB, through a dock | ⚠️ not performed |

Bugs found and fixed by these runs: (1) `.tshare-partial/<id>/state.json` was re-created by the autosave after cleanup; (2) sender progress showed 0 B while interrupted.

Suggested procedure: open Thunder Share on both computers and check the Thunderbolt link status on the Connect page. Select the connected computer, confirm pairing if prompted, choose a file or folder, and start the transfer. Approve it on the receiving computer, verify the received contents, and repeat in the other direction.

## Windows firewall repair validation (requires a Windows desktop)

The Windows target cross-check passes on Linux; the UAC and NetSecurity commands must still be exercised on Windows. On the Connect page, test allowing the initial firewall prompt, declining it, Private-only rules, separate rules per profile, a custom port, a managed block policy, and unavailable PowerShell/NetSecurity. Check that **Allow through firewall** prompts for elevation once, handles cancellation, and rechecks the effective rules after completion. Only this executable’s local inbound blocks and allow rules should change. Pair and transfer over IPv6 and IPv4 after repair, then repeat from the other computer. A ready local status must not be treated as proof that the remote firewall permits connections.
