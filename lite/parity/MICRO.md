# Pinpoint Lite on local ARM64 CPU and memory budgets

Tested on 2026-12-19 with release d1f258b7f7, Rust 1.95, Ubuntu 24.04 ARM64, Apple M2 Pro and Docker 29.5.2. The Linux VM had four CPUs and 5.77 GiB. Each container had one Lite process, SQLite on a fresh Docker volume and zero swap. The three profiles ran concurrently on the same two logical CPUs (0 and 1), with separate cgroup v2 quotas. Shared CPU and storage contention can affect comparisons.

| Profile | CPU time per 100 ms | Memory |
|---|---:|---:|
| Burst | 200 ms | 1 GiB |
| Base | 20 ms | 1 GiB |
| Low | 20 ms | 768 MiB |

These are fixed limits. They approximate two vCPUs at full speed or at 10% each, with an optional 256 MiB reserve. They do not emulate CPU credit accounting, Graviton2 instruction throughput, a dedicated guest OS, EBS latency or throughput. No EC2 or Java deployment was benchmarked here.

## Schema 3 rerun on 2026-12-19

The [new measurements](micro-v3.csv) use the same ARM64 host, CPU quotas, memory caps, image bases, six-service source, rate steps and HTTP driver as the [original measurements](micro.csv). The new runs set PINPOINT_PROFILE=micro in all three containers. Both runs kept the seven-day default for detail and map data and used fresh volumes. Run the current script for schema 3. For the previous version use commit 173d77ad13.

The new writer waits for queue capacity and commits queued exports together. Native spans use Zstd-compressed protobuf, and one index now enforces owner uniqueness and supports owner lookups. These are combined changes. One run per profile cannot separate the effect of each change or establish a sustained maximum. Each phase passed SQLite quick_check on all three volumes and recorded no OOM kill or restart.

### One hour at 50 spans/s

Each target stored all 180,000 controlled spans plus all relayed demo spans (9,401 Burst, 9,404 Base and 9,401 Low). There were no retries. All 14,400 HTTP reads per target passed response validation. Base previously rejected ten spans.

| Profile | ACK p95 ms | ACK p99 ms | Map p95 ms | CPU % of a core | Throttled s | Peak MiB | End RSS MiB | Growth MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Burst | 27.3 → 21.17 | 36.41 → 28.37 | 44.74 → 42.71 | 7.6 → 7.5 | 0.0 → 0.0 | 844.9 → 233.3 | 39.6 → 30.1 | 987.5 → 203.0 |
| Base | 32.07 → 28.17 | 85.19 → 97.28 | 51.79 → 64.28 | 7.1 → 6.5 | 86.2 → 130.8 | 769.5 → 234.2 | 42.3 → 29.8 | 987.1 → 204.3 |
| Low | 32.17 → 20.53 | 69.37 → 51.9 | 48.31 → 109.03 | 7.8 → 6.3 | 76.0 → 123.7 | 768.0 → 230.7 | 47.4 → 28.3 | 988.2 → 202.3 |

The arrows show previous → current. Disk growth fell by about 79%. At 202.3–204.3 MiB/hour the seven-day projection is 33.2–33.5 GiB, excluding headroom, backups and the OS. This extrapolation includes the initial WAL. Neither run exercised a seven-day purge. Tests with old rows cover keeping map summaries longer than raw spans.

Map p95 increased under both 0.2 CPU quotas, most noticeably on Low. Average CPU fell while throttled time rose. Base ACK p99 also rose. The other three HTTP p95s improved on each profile. The accept_* fields in both CSVs use different clocks for span creation and collection. VM clock skew produced negative differences in this run. Use same-client monotonic ACK and scheduled ACK measurements for latency comparisons. The accept_count field remains the stored owner count.

### One-minute steps

Each row shows the previous and current results. ACK p95 is measured per batch. At 1,000 spans/s the previous run rejected 2,000 spans on Base and 1,100 on Low. The rerun persisted all 60,000 per profile, with higher ACK p95 on Low and Burst. The new queue can still time out under prolonged overload.

