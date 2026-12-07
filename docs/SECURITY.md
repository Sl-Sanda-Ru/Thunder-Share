# Security Model

## Threats considered

1. A malicious or compromised device on the same link: the cable, a dock, or with Ethernet fallback, the LAN.
2. A man-in-the-middle during first pairing.
3. Malformed or hostile protocol input aimed at memory exhaustion, crashes, or path traversal.
4. Local attackers who use symlinks or junctions to redirect writes.
5. Data corruption in transit or on disk.

Out of scope: a compromised local OS account, physical DMA attacks (handled by Thunderbolt security levels and IOMMU, not by this app), and traffic analysis.

## Controls

| Area | Control | Code |
|---|---|---|
| Encryption | TLS 1.3 only (AES-GCM / ChaCha20-Poly1305 via ring). No plaintext mode | `tls.rs` |
| Device authentication | Mutual TLS with self-signed ECDSA P-256 certificates. Device ID = BLAKE3(cert). The handshake signature proves key possession | `tls.rs`, `identity.rs` |
| Pairing | Numeric comparison: 6-digit code from a TLS exporter bound to both device IDs. Both users must confirm. 120 s timeout. One pending prompt per device, and at most one prompt per 30 s caused by the same device's requests (reset by a successful pairing) | `tls::sas_from`, `node/pairing.rs` |
| Auto-pair | `auto_pair` (default **on**) trusts a device without a code when the connection runs over a Thunderbolt/USB4 link: the physical cable stands in for verification. Both ends are checked: our local address must be on an up Thunderbolt interface **and** the remote address must be on the same link (inside that interface's on-link prefix, or IPv6 link-local with that interface's scope ID). This closes the weak-host-model hole where a LAN host reaches the Thunderbolt address over Wi-Fi/Ethernet. Unknown prefix length, or a remote address that is also on-link through another interface, means no auto-pair (fail closed). `auto_pair_any_network` (default off) extends auto-pair to Ethernet/Wi-Fi/loopback. Turning that on means anyone on the LAN can become trusted, so keep it off outside isolated test setups | `Node::maybe_auto_pair`, `netif::thunderbolt_link_of` |
| Trusted-device management | JSON store with mode 0600. Remove devices using Forget in the desktop app’s Settings. Forget closes the device's connection, interrupts its transfers and cuts their data streams, and records the device so auto-pair never trusts it again; only code pairing can (and lifts that block) | `trust.rs`, `Node::forget_device` |
| Authorisation | Unpaired peers may only ping or pair. Offers get `Reject(NotPaired)`. Data connections need a paired peer and an accepted transfer | `node/control.rs`, `node/mod.rs` |
| Incoming approval | Every offer needs explicit acceptance unless the user enables "auto-accept from paired devices" (off by default) | `Settings::auto_accept_trusted` |
| No remote filesystem access | Peers can only *offer* files. Nothing on the receiver can be read, listed or deleted remotely. This differs from the original, which exposes `CreateFile`/`ReadFile`/`DeleteFile` RPCs | design |
| Path traversal | Rejects absolute, drive-letter, UNC, `..`, `.`, empty, NUL, back-slash components. Limits on length and depth. Windows-reserved names and characters are sanitised | `pathsafe.rs` |
| Symlinks | The sender never follows symlinks (reports them as skipped). The receiver never creates symlinks and refuses to write through an existing symlink or junction anywhere under the download root (`place_under`). A symlink at the final destination is treated as a conflict | `pathsafe.rs`, `receiver.rs` |
| Malformed packets | Strict framing; postcard decode with no trailing bytes; size caps on every field; unknown frame kinds close the connection; data frames are rejected on control connections | `proto.rs` |
| Resource exhaustion | Frame/block/entry/path limits; control frames ≤ 64 KiB until the peer is paired (16 MiB after); 16 concurrent handshakes (slot released once the handshake is done, so open data streams cannot starve new connections); at most 8 unpaired control connections; unpaired connections closed 180 s after connecting whatever they send (extended once while a pairing prompt is open); ≤ 256 MiB of manifest data held by offers in progress or awaiting approval, across all peers; ≤ 16 data streams per transfer; 10 s handshake timeouts; free-space check before accept; bounded channels | `proto.rs`, `node/` |
| Integrity | BLAKE3 per block before writing. Optional re-read verification after write. Optional fsync. Files become visible only after every block has been verified | `receiver.rs` |
| Temporary files | `.part` files in a per-transfer folder under the destination, created by the app, removed on completion or cancellation. Atomic renames into place. State files are written with an atomic temp-file + rename | `receiver.rs`, `util::atomic_write` |
| Network exposure | Default mode uses Thunderbolt/USB4 interfaces only. Inbound connections are dropped before TLS unless both the local and the remote address are on the same Thunderbolt link (same rule as auto-pair, without the ambiguity check). Ethernet fallback is opt-in | `node::addr_allowed` (outgoing), `netif::thunderbolt_link_of` (inbound) |
| Least privilege | Runs as a normal user (Windows manifest `asInvoker`). Firewall inspection runs without elevation. Only clicking Allow through firewall starts a separate elevated helper with a Windows UAC prompt; it disables local inbound blocks for this executable and creates app-scoped TCP/UDP allow rules. The installer also needs administrator rights | packaging |
| Privacy | No telemetry, update checks, analytics, or cloud calls. The only network traffic is to peers on the local link. History stays local | design |

## Fuzzing and robustness tests

- `tests/robustness.rs`: 60,000 random and mutated inputs against every decoder; manifest-validation fuzz with hostile path components; a hostile TLS peer (garbage, oversized frames, data for unknown transfers, unpaired offers, protocol violations); enforcement of interface policy; the unpaired-connection cap and the 64 KiB pre-pairing frame limit.
- `netif.rs` unit tests: the Thunderbolt-link predicate (weak-host-model LAN peer, IPv6 scope mismatch, unknown prefix, interface down, APIPA on Wi-Fi as well).
- `fuzz/`: cargo-fuzz targets for `decode_msg`, `read_frame` and `validate_manifest`. They need nightly and were **not** run in this environment.

Windows firewall inspection uses the effective [ActiveStore policy](https://learn.microsoft.com/en-us/powershell/module/netsecurity/get-netfirewallrule), with structured output so Windows display language does not affect parsing. Inspection errors appear as an unknown status. The check cannot prove reachability through global restrictions, third-party firewalls or the remote computer.

## Known limitations

- A 6-digit code is a deliberate usability trade-off: an attacker gets a one-in-a-million chance per pairing attempt.
- With `auto_pair` on (the default), any device plugged in over a Thunderbolt cable, including through a dock, is trusted without confirmation. Incoming offers still need approval unless auto-accept is also on. Turn `auto_pair` off to require code comparison.
- In Thunderbolt-only mode, peers on a Thunderbolt link whose addresses are in different subnets (static addresses with manual routes) are refused; use the same subnet, link-local addressing, or "Allow Ethernet/other networks".
- There is no forward secrecy beyond TLS 1.3 sessions. Long-lived identity keys sit unencrypted on disk, protected by file permissions only. On Windows they rely on the user profile ACLs.
- Metadata (file names, sizes) is visible to the receiving user before approval, by design.
- If an attacker controls a *paired* device, they can offer files. Your approval is still required unless auto-accept is on.

## Reporting

There is no public bug bounty. Report issues privately to the maintainers.
