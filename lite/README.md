# Pinpoint Lite

Run a collector, read API, React explorer and hourly retention job in one Rust process with a local SQLite WAL database. The explorer uses the Pinpoint v4.0.1 CallTreeCore component. The other upstream applications remain available as separate builds.

## Build from the repository root

Use Rust 1.84.1 or newer, a C compiler for bundled SQLite, protoc with its standard includes, Node 22.12+ and Yarn Classic. The UI build uses the existing v3 workspace lockfile. Run it before compiling or testing Rust and again after UI edits.

```sh
git submodule update --init grpc/grpc-idl
yarn --cwd web-frontend/src/main/v3 install --frozen-lockfile --ignore-scripts
node lite/web/build.mjs
cargo test --locked --manifest-path lite/Cargo.toml
cargo build --locked --release --manifest-path lite/Cargo.toml
./lite/target/release/pinpoint-lite
```

Only the resulting executable and a writable local data directory are needed at runtime. Open http://127.0.0.1:8080. Lists refresh every three seconds while Live is checked.

For a local checkout workflow with six instrumented services and automatic HTTP traffic, follow the [demo guide](demo/README.md). The demo starts its own Lite process.

| Environment | Default | Purpose |
| --- | --- | --- |
| PINPOINT_BIND | 127.0.0.1 | IP address for all six listeners |
| PINPOINT_DB | data/pinpoint.db | Dedicated SQLite file relative to the working directory |
| PINPOINT_DAYS | 7 | Event-time retention in days, 1 through 36500 |

Use trusted local clients. All listeners are plaintext and unauthenticated. Anyone with access can read telemetry or submit data. Payloads can include SQL, exception messages, process arguments and request attributes. Filter sensitive fields before export and restrict access to the data directory. SQLite reuses space freed by retention. Agent and method metadata and service names persist independently of telemetry expiration.

## Ingest

| Port | Protocol |
| --- | --- |
| 9991 | Pinpoint gRPC agent registration, ping, command handshake and metadata |
| 9992 | Native stat stream including URI stats |
| 9993 | Native span batches and streams, including chunks |
| 4317 | OTLP gRPC traces, metrics and logs |
| 4318 | OTLP HTTP POST to /v1/traces, /v1/metrics and /v1/logs with application/json or application/x-protobuf |
| 8080 | Explorer and read API |

Use a service and application name with Java 4.0.1, Go 2.0 or Node.js 2.0 and point their collector host at 127.0.0.1. Services register automatically. For OTLP the service uses the pinpoint.serviceName resource attribute with service.name as fallback.

Send a sample on macOS or Linux from another terminal.

```sh
now=$(date +%s)
curl -fsS http://127.0.0.1:4318/v1/traces -H 'Content-Type: application/json' -d @- <<EOF
{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"demo"}}]},"scopeSpans":[{"spans":[{"name":"GET /cart","traceId":"0000000000000000000000${now}","spanId":"0000000000000001","startTimeUnixNano":"${now}000000000","endTimeUnixNano":"${now}012000000"}]}]}]}
EOF
curl -fsS 'http://127.0.0.1:8080/api/traces?service=demo'
```

## Queries and storage

List requests return up to 100 recent results. Common filters are service, from (inclusive) and to (exclusive) in Unix milliseconds.

- GET /api/traces supports q for an operation substring or exact trace ID and error=true for failed traces. A matching span selects the whole trace.
- GET /api/traces/{id} returns spans, native chunks, late-bound method names and related logs. URL-encode the native agentId^startTime^sequence ID. OTLP IDs use lowercase hex.
- GET /api/metrics supports name or substring q. Native stats and histogram buckets are available in the payload.
- GET /api/metrics/minutes requires service and name. It summarizes numeric OTLP samples per minute and label list using min, max, average and count. Cumulative counters are raw samples.
- GET /api/logs supports a body substring q, minimum numeric severity and trace_id.

A transaction commits each unary export or stream message. The first span per trace ID and span ID wins. Repeated identical chunks with the same key time are ignored. Logs and metric samples are append-only and retries may duplicate them. Eight outstanding writes and three reads are admitted per process. Saturation returns HTTP 503 or gRPC UNAVAILABLE. Keep exports below 4 MiB decompressed and narrow queries that exceed the 16 MiB result budget.

This first SQLite implementation covers transaction search, a basic span and method tree, metric samples and log inspection. Full upstream Web API compatibility, cross-thread async stitching, remote profiler commands, alarms, user management and historical imports are outside this build.
