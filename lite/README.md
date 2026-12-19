# Pinpoint Lite

Run a collector, web API, Pinpoint React UI and hourly retention job in one Rust process with a local SQLite WAL database. The binary embeds the unchanged Pinpoint v4.0.1 React app built from `web-frontend/src/main/v3/apps/web`.

## Storage upgrade and performance

Before the first upgrade, stop the old writer and use SQLite's `.backup` command to save a restorable copy. The first open upgrades the database to schema version 3, consolidates two map indexes and adds an acceptance timestamp column. Pre-v2 files also build map facts and one-minute summaries from retained spans and chunks. This runs in a transaction before the HTTP listener starts. Allow disk space for indexes, summary data and the WAL. Older binaries refuse a version 3 file. To roll back, use a separate copy of the backup and the old binary.

New native spans use Zstd level 1 over the prost-encoded Pinpoint protobuf. Existing JSON rows, OTLP spans and separate chunks keep their format. Web reads decode mixed rows using a connection-local SQLite function. External SQLite clients can read the physical spans table, but need the decoder for the web_spans view. A schema upgrade does not shrink an existing database. Deleted pages are available for SQLite to reuse.

Server maps, service maps and node/link statistics read persisted minute totals. Partial minutes and trace filters use indexed per-span and per-call columns. A late parent, child, chunk or retention deletion refreshes the affected minutes in the write transaction. Up to four read-only connections can reuse prepared queries while SQLite serializes writes. Native streaming RPCs collect up to 64 messages, stopping after 2 ms or once buffered messages reach 512 KiB. Explicit span batches and OTLP exports retain their request boundaries.

See the [measurements and reproduction steps](parity/PERFORMANCE.md) for query speed, write overhead and memory use. See the [ARM64 load test](parity/MICRO.md) for CPU quotas, memory pressure and sustained collection.

## Build from the repository root

Use Rust 1.84.1 or newer, a C compiler for bundled SQLite, libcurl and platform TLS development libraries (on Debian install pkg-config, libcurl4-openssl-dev and libssl-dev), protoc with its standard includes, Node 22.12+ and Yarn Classic. The UI build uses the existing v3 workspace lockfile. Run it before compiling or testing Rust and again after changes to the UI or Inspector YAML definitions.

```sh
git submodule update --init grpc/grpc-idl
yarn --cwd web-frontend/src/main/v3 install --frozen-lockfile --ignore-scripts
node lite/web/build.mjs
cargo test --locked --manifest-path lite/Cargo.toml
cargo build --locked --release --manifest-path lite/Cargo.toml
./lite/target/release/pinpoint-lite
```

At runtime provide the executable, its system libraries, a CA certificate store for TLS and a writable local data directory. Run only one Lite process per database. Open http://127.0.0.1:8080. Select an application and a time range. Drag over points in the scatter chart to open the transaction list.

For a local checkout workflow with six instrumented services and automatic HTTP traffic, follow the [demo guide](demo/README.md). The demo starts its own Lite process.

| Environment | Default | Purpose |
| --- | --- | --- |
| PINPOINT_BIND | 127.0.0.1 | IP address for all six listeners |
| PINPOINT_DB | data/pinpoint.db | Dedicated SQLite file relative to the working directory |
| PINPOINT_DAYS | 7 | Event-time retention in days, 1 through 36500 |
| PINPOINT_MAP_DAYS | PINPOINT_DAYS | Keep completed minute totals for up to 36500 days, at least PINPOINT_DAYS |
| PINPOINT_PROFILE | default | micro uses two readers, 12 ingestion queue slots, a 1 MiB suggested page cache per connection and automatic WAL checkpoints every 512 pages |
| PINPOINT_SERVICE_MAP | true | Override the initial map mode. Browser preferences still apply. |
| PINPOINT_DEMO | false | The demo launcher enables real-time maps, application stats, webhooks and metric-only app discovery, and starts in Server Map mode. The default profile returns the v4.0.1 UI flags. Lite has no usage telemetry sender. |
| PINPOINT_PORT_OFFSET | 0 | Add the same nonnegative offset to all six ports, up to 55542 |
| PINPOINT_URI_FROM_SPANS | false | Fill missing URI histograms from sampled spans. The demo enables this. |
| PINPOINT_ADMIN_PASSWORD | unset | Enable web admin inventory and removal for the original admin password parameter |
| PINPOINT_LOGIN_USERS | unset | JSON map from login names to objects containing a bcrypt hash in `hash` and an optional boolean `admin` |
| PINPOINT_JWT_SECRET | unset | Required when login is enabled. Use at least 32 random bytes of secret material. |
| WEB_SECURITY_AUTH_JWT_COOKIE_SECURE | false | Mark the one-hour pinpointJwt cookie Secure when behind HTTPS |