| Profile | Target spans/s | Stored | ACK p95 ms | Disk growth MiB |
|---|---:|---:|---:|---:|
| Burst | 10 | 600 → 600 | 20.92 → 13.99 | 7.8 → 2.9 |
| Burst | 50 | 3000 → 3000 | 20.88 → 18.59 | 16.4 → 3.3 |
| Burst | 100 | 6000 → 6000 | 24.4 → 16.61 | 31.5 → 6.4 |
| Burst | 500 | 30000 → 30000 | 43.81 → 24.12 | 156.8 → 31.6 |
| Burst | 1000 | 60000 → 60000 | 53.49 → 60.67 | 314.5 → 63.8 |
| Base | 10 | 600 → 600 | 18.72 → 13.26 | 7.8 → 2.9 |
| Base | 50 | 3000 → 3000 | 15.17 → 17.8 | 16.4 → 3.3 |
| Base | 100 | 6000 → 6000 | 24.69 → 21.27 | 32.0 → 6.5 |
| Base | 500 | 30000 → 30000 | 197.79 → 110.75 | 157.0 → 31.2 |
| Base | 1000 | 58000 → 60000 | 651.41 → 571.69 | 306.8 → 65.1 |
| Low | 10 | 600 → 600 | 20.57 → 10.88 | 7.8 → 2.9 |
| Low | 50 | 3000 → 3000 | 21.56 → 18.51 | 16.4 → 3.3 |
| Low | 100 | 6000 → 6000 | 30.63 → 16.22 | 31.4 → 6.3 |
| Low | 500 | 30000 → 30000 | 190.7 → 191.86 | 158.1 → 31.5 |
| Low | 1000 | 58900 → 60000 | 562.91 → 688.3 | 309.1 → 64.0 |

## Reproduce

Build the React assets per [Lite setup](../README.md), start the [six-service demo](../demo/README.md) on the host and let it generate a few traces. Run `bash lite/parity/micro.sh` at the repository root with uv, Docker BuildKit, ARM64 Linux and cgroup v2. Reserve loopback ports 18080, 28080, 38080 and 19991–19993, 29991–29993, 39991–39993. The script reports its temporary results directory and removes its containers and anonymous volumes after use. The script returns a nonzero exit status on a stored count mismatch, including expected overload losses. Both phases still run. The measurements used a manually staged build with the same sources, base images and packages. The Dockerfile packages those steps for reruns.

* The host offers ten native gRPC SendSpanBatch calls per second per target. Each span has a distinct transaction, a database event, an HTTP annotation and a 5% error rate across the workload. Up to eight concurrent send workers are available. Jobs scheduled over 950 ms late may be skipped. The driver waits for outstanding batches at minute boundaries and does not retry. Each rate has its own application on the same volume within a sweep.
* The host also reads newly collected spans from the running demo database in read-only mode about every two seconds. It converts the Rust JSON payloads back to native protobuf and sends each to the isolated collector. The six real agents still connect to the original demo. The relay excludes separate chunks, metadata and command channels. Polling boundaries can change counts slightly between targets. A synthetic CPU stat travels over gRPC each cycle.
* Four persistent HTTP clients each request once per second. Server map and scatter (limit 100) cover the preceding five minutes of the controlled application. The other two fetch the latest acknowledged trace and the agent list. Timings include reading the body. Validation checks HTTP 200 and nonempty results. No browser rendering is included.
* JSON timing arrays are count, p50, p95, p99 and maximum in milliseconds (nearest rank). ACK measures successful RPCs, scheduled ACK includes dispatch delay, and accept measures stored collector time minus client span creation time across host and VM clocks. Accept excludes commit time. Actual rows are checked after load. CPU is cgroup usage divided by elapsed time with 100% equal to one core. Throttled time is cumulative kernel accounting. Peak cgroup memory includes cache and is cumulative across the sweep. RSS is a point sample. Disk growth includes DB, WAL and SHM. Inspection adds small overhead.

## Original one-minute steps

ACK shows p50/p95/p99 in ms per batch. Map shows p95 in ms. Stored counts exclude demo traffic. The [measurements](micro.csv) include all API percentiles, delayed dispatch, CPU throttling, memory, disk and gRPC errors. One batch holds target rate divided by ten spans.

