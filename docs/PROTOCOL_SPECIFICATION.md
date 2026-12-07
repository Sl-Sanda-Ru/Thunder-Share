# thunder-share Protocol Specification — TSP/1

Status: implemented in `crates/tshare-core` (version 1). The normative source is `crates/tshare-core/src/proto.rs`. This document describes it.

TSP/1 is a new, independent protocol. It is **not** compatible with Intel Thunderbolt Share.

## 1. Transport

| Item | Value |
|---|---|
| Network | Any IP link. By default only interfaces classified as Thunderbolt/USB4 (`NetworkMode::ThunderboltOnly`) |
| TCP port | 47100 (configurable) |
| UDP discovery port | 47101 |
| IPv6 discovery group | `ff02::7473:6872` (link-local scope) |
| Security | TLS 1.3 only, mutual certificate authentication, ALPN `tshare/1`, no session resumption |
| Byte order | Little-endian for fixed-width integers. Postcard varints inside control messages |

Connections are dual-stack. IPv6 link-local addresses carry the interface scope ID (`fe80::1%7`).

## 2. Identity

- Each device has a long-lived self-signed ECDSA P-256 certificate (`config/identity/cert.der`, private key `key.pk8`, mode 0600 on Unix).
- **Device ID** = `BLAKE3(certificate DER)`, 32 bytes. Short form: first 8 bytes as `xxxx-xxxx-xxxx-xxxx`.
- Certificate chains are not validated. Each side verifies the TLS 1.3 `CertificateVerify` signature, which proves possession of the key, and then checks the device ID against its trusted-device store.

## 3. Discovery beacon (UDP)

The payload is a postcard-encoded `Beacon`, at most 512 bytes:

| Field | Type | Notes |
|---|---|---|
| magic | `[u8;4]` | `"TSHB"` |
| version | u16 | protocol version |
| device_id | `[u8;32]` | |
| name | String | ≤ 128 bytes UTF-8 |
| tcp_port | u16 | non-zero |
| seq | u32 | increments per beacon |

- Sent every 1 s on each eligible interface: IPv6 multicast to `[ff02::7473:6872%ifindex]:47101`, and IPv4 directed broadcast (for example `169.254.255.255:47101`).
- The receiver uses the **source address** of the datagram plus `tcp_port` as the peer's dial address. A beacon is dropped if it is malformed, our own, or arrived on an interface not allowed by the network mode. A peer disappears from the list 5 s after its last beacon.
- Beacons are unauthenticated hints. All trust decisions happen in TLS.

## 4. Framing

Inside TLS, each frame is:

```
u32 len (LE)      length of kind + body
u8  kind          1 = control, 2 = data
body              len - 1 bytes
```

- **Control** (`kind = 1`): the body is one postcard-encoded `Msg` (§5) with no trailing bytes. Body ≤ 16 MiB from a paired peer, ≤ 64 KiB during the handshake and from a peer that is not paired (checked before the body is read).
- **Data** (`kind = 2`): the body is a 48-byte block header followed by the payload.

```
u32  file      manifest index
u64  block     block index (offset = block * block_size)
u32  len       payload length (must equal len - 49)
[32] hash      BLAKE3(payload)
...  payload   ≤ 16 MiB
```

A receiver closes the connection on any of: zero length, unknown kind, oversized frame, length mismatch, a data frame on a control connection, or a control message that fails to decode.

## 5. Control messages

Postcard encodes an enum as a varint variant index followed by its fields in declaration order. Strings are a varint length plus UTF-8 bytes. `Option` is a 0/1 byte plus the value. `Vec` is a varint length plus the items.

