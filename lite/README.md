# Pinpoint Lite

Run a collector, web API, Pinpoint React UI and hourly retention job in one Rust process with a local SQLite WAL database. The binary embeds the unchanged Pinpoint v4.0.1 React app built from `web-frontend/src/main/v3/apps/web`.

## Build from the repository root

Use Rust 1.84.1 or newer, a C compiler for bundled SQLite, protoc with its standard includes, Node 22.12+ and Yarn Classic. The UI build uses the existing v3 workspace lockfile. Run it before compiling or testing Rust and again after changes to the UI or Inspector YAML definitions.

```sh
git submodule update --init grpc/grpc-idl
yarn --cwd web-frontend/src/main/v3 install --frozen-lockfile --ignore-scripts
node lite/web/build.mjs
cargo test --locked --manifest-path lite/Cargo.toml
cargo build --locked --release --manifest-path lite/Cargo.toml
./lite/target/release/pinpoint-lite
```

Only the resulting executable and a writable local data directory are needed at runtime. Open http://127.0.0.1:8080. Select an application and a time range. Drag over points in the scatter chart to open the transaction list.

For a local checkout workflow with six instrumented services and automatic HTTP traffic, follow the [demo guide](demo/README.md). The demo starts its own Lite process.

| Environment | Default | Purpose |
| --- | --- | --- |
| PINPOINT_BIND | 127.0.0.1 | IP address for all six listeners |
| PINPOINT_DB | data/pinpoint.db | Dedicated SQLite file relative to the working directory |
| PINPOINT_DAYS | 7 | Event-time retention in days, 1 through 36500 |
| PINPOINT_SERVICE_MAP | false | Set to true to default to Service Map in place of Server Map |
| PINPOINT_ADMIN_PASSWORD | unset | Enables the two admin deletion endpoints when set to a non-empty password |

Use trusted local clients. All listeners are plaintext and unauthenticated. Anyone with access can read or submit telemetry, request thread dumps and change user, dashboard and alarm settings. Only admin deletions check the password. The stock client sends this password in a query string, so avoid URL logging. Keep channel credentials out of settings, which are stored as plaintext. Payloads can include SQL, exception messages, process arguments and request attributes. Filter sensitive fields before export and restrict access to the data directory. SQLite reuses space freed by retention. Agent and method metadata and service names persist independently of telemetry expiration.

## Ingest

| Port | Protocol |
| --- | --- |
| 9991 | Pinpoint gRPC agent registration, ping, profiler commands and metadata |
| 9992 | Native stat stream including URI stats |
| 9993 | Native span batches and streams, including chunks |
| 4317 | OTLP gRPC traces, metrics and logs |
| 4318 | OTLP HTTP POST to /v1/traces, /v1/metrics and /v1/logs with application/json or application/x-protobuf |
| 8080 | React, HTTP API and active-thread WebSocket |

Use a service and application name with Java 4.0.1, Go 2.0 or Node.js 2.0 and point their collector host at 127.0.0.1. Services register automatically. For OTLP the service uses the pinpoint.serviceName resource attribute with service.name as fallback.

Send a sample on macOS or Linux from another terminal.

```sh
now=$(date +%s)
curl -fsS http://127.0.0.1:4318/v1/traces -H 'Content-Type: application/json' -d @- <<EOF
{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"demo"}}]},"scopeSpans":[{"spans":[{"name":"GET /cart","traceId":"0000000000000000000000${now}","spanId":"0000000000000001","startTimeUnixNano":"${now}000000000","endTimeUnixNano":"${now}012000000"}]}]}]}
EOF
curl -fsS 'http://127.0.0.1:8080/api/traces?service=demo'
```

## Pinpoint Web API compatibility

The compatibility target is the unmodified v4.0.1 React client. The route test checks all 69 unique paths declared under LOCAL_API_PATH in EndPoints.ts. It checks registration only. The integration tests exercise selected requests, persistence, rule evaluation and live gRPC commands. The wider Java API and exact response equivalence remain unverified.

| Screen | SQLite and collector behavior |
| --- | --- |
| Server Map and Service Map | Application discovery, caller and callee links, filtered traces, node and link histograms, Apdex, heatmap and scatter selection |
| Transactions | Metadata, call tree, flame graph, trace maps and linked trace requests, SQL and MongoDB parameter display |
| Inspector | Agent registration, status timeline, runtime information, application and agent charts, live counts and thread dumps when supported by the agent |
| URL Statistic | Native URI histograms when available. Falls back to sampled spans for missing or unclassified URIs |
| Error Analysis | Grouping, charts and trace lookup from failed spans and associated native exception records |
| OpenTelemetry Metric | Metric and label discovery, time series, saved dashboards by service and application |
| Infrastructure | Host groups from service names, hosts from registered agents, CPU, heap, thread and descriptor charts from native stats |
| Administration and Configuration | Users, groups, memberships, services, installation information, agent and application removal, webhooks, channels, templates, alarm rules, state and history |

In Configuration → Experimental, Service Map switches the original UI between the two map modes. Browser preferences can override the server default. Without a pServiceName header, applications sharing a name and type are grouped across services. Removing an application hides its index entry until new traffic arrives. It preserves historical telemetry.

### Differences to consider

- Map queries cover up to two days. Links use recorded parent spans and omit uninstrumented external calls. Native scatter uses collector arrival time, with span start time for OTLP and older data. Asynchronous event timing and linked call trees are approximate. Only known service type codes have labels.
- Agent state uses the latest registration, ping, span or stat with a 90-second timeout. Event history is inferred from sessions. Chart sampling, aggregation and infrastructure coverage differ from running the Java analytics modules and a separate host collector.
- The alarm monitor checks due rules every ten seconds. It records local transitions and history. Channel configuration is persistent. There is no outbound SMS, email or webhook delivery. Unsupported conditions can produce CHECK_FAILED.
- The settings and metadata tables persist beyond telemetry expiration. Protect the SQLite file and its WAL. Keep the listeners on loopback.

## Additional Lite queries and storage

List requests return up to 100 recent results. Common filters are service, from (inclusive) and to (exclusive) in Unix milliseconds.

- GET /api/traces supports q for an operation substring or exact trace ID and error=true for failed traces. A matching span selects the whole trace.
- GET /api/traces/{id} returns spans, native chunks, late-bound method names and related logs. URL-encode the native agentId^startTime^sequence ID. OTLP IDs use lowercase hex.
- GET /api/metrics supports name or substring q. Native stats and histogram buckets are available in the payload.
- GET /api/metrics/minutes requires service and name. It summarizes numeric OTLP samples per minute and label list using min, max, average and count. Cumulative counters are raw samples.
- GET /api/logs supports a body substring q, minimum numeric severity and trace_id.

A transaction commits each unary export or stream message. The first span per trace ID and span ID wins. Repeated identical chunks with the same key time are ignored. Logs and metric samples are append-only and retries may duplicate them. Eight outstanding writes and three reads are admitted per process. Reads wait up to two seconds for a slot. Saturation returns HTTP 503 or gRPC UNAVAILABLE. Keep exports below 4 MiB decompressed and narrow queries that exceed the 16 MiB result budget.
