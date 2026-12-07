# Benchmarks

All numbers were measured on 2026-11-28. Throughput is **application-level**: files fully transferred, BLAKE3-verified per block, and written to disk (or tmpfs where noted). TB4's 40 Gbit/s link rate is not the achievable IP throughput.

## 1. Real Thunderbolt link: Linux ↔ Windows 11

| | |
|---|---|
| Linux host | ASUS Vivobook 16X Pro (K6604JI), i9-13980HX, kernel 7.0, `thunderbolt-net`. `thunderbolt0` peer: "Windows USB4(TM) Connection Manager", **20 Gb/s × 1 lane** |
| Windows host | Windows 11 build 26200 (x64), inbox **USB4(TM) P2P Network Adapter**, adapter-reported speed 20 Gbps |
| Addressing | APIPA 169.254/16 on both sides, plus IPv6 link-local. Both paths were used |
| Build | release; Windows binary cross-compiled (`x86_64-pc-windows-gnullvm`) |
| Settings | defaults: 4 MiB blocks, Thunderbolt-only mode, auto-pair |

| Direction | Payload | Streams | Wall time | Throughput |
|---|---|---|---|---|
| Linux → Windows | 8 GiB random | 1 | 12.7 s | 645 MiB/s (5.4 Gbit/s) |
| Linux → Windows | 8 GiB random | **4** | 9.1 s | **898 MiB/s (7.5 Gbit/s)** |
| Linux → Windows | 8 GiB random | 8 | 10.4 s | 789 MiB/s (6.6 Gbit/s) |
| Linux → Windows | 2 GiB random | 4 | ~2.2 s | ~940 MiB/s (7.9 Gbit/s) |
| Windows → Linux (tmpfs receiver) | 4 GiB | 1 | 9.0 s | 457 MiB/s (3.8 Gbit/s) |
| Windows → Linux (tmpfs receiver) | 4 GiB | 4 | 9.2 s | 447 MiB/s (3.8 Gbit/s) |
| Windows → Linux (tmpfs receiver) | 4 GiB | 8 | 9.3 s | 442 MiB/s (3.7 Gbit/s) |
| Windows → Linux (disk receiver) | 2 GiB | 4 | ~4 s | 510 MiB/s (4.3 Gbit/s) |

These historical hardware measurements used the CLI, which has since been removed. Wall time covers the whole run: process start, connect, TLS, offer, transfer, and final verification and rename.

Observations:

- **Asymmetry.** Windows → Linux plateaus at about 3.8 Gbit/s regardless of stream count, which points to a link or driver limit rather than the app. That matches an independent iperf report for USB4NET (3–4 Gbit/s Windows→Linux, about 16 Gbit/s Linux→Windows). The link here negotiated only **one lane at 20 Gb/s**.
- **Streams.** Four streams is the best default. One stream is limited by single-connection TLS throughput, and eight add contention.
- **Receiver disk.** The Linux test machine's encrypted NVMe/LVM sustains only about 97 MB/s with direct I/O (`dd oflag=direct`). An 8 GiB Windows→Linux run into that disk fell to 113–219 MiB/s. Use tmpfs, or a faster disk, to measure the link.
- **Not measured:** raw iperf3 on the same link (iperf3 was not installed), CPU and memory on the Windows side, and multi-hundred-GB transfers over TB.

### Link speed test (memory to memory, 5 s per direction)

| Streams | Linux → Windows (upload) | Windows → Linux (download) | Latency |
|---|---|---|---|
| 1 | 1.20 GiB/s (10.3 Gbit/s) | 481 MiB/s (4.0 Gbit/s) | 1.05 ms |
| 4 | **1.68 GiB/s (14.5 Gbit/s)** | 491 MiB/s (4.1 Gbit/s) | 0.28 ms |

With no disk involved, Linux → Windows reaches 14.5 Gbit/s, about twice the 7.5 Gbit/s file-transfer rate. That puts the file-transfer limit in that direction on the Windows write side, not the link. Windows → Linux stays at about 4 Gbit/s even memory to memory, which confirms the link/driver asymmetry. Loopback on the Linux host reaches 49.7 / 54.4 Gbit/s, the software ceiling.

### Link-loss recovery (real hardware)

8 GiB Linux→Windows transfer; `ip link set thunderbolt0 down` about 3.5 s in, `up` 10 s later:

```
12:10:45  control connection with windows-claw via 169.254.136.139:47100
          Transferring 15.82% … then link down
          Interrupted (will resume)
12:11:07  control connection with windows-claw (reconnect, ~11 s after link up)
12:11:07  resuming transfer T5e65d680
          Completed 100.00% 8.00 GiB      total wall time 32.9 s
```

The SHA-256 of the received file matched the source (`0a76c5e0…d032e`).

## 2. Loopback (software stack only)

Both nodes run in one process on the i9-13980HX (`cargo run --release -p tshare-core --example bench -- --case <c>`). CPU % is the sum for both nodes (100% = one core). RSS is the peak for both nodes.

| Case | Size | Streams | Block | Time | Throughput | CPU | Peak RSS |
|---|---|---|---|---|---|---|---|
| 1m | 1 MiB | 4 | 4 MiB | 0.06 s | 17.5 MiB/s (setup dominated) | 35% | 9 MiB |
| 100m | 100 MiB | 4 | 4 MiB | 0.10 s | 992 MiB/s (8.3 Gbit/s) | 357% | 125 MiB |
| 1g (page cache) | 1 GiB | 4 | 4 MiB | 0.39 s | **2.58 GiB/s (22.1 Gbit/s)** | 863% | 185 MiB |
| small | 5,000 files, 166 MiB | 4 | 4 MiB | 0.36 s | 466 MiB/s, ~13,900 files/s | 343% | 23 MiB |
| 1g | 1 GiB | 4 | 1 MiB | 0.55 s | 1.81 GiB/s (15.6 Gbit/s) | 541% | 53 MiB |
| 1g (disk writeback) | 1 GiB | 1 | 4 MiB | 2.50 s | 410 MiB/s | 68% | 51 MiB |
| 1g (disk writeback) | 1 GiB | 8 | 4 MiB | 2.20 s | 464 MiB/s | 226% | 358 MiB |
| 10g (disk) | 10 GiB | 4 | 4 MiB | 55.5 s | 184 MiB/s (disk-bound) | 46% | 182 MiB |
| 100g | 100 GiB | — | — | **not run** | stopped by the user during data generation: the source and destination would share the ~97 MB/s disk, about 35 min | — | — |

Notes:

- 1 MiB and 100 MiB results are dominated by fixed costs (pairing, TLS handshakes, the 5 ms poll).
- Memory is bounded by `streams × (channel depth + 2) × block_size` on each side. It does not grow with file size: the 10 GiB run peaked at 182 MiB, the same as 1 GiB.
- When the data fits in the page cache, the software stack moves well over 2 GiB/s. That is more than current USB4NET links deliver, so the link or the disk is always the bottleneck in practice.

## Reproducing

```sh
cargo run --release -p tshare-core --example bench -- --case 1g --dir /fast/disk --verify
```

For a real link, open the desktop app on both computers. Set the receiving folder in Settings (for example, `/dev/shm/recv` on Linux to exclude disk limits), set Parallel streams to 4, and transfer a large file through the Choose and Review steps. Approve the incoming transfer on the receiver. For a memory-only benchmark, select **Test speed** on the paired computer’s card. GUI timings may differ from the historical CLI wall times above.