| # | Message | Fields | Direction |
|---|---|---|---|
| 0 | `Hello` | version u16, min_version u16, device_name String, os String, app_version String, listen_port Option<u16>, role Role | initiator → responder (first frame) |
| 1 | `HelloAck` | version u16, device_name, os, app_version, trusted bool, listen_port Option<u16> | responder → initiator |
| 2 | `PairRequest` | — | either |
| 3 | `PairConfirm` | accept bool | either |
| 4 | `Ping` | nonce u64 | either, every 1 s |
| 5 | `Pong` | nonce u64 | reply |
| 6 | `Offer` | transfer [u8;16], total_entries u32, total_bytes u64, block_size u32, streams u8, resume bool | sender |
| 7 | `OfferEntries` | transfer, first_index u32, entries Vec<Entry> (≤ 4096) | sender |
| 8 | `Accept` | transfer, skip_files Vec<u32>, partial Vec<PartialFile> | receiver |
| 9 | `Reject` | transfer, reason RejectReason | receiver |
| 10 | `Pause` | transfer | either |
| 11 | `Resume` | transfer | either |
| 12 | `Cancel` | transfer, reason String | either |
| 13 | `FileDone` | transfer, file u32 | receiver |
| 14 | `FileFailed` | transfer, file u32, error String | either |
| 15 | `SenderDone` | transfer | sender |
| 16 | `TransferComplete` | transfer | receiver |
| 17 | `Error` | message String | either |
| 18 | `Bye` | — | either |

Auxiliary types:

- `Role` = `0 Control` | `1 Data { transfer: [u8;16], stream: u8 }` | `2 SpeedTest { download: bool, duration_ms: u32, stream: u8 }`
- `Entry` = `{ path: String, kind: EntryKind }`. Paths are relative and `/`-separated.
- `EntryKind` = `0 Dir` | `1 File { size: u64, mtime_ns: Option<i64>, executable: bool }`
- `PartialFile` = `{ file: u32, done: Vec<(u64, u64)> }`. Half-open ranges of blocks already stored.
- `RejectReason` = `0 Declined`, `1 NotPaired`, `2 Busy`, `3 InvalidManifest`, `4 InsufficientSpace`, `5 Unsupported`

## 6. Connection establishment

1. TCP connect, then TLS 1.3 with mutual authentication and ALPN `tshare/1`. Timeouts: 5 s connect, 10 s handshake. At most 16 inbound connections may be in this handshake phase (TLS + `Hello`/`HelloAck`) at once; further connections are dropped. A connection leaves the phase as soon as `HelloAck` is sent, so long data or speed-test sessions never hold a handshake slot.
2. The initiator sends `Hello`. The responder checks `min_version ≤ 1 ≤ version`; otherwise it sends `Error` and closes.
3. **Role Control:** the responder sends `HelloAck` and the connection becomes the peer's control channel. If both devices connect to each other at the same time, both keep the connection initiated by the **smaller device ID** and close the other. At most 8 control connections from peers that are not paired may be open at once; a 9th gets `Error` and is closed.
4. **Role Data:** accepted only from a *trusted* peer for an *accepted* incoming transfer with that ID, and only while that transfer has fewer than 16 data streams open. Otherwise the responder sends `Error` and closes.
5. Keep-alive: `Ping` every 1 s. If nothing arrives for **6 s**, the peer is considered lost (for example a pulled cable). TCP keep-alive (5 s idle, 1 s interval) is also enabled.
6. Each side learns the other's dial address from `listen_port` (Hello/HelloAck) plus the observed remote IP.

## 7. Pairing (numeric comparison)

1. A sends `PairRequest`. A and B each compute the code:
   `EKM = TLS-Exporter("EXPORTER-tshare-pairing-v1", no context, 32 bytes)`
   `code = u32_le(BLAKE3-derive-key("thunder-share pairing SAS v1", EKM ‖ min(idA,idB) ‖ max(idA,idB))[0..4]) mod 10^6`, displayed as `123 456`.