Keep the listeners on loopback. By default the web API has no login. Login protects the web listener except public paths and the login form. The user directory edited in the UI does not grant login access. Set PINPOINT_LOGIN_USERS through a private environment and restart to change the accounts. Only logged-in administrators can use /admin/isEnable, /admin/enableAccess and /admin/disableAccess. Disabling access rejects new collector RPCs and HTTP ingest requests. Existing streams can continue. The stock admin client uses a password in the query string, so avoid URL logging. All ingest listeners remain plaintext and unauthenticated. Anyone with access to an unprotected web instance can read telemetry, request thread dumps and change users, dashboards and alarms.

Keep channel credentials out of settings, which are stored as plaintext. Payloads can include SQL, exception messages, process arguments and request attributes. Filter sensitive fields before export and restrict access to the data directory. SQLite reuses space freed by retention. Agent and method metadata and service names persist independently of telemetry expiration.

For example, set `PINPOINT_DAYS=1 PINPOINT_MAP_DAYS=7 PINPOINT_PROFILE=micro` to keep a day of detail and seven days of map summaries. Hourly cleanup freezes complete minutes by collector time before deleting expired detail. Frozen summaries no longer change when late packets arrive. They cannot restore individual traces, scatter points or partial-minute detail. Increasing retention later cannot reconstruct previously deleted data. Leave the retention settings equal for the original raw-data policy.

## Notifications

The monitor checks due rules every ten seconds. Rules and notification history work locally without a provider. Outbound delivery is disabled by default. A blocked delivery is recorded as failed. To enable delivery set `PINPOINT_NOTIFICATION_TARGETS` to a JSON object containing only the transports you use. For example

```json
{
  "webhooks": ["https://notify.example.org/pinpoint"],
  "sms": "https://relay.example.org/sms",
  "smtp": {"host":"mail.example.org","port":587,"from":"alerts@example.org","username":"alerts"}
}
```

Webhooks require an exact URL match and support DEFAULT and SLACK payloads. The SMS gateway accepts JSON POST with recipients, title, body and the combined SMS content. An email gateway URL under `email` can replace `smtp` with recipients, title and body. HTTP transports require HTTPS except on literal loopback addresses. Redirects and proxies are disabled. SMTP uses TLS on port 465 and STARTTLS on other ports except unauthenticated 127.0.0.1. Set `PINPOINT_SMTP_PASSWORD` when using a username. Use a trusted gateway that restricts recipients. Anyone with UI access can edit group membership.

SQLite queues deliveries with the history update. Temporary failures retry after 1, 5, 15 and 60 minutes. A restart resumes pending deliveries. A crash after the provider accepts a message but before the database commits may duplicate a delivery. Group addresses are resolved at dispatch time.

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

### Host data and logs

The HTTP ingest port also accepts Telegraf JSON batches at /telegraf with a hostGroupName header and OTLP metric exports at /opentelemetry. Telegraf records use epoch seconds, a tags.host value and numeric fields. Query host groups and measurements through /api/systemMetric/hostGroup.

For OTLP logs use service.name, host.name and log.file.name or log.file.path. On the web port, GET /log/hostGroups lists services and GET /log/hostGroups/{group} lists hosts and files. Subscribe to GET /log/hostGroups/{group}/tail for new tail-batch events. The stream accepts hostNames and fileNames filters. Read earlier entries with /api/logs.

## Pinpoint Web API compatibility

The compatibility target is the unmodified v4.0.1 React client. The route test checks all 69 unique paths declared under LOCAL_API_PATH in EndPoints.ts. It checks registration only. The integration tests exercise selected requests, persistence, rule evaluation and live gRPC commands. See the [controller and RPC inventory](parity/INVENTORY.md), [live replay](parity/README.md) and [per-request results](parity/RESULTS.md) for coverage and remaining differences.

