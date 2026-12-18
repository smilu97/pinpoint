# Server map and SQLite benchmark

Measured on 2026-12-18 on an Apple M2 Pro with 32 GiB of memory. The baseline is Rust release fde2b260c8. Lite is the release build with schema version 2. Java 4.0.1 ran on JDK 17 with separate Web and Collector JVMs, a local HBase MiniCluster, MySQL, Redis and Kafka. The benchmark exercises HBase-backed reads. It does not measure Pinot queries, replication or failover.

## Query latency

The same native fixture was sent to loopback installations. The server map covered 5,000 traces, 250 failed requests, one synthetic caller and one database destination. All 5,000 database events included an exception. Each read covered a five-minute window or a specific trace. The scatter limit was 100. Java returned 102 dots and each Rust version returned 100. The benchmark checks map counts, sample trace depth, agent count and a nonempty truncated scatter result. It is not an exact response comparison.

Times below are client milliseconds, median / p95. Each API received 30 warmup calls and 100 measured calls with a persistent HTTP connection per backend. Server order was randomized. Timings include reading the response bytes and exclude parsing JSON.

| API | Java | Baseline | Lite |
|---|---:|---:|---:|
| Server map | 2.380 / 3.560 | 78.430 / 81.430 | 0.317 / 0.404 |
| Scatter | 1.957 / 2.856 | 1.337 / 1.536 | 0.305 / 0.370 |
| Transaction trace | 1.775 / 2.450 | 0.529 / 0.689 | 0.399 / 0.489 |
| Agents | 0.579 / 1.080 | 0.445 / 0.558 | 0.287 / 0.356 |

## Mixed reads

Four closed-loop clients cycled through the four APIs equally. Each server ran separately. The fixed-count test finishes very quickly on Lite, so we repeated the workload for 15 seconds per backend.

| Backend | 1,600 calls, req/s | p95 ms | 15 s, calls | 15 s, req/s | p95 ms |
|---|---:|---:|---:|---:|---:|
| Java | 1,996.6 | 4.005 | 36,852 | 2,456.1 | 3.298 |
| Baseline | 86.3 | 148.053 | 1,304 | 86.5 | 146.441 |
| Lite | 13,424.6 | 0.409 | 208,860 | 13,921.1 | 0.386 |

After the timed run, process RSS samples were 32.0 MiB for Lite, 27.3 MiB for baseline, 534.4 MiB for Java Web, 474.8 MiB for Java Collector and 779.6 MiB for the MiniCluster JVM. These are individual samples, not peak memory or whole-system costs. The JVMs used ActiveProcessorCount=3, with 800 MiB heap limits each for Web and Collector and 1,200 MiB for the MiniCluster. CPU and I/O were shared with other local processes.

## Ingestion tradeoff

The median of three further runs measured time until gRPC acknowledgment for 5,000 messages per backend, excluding connection setup, initial registration and metadata. Each run used a new application. The three backends received the same data concurrently, so the client and host can affect timing. We verified map totals separately after buffers drained. Acknowledgment does not establish identical durability or time to visibility.

| Input | Java | Baseline | Lite |
|---|---:|---:|---:|
| One SendSpan stream | 1.583 s | 1.604 s | 1.226 s |
| 50 SendSpanBatch requests of 100 | 1.224 s | 0.296 s | 0.834 s |

Streaming amortizes the commit cost across packets. Already batched writes pay additional work for map projections, indexes and aggregation. The actual overhead depends on the number of outbound calls, ordering and cardinality. Late dependencies may require rebuilding an affected minute.

## Migration and boundaries

A demo snapshot contained 28,298 spans and 4,918 chunks. The main database grew from 168 to 200 MiB after migration. Across six applications we compared server map, histogram statistics, scatter and heatmap for four ranges (19,987 ms, 5 min, 3,600,001 ms and 200 min), plus service maps for the shorter two. All 108 parsed responses matched after excluding currentServerTime. The old and new databases were separate copies of the same snapshot.

On that snapshot, the OrdersGo server map medians for partial windows were 2.180 vs 0.420 ms (19,987 ms), 24.003 vs 0.712 ms (5 min) and 95.355 vs 0.952 ms (20 min), baseline then Lite. These timings used five warmups and 30 measured queries per window. The five-minute synthetic workload benefits from a very small number of aggregate groups. Large application graphs, cold caches, continued ingestion and long retention can change the results. This run does not establish production capacity or performance on t4g.micro.

## Reproduction

Use the [disposable lab](README.md#live-replay) with Java HTTP on 18080 and native ports 19991–19993. Keep the Java metric Kafka broker available. Build both Rust versions with the same web assets and cargo build --release --locked. Run the baseline with PINPOINT_PORT_OFFSET=20000 and Lite with PINPOINT_PORT_OFFSET=30000, each with its own empty PINPOINT_DB. Keep optional login, notifications, and demo mode off. Use Python with grpcio, grpcio-tools and the generated v1 protobuf modules in PYTHONPATH.

```sh
python3 lite/parity/feed.py --benchmark > "$work/bench.json"
# Allow the Java asynchronous writes to drain before validating the map.
sleep 10
python3 lite/parity/bench.py "$work/bench.json"
python3 lite/parity/bench.py "$work/bench.json" --seconds 15
```

For ingestion trials run feed.py with --stream or --benchmark. The diagnostic output identifies servers by port offset (10000 Java, 20000 baseline, 30000 Lite). Use a fresh output filename each time and retain the original benchmark fixture to repeat reads.