2. Both users compare the codes. Each side sends `PairConfirm{accept}`.
3. When both sides have accepted, each stores the other's device ID in `trusted_devices.json`. A MITM that terminates TLS separately with each side cannot make the two exporters match. The chance of forcing equal codes is 10⁻⁶ per attempt.
4. **Auto-pair (local policy, no wire change):** if `auto_pair` is enabled and the connection runs over a Thunderbolt/USB4 link (or `auto_pair_any_network` is set), each side trusts the peer as soon as the handshake completes and before sending `HelloAck`. "Over a Thunderbolt link" means **both** ends of the TCP connection are on it: the local address belongs to an up Thunderbolt interface, and the remote address is inside that interface's on-link IPv4/IPv6 prefix, or is an IPv6 link-local address whose scope ID is that interface's index. If the prefix length is unknown the check fails (no auto-pair), and it also fails when the remote address is on-link through a non-Thunderbolt interface as well (for example APIPA on Wi-Fi too). Checking only the local address is not enough: with the weak host model a LAN host can reach the Thunderbolt address over Wi-Fi/Ethernet. A device the user removed with *Forget* is never auto-paired again; only the code flow can trust it (which lifts the block). Each side applies its own policy. A side with auto-pair off still requires the code flow.
5. Timeout 120 s. Untrusted control connections may only ping or pair. Any `Offer` is answered with `Reject{NotPaired}`. An untrusted control connection is closed 180 s after it connected, whatever it sends; when a pairing prompt is in progress the limit is extended once, to at least 120 s from that moment. Each device can have at most one pairing prompt pending, and a device's `PairRequest`s produce at most one prompt per 30 s (a successful pairing, or *Forget*, resets this).

## 8. Transfer

```
Sender                                         Receiver
  Offer(id, n, bytes, bs, streams, resume) ->
  OfferEntries(id, 0, [..4096])            ->
  OfferEntries(id, 4096, [...])            ->   validate manifest, ask user
                                           <-   Accept(id, skip, partial) | Reject
  [streams × TLS data connections, Hello{Data{id, k}}]
  data frames (file, block, len, hash, payload) ==> verify hash, pwrite at block*bs
                                           <-   FileDone(id, f)  (per finished file)
  SenderDone(id)                           ->   wait until all data streams drained
                                                (missing blocks?  -> FileFailed…, Accept again)
                                           <-   TransferComplete(id)
```

- **Manifest validation** (receiver): each path passes `pathsafe::validate_remote_path`; no duplicates (case-insensitive on Windows); no file used as a directory; sizes add up to `total_bytes`; at most 1,000,000 entries; free space ≥ `total_bytes`.
- **Block size**: a power of two from 64 KiB to 16 MiB (default 4 MiB). Block count = ⌈size / bs⌉.
- **Scheduling** (sender): one shared queue ordered by file and then block, consumed by `streams` connections (1–16, default 4).
- **Verification**: every block is checked against its BLAKE3 hash before it is written. A block that fails is not marked received and is sent again after `SenderDone`.
- **After `SenderDone`**: the receiver waits until every data stream of the transfer has ended and its queued blocks are written. There is no fixed grace period; it stops waiting only after 120 s without any progress. If blocks are still missing it sends `Accept` again (a resend round). After 3 rounds it fails the transfer itself and sends `Cancel{reason}` naming the cause: blocks that failed hash verification, or blocks that never arrived. The sender also fails a transfer whose receiver asks for more than 3 rounds.
- **Failed files**: a file the receiver cannot store (open, size, write, verify or rename error, including disk full and too many open files) is reported with `FileFailed` carrying the OS error, and the transfer completes without it. A file the sender cannot read (or that changed since it was selected: size or modification time differs) is reported by the sender with `FileFailed`. Failed files are listed in `skip_files` of later `Accept`s, and the receiver repeats `FileFailed` for each of them before every `Accept`, so a restarted sender counts them as failed, not done.
- **Terminal messages** (`FileDone`, `FileFailed`, `TransferComplete`, `Reject`, `Cancel`) are queued with backpressure and never dropped when the control queue is full. Only `Pong` may be dropped.
- **Placement**: data goes to `<dest>/.tshare-partial/<id>/<n>.part`. When a file is complete it may be re-read and verified (optional), fsynced (optional), and gets its mtime and Unix exec bit. It is then renamed into place under the conflict policy: Rename → `name (1).ext`, Overwrite, or Skip. Top-level name clashes are resolved once at accept time, so a resumed transfer keeps the same names.
- **Directories** and **empty files** are created at accept time.
- **Approval and reconnects**: an offer that waits for the user's decision survives a lost control connection for 60 s. A re-offer with the same transfer ID and manifest from the same peer reattaches to the open prompt (no new prompt, no rejection). After 60 s without the peer the offer is cancelled.
- **Pause/Resume**: either side may pause, also before the receiver accepts. The sender stops scheduling blocks; blocks already in flight still arrive.
- **Cancel**: either side. The receiver deletes the partial directory.