| Screen | SQLite and collector behavior |
| --- | --- |
| Server Map and Service Map | Application discovery, caller and callee links, filtered traces, node and link histograms, Apdex, heatmap and scatter selection |
| Transactions | Metadata, call tree, flame graph, trace maps and linked trace requests, SQL and MongoDB parameter display, method and line metadata, exception records, visible annotation keys and SQL ID/UID lookup |
| Inspector | Agent registration, status timeline, runtime information, application and agent charts, live counts and thread dumps when supported by the agent |
| URL Statistic | Native URI histograms. The demo derives missing URL statistics from sampled spans and can undercount unsampled requests |
| Error Analysis | Grouping, charts and trace lookup from failed spans and associated native exception records |
| OpenTelemetry Metric | Dotted metric names, field and tag groups, aligned AVG/SUM/MIN/MAX/LATEST charts, histogram and summary fields, saved dashboards by service and application |
| Infrastructure | Host groups from service names, hosts from registered agents, CPU, heap, thread and descriptor charts from native stats |
| Administration and Configuration | Users, groups, memberships, services, installation information, agent and application removal, webhooks, channels, templates, alarm rules, state and history |

In Configuration → Experimental, Service Map switches the original UI between the two map modes. Browser preferences can override the server default. Without a pServiceName header, applications sharing a name and type are grouped across services. Removing an application hides its index entry until new traffic arrives. It preserves historical telemetry.

### Comparing against Pinpoint v4.0.1

After the UI build, set JAVA_HOME for Maven (JDK 21), JAVA_8_HOME, JAVA_11_HOME and JAVA_17_HOME. From the repository root run `lite/parity/run.sh`. It runs selected upstream tests, then uses the Maven test classpaths to run the Java reference and the otherwise ignored Rust comparison. Reuse the compiled classes with `python3 lite/parity/check.py` when only Lite changes.

- Compare HTTP status and successful JSON for SQL binding, Mongo binding and user creation, plus the rejection status for an invalid user. The reference runs Spring MVC on loopback with a mock user service.
- Compare histogram boundaries, Apdex, URI statistics, Inspector time slots, TPS, agent events and status segments. Feed the Java protobuf span and chunk to Rust in reverse order and compare the start time, parent link and viewer events against Java with matching record inputs.
- Compare default SMS text and default and custom webhook content after normalizing the firing time. Rust delivery tests use local SMTP and HTTP listeners.

### Differences to consider

- The live comparison covers selected inputs on isolated Java services including HBase and Pinot. The fast Java test suite runs separately. Map queries cover two days and links depend on recorded parent spans. Uninstrumented calls and unknown service type labels can be missing. Native scatter uses collector arrival time, with span start time for OTLP and older data. Incomplete traces, plugin-specific annotations and exception formatting may differ.
- SQLite retains registration and stream events. A collector restart records interrupted streams at detection time. History before the schema upgrade cannot be reconstructed. Agent freshness uses a 90-second timeout when no terminal event exists. Host metrics depend on exported data. Distributed rollups and all metric combinations have not been compared.
- Unsupported alarm conditions can produce CHECK_FAILED. SMTP renders escaped HTML text. The Java branded mail template and carrier-specific SMS integrations are outside these tests.
- Trace details may include request parameters, headers, cookies and SQL bindings. Do not expose an unauthenticated UI. The settings and metadata tables persist beyond telemetry expiration. Protect the SQLite file and its WAL. Keep the listeners on loopback.

## Additional Lite queries and storage

List requests return up to 100 recent results. Common filters are service, from (inclusive) and to (exclusive) in Unix milliseconds.

- GET /api/traces supports q for an operation substring or exact trace ID and error=true for failed traces. A matching span selects the whole trace.
- GET /api/traces/{id} returns spans, native chunks, late-bound method names and related logs. URL-encode the native agentId^startTime^sequence ID. OTLP IDs use lowercase hex.
- GET /api/metrics supports name or substring q. Native stats and histogram buckets are available in the payload.
- GET /api/metrics/minutes requires service and name. It summarizes numeric OTLP samples per minute and label list using min, max, average and count. Cumulative counters are raw samples.
- GET /api/logs supports a body substring q, minimum numeric severity and trace_id.

The ingestion worker drains queued requests into one SQLite transaction. Savepoints isolate malformed requests. Positive acknowledgements follow commit and map projection. The first span per trace ID and span ID wins. Repeated identical chunks with the same key time are ignored. Logs and metric samples are append-only and retries may duplicate them. The default profile queues up to 24 ingestion requests and admits four concurrent reads. Ingestion queue admission and read slots have two-second timeouts. The queue is in memory and clients should handle transient failures. Saturation returns HTTP 503 or gRPC UNAVAILABLE. Keep exports below 4 MiB decompressed and narrow queries that exceed the 16 MiB result budget.