| Profile | Spans/s | Stored | ACK | Map | CPU % | Throttled s | Peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| burst | 10 | 600 | 9.0/20.9/26.3 | 21.1 | 3.5 | 0.0 | 18.8 |
| burst | 50 | 3000 | 9.9/20.9/30.6 | 17.9 | 5.3 | 0.0 | 37.8 |
| burst | 100 | 6000 | 11.1/24.4/32.7 | 23.4 | 6.6 | 0.0 | 74.2 |
| burst | 500 | 30000 | 20.6/43.8/57.3 | 23.5 | 14.0 | 0.0 | 248.9 |
| burst | 1000 | 60000 | 11.1/53.5/102.9 | 7.8 | 15.8 | 0.0 | 577.4 |
| base | 10 | 600 | 7.8/18.7/24.6 | 19.0 | 3.5 | 0.0 | 18.8 |
| base | 50 | 3000 | 7.7/15.2/31.1 | 10.4 | 4.6 | 0.4 | 37.6 |
| base | 100 | 6000 | 11.1/24.7/35.9 | 20.7 | 6.3 | 0.9 | 75.3 |
| base | 500 | 30000 | 25.0/197.8/291.6 | 32.7 | 13.8 | 12.0 | 256.0 |
| base | 1000 | 58000 | 22.4/651.4/1190.7 | 897.3 | 14.5 | 27.3 | 581.0 |
| low | 10 | 600 | 9.1/20.6/28.6 | 22.4 | 3.5 | 0.0 | 18.7 |
| low | 50 | 3000 | 10.0/21.6/38.1 | 20.0 | 5.2 | 0.2 | 37.9 |
| low | 100 | 6000 | 12.8/30.6/87.6 | 30.9 | 6.7 | 1.1 | 74.8 |
| low | 500 | 30000 | 20.8/190.7/259.2 | 52.8 | 12.6 | 9.2 | 255.7 |
| low | 1000 | 58900 | 42.7/562.9/744.6 | 48.2 | 15.0 | 26.2 | 552.5 |

At 1,000 spans/s, Base rejected 20 batches (3.33%) and Low rejected 11 (1.83%) with UNAVAILABLE. Logs reported “no permits available” on the collector, matching the eight-slot pending operation limit in db.rs. There were also two notification outbox permit errors on Base. The generator made no retries. Across the sweep, direct SQLite counts matched acknowledged spans by application, including 768 / 780 / 779 relayed spans on Burst / Base / Low. All three passed SQLite quick_check and had zero OOM kills or restarts. The single runs do not establish a ranking between the two 0.2 CPU profiles. An observed short-term peak does not establish a sustainable rate.

## Original one hour at 50 spans/s

Each fresh volume also received 9,430 demo spans (1,640 per service except PaymentKt at 1,230). All 14,400 reads per target returned valid nonempty responses. Stored counts below exclude the demo. Each container ran for 3,600 seconds without OOM or restart. All three SQLite databases passed quick_check. Counts from the spans table agreed with the collector ACK totals and map facts.

| Profile | Stored / offered | ACK p50/p95/p99 ms | Accept p95 ms | Map p95 ms | CPU % | Throttled s | Peak MiB | End RSS MiB | Growth MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Burst | 180000/180000 | 12.5/27.3/36.4 | 33 | 44.7 | 7.6 | 0 | 844.9 | 39.6 | 987.5 |
| Base | 179990/180000 | 11.9/32.1/85.2 | 35 | 51.8 | 7.1 | 86.2 | 769.5 | 42.3 | 987.1 |
| Low | 180000/180000 | 14.3/32.2/69.4 | 36 | 48.3 | 7.8 | 76.0 | 768.0 | 47.4 | 988.2 |

Base rejected two five-span batches around minute 10 with the same permit error. The count check accordingly exited nonzero. This was a 0.0056% shortfall against offered load. It rules out claiming lossless operation even at 50 spans/s. Average CPU hides stalls. Test bounded retries with a real agent before relying on this profile.

The Low cgroup reached its limit and reclaimed cached pages without killing the process. At 56 minutes it held about 699 MiB of file cache and 32 MiB of anonymous memory. Five-minute samples showed process RSS around 30 MiB at minute 5 and 38–46 MiB at minute 55 across the three profiles.

At this mix, 987–988 MiB/hour times 168 hours gives roughly 162 GiB for seven days. This is a linear projection from a fresh database including WAL growth, before disk headroom, backups or OS space. Larger payloads, retention cleanup, index growth and actual traffic patterns can change the result. No seven-day retention cycle was tested.