## 8a. Link speed test

The test measures throughput memory to memory, with no disk involved. It is allowed only between paired peers and runs one test at a time per node.

1. **Latency:** the initiator opens `streams` connections with `Hello{role: SpeedTest{download: false, duration_ms, stream: k}}`. On stream 0 it sends 5 `Ping`s, which the responder echoes as `Pong`; latency is the best round trip.
2. **Upload:** each stream sends 1 MiB data frames until the deadline, then `Bye`. The responder replies `Pong{nonce: bytes_received}`. Upload rate = Σ received / elapsed.
3. **Download:** the initiator opens new streams with `download: true`. The responder sends data frames for `duration_ms` (capped at 30 s), then `Bye`. Download rate = Σ received / elapsed.

Block headers in speed-test frames carry `file = 0`, `block = 0` and a zero hash, and are discarded. The responder accepts at most 16 concurrent speed-test streams.

## 9. Interruption and resume

- When the control connection is lost, or a data stream fails, both sides mark the transfer **Interrupted**, and the receiver closes the transfer's data streams. The receiver saves `state.json`: per-file received-block ranges, finished and failed files, and the manifest hash. It also saves an index in `data/incoming/<id>.json`, and it writes this state every 2 s while active. Before each write it flushes (`sync_data`) the `.part` files that received blocks since the last save, so `state.json` never claims blocks that are not on disk.
- The sender saves its manifest and source paths in `data/outgoing/<id>.json`. It reconnects every 3 s using discovery or the last known address, then sends `Offer{resume: true}` with the same transfer ID and manifest. A send that cannot connect at all fails immediately and leaves nothing to resume. Before reading a source file the sender checks that its size and modification time still match the manifest; otherwise the file fails with "source changed", so a resumed file never mixes old and new data.
- The receiver matches the transfer ID, peer ID and `BLAKE3(manifest ‖ block_size)`, and answers `Accept` with `skip_files` and `partial` ranges **without asking the user again**. A block range is trusted only if the `.part` file exists with the expected length.
- This works across application restarts on either side, and across cable unplug and replug.

## 10. Limits (resource-exhaustion protection)

| Limit | Value |
|---|---|
| Control frame | 16 MiB (64 KiB before the peer is paired) |
| Data payload | 16 MiB |
| Entries per transfer / per page | 1,000,000 / 4096 |
| Path length / component / depth | 4096 bytes / 255 bytes / 128 |
| Device name | 128 bytes |
| Peer certificate | 16 KiB |
| Concurrent unauthenticated handshakes | 16 (slot released once `HelloAck` is sent) |
| Handshake / hello timeout | 10 s |
| Concurrent control connections from unpaired peers | 8 |
| Lifetime of an unpaired control connection | 180 s from connect (+ once ≥ 120 s while a pairing prompt is open) |
| Pairing prompts caused by one device | 1 pending; at most 1 per 30 s |
| Manifest memory of offers being received or awaiting approval (all peers) | 256 MiB, then `Reject{Busy}` |
| Data streams per transfer | 16 (enforced by the receiver) |

## 11. Versioning

`Hello.version` is the highest version the sender speaks, and `min_version` the lowest. A future version that changes message layout must bump `PROTOCOL_VERSION`, and must keep version 1 decoding for as long as `MIN_PROTOCOL_VERSION` stays 1. New `Msg` variants may only be appended at the end. An old peer cannot decode an unknown variant and will close the connection, so a new variant may be sent only to peers whose `version` advertises it.
