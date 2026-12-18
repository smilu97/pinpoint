# Checking Lite against Pinpoint 4.0.1

The [source inventory](INVENTORY.md) links controller declarations and agent RPCs to Rust handlers. The [live report](RESULTS.md) compares responses from two running stacks. All 69 paths from the React endpoint constants occur in the report. Some are negative tests. The suite does not cover every combination of parameters, authorization, agent version and data.

## Responsibilities

| Java modules and work | Lite owner | Scope and evidence |
| --- | --- | --- |
| collector, collector-starter, grpc, agent-statistics | [native.rs](../src/native.rs), [main.rs](../src/main.rs), [collector.rs](../src/collector.rs) | Span, chunk, stat, registration, metadata and ping streams. Socket diagnostics cover active sockets and ports. JVM transport counters and distributed collector monitoring are absent. |
| applicationmap, web, web-starter | [pinpoint.rs](../src/web/pinpoint.rs), [maps](../src/web/pinpoint/maps.rs), [histograms](../src/web/pinpoint/histograms.rs), [transactions](../src/web/pinpoint/transaction.rs) | Map, histogram, heatmap, scatter, metadata, trace, call tree, flame graph and link queries. Agent plugin annotations and more complex asynchronous graphs need additional fixtures. |
| inspector-module, uristat, exceptiontrace, metric-module | [inspector](../src/web/pinpoint/inspector.rs), [analytics](../src/web/pinpoint/analytics.rs), [metrics](../src/web/pinpoint/metrics.rs) | Local time series, agent history, URI histograms, error groups and host charts. The native replay includes heap, CPU and TPS. It does not generate every metric or exception type. |
| otlptrace, otlplog, otlpmetric, log | [otlp.rs](../src/otlp.rs), [logs](../src/web/logs.rs), [metrics](../src/web/pinpoint/metrics.rs) | OTLP gRPC and HTTP, Telegraf, dashboard definitions and SSE tailing. Tested locally. Java log broker replay, arbitrary metric aggregation and external link indexes are not certified. |
| realtime, channel, redis | [commands](../src/native/commands.rs), [realtime](../src/web/pinpoint/realtime.rs) | Local agent registry, echo, dumps and active-thread WebSocket. Echo and both empty dump variants were replayed. No cross-collector routing. |
| basic-login, user, service-module, feature-flag | [login](../src/web/login.rs), [settings](../src/web/pinpoint/settings.rs), [configuration](../src/web/pinpoint.rs) | Optional bcrypt and JWT cookies, users, membership, admin and service operations. Login accounts come from deployment settings. No external identity provider or tenant isolation guarantee. |
| alarm, alarm-batch-starter, batch, batch-alarmsender, webhook | [alarm](../src/web/pinpoint/alarm.rs), [delivery](../src/web/pinpoint/alarm/delivery.rs), [settings](../src/web/pinpoint/settings.rs) | Legacy and current rules, templates, channels, evaluation, history, delivery retries. Loopback SMTP and HTTP only. Live comparison runs without a Java batch scheduler. |
| commons, commons-server, commons-timeseries, datasource, commons-hbase, commons-mybatis, hbase, pinot | [schema](../src/schema.sql), [db](../src/db.rs), [query](../src/query.rs) | SQLite transactions, retention, daily counts of distinct connected agent IDs and query-time rollups. No HBase migration, Spark or Pinot batch runtime, Kafka replication, distributed locks or failover. |
| annotations, banner, build tooling, test infrastructure | [build.rs](../build.rs), [tests](../src/tests.rs), [Cluster.java](Cluster.java) | Java libraries and build plugins are not deployed in Lite. Original frontend assets, service labels and chart descriptors are build inputs. |

## Local checks

Run the frontend build in [the build guide](../README.md) first. Use the repository JDK environment and the checked-out grpc/grpc-idl submodule.

```sh
python3 lite/parity/inventory.py --check
cargo test --locked --manifest-path lite/Cargo.toml
cargo clippy --locked --manifest-path lite/Cargo.toml --tests -- -D warnings
lite/parity/run.sh
git diff --exit-code v4.0.1 -- web-frontend
```

The Maven selection ran 145 tests with 144 passed and one skipped. The Maven launcher used JDK 21. The Java 11 toolchain path was mapped to JDK 17 on the test machine, so this run cannot certify a Java 11 runtime. The default Rust suite passed 16 tests. The remaining ignored Rust test needs Java fixtures and passed through run.sh. That test uses selected upstream classes and a mock user service. It is separate from the live replay.

## Live replay

Use **disposable loopback servers**. The replay writes users, rules, services, dashboard definitions, agent counts and telemetry. It deletes fixture resources and deliberately exercises rejected requests. Disable external delivery and use empty settings. Raw results contain local details and should remain private.

The following prerequisites describe the integration lab. The scripts do not provision services.

1. Build the Java artifacts with `./mvnw -B -ntp -T 3 -Dskip.installnodenpm -Dskip.yarn -Dskip.npm -DskipTests -Dcheckstyle.skip=true -pl web-starter,collector-starter,hbase-testcluster -am package`.
2. Start a fresh HBase instance with the column families in hbase/scripts/hbase-create.hbase. For this run [Cluster.java](Cluster.java) started HBase MiniCluster with HDFS and ZooKeeper in a private directory and created 22 tables without region splits. Run it under JDK 17 with the schema file path as its argument. Use the web AgentStatusTimelineBuilderTest Surefire java.class.path, replace hbase-shaded-client with hbase-shaded-testing-util 2.5.15-hadoop3, prepend hbase-testcluster/target/classes and add JUnit 4, javax.annotation-api, validation-api and jaxb-api. Open java.base/java.lang and java.base/java.lang.reflect to ALL-UNNAMED. Read zk.port from that directory, and create a file named stop there to shut down.
3. Use Redis on 16389 and MySQL 8.4 on 13369 with database pinpoint. Apply web/src/main/resources/sql/CreateTableStatement-mysql.sql and the Spring, service-module, feature-flag, alarm and otlpmetric SQL schemas. Use Kafka 3.9.1 on 19092 and Pinot 1.3.0 on 19000 with a broker on 8099. Load the repository Pinot schemas then realtime tables, including otlpmetric/pinot-tables. Set the stream broker to the in-network Kafka address, set replicasPerPartition to one and omit task and segmentPartitionConfig for the single server.
4. Launch web-starter and collector-starter with the local profile in UTC. Set server.address to 127.0.0.1, server.port to 18080 and 18081 respectively, spring.data.redis.port, spring.datasource.hikari.jdbc-url and credentials, hbase.client.host, hbase.client.port, pinpoint.zookeeper.address and spring.pinot-datasource.pinot.jdbc-url. Use BASIC collector mode and set pinpoint.metric.kafka.bootstrap.servers. Set collector.receiver.grpc.{agent,stat,span}.bindaddress.ip to loopback and the corresponding ports to 19991, 19992 and 19993. Keep management ports separate.
5. Start a second empty Lite instance with PINPOINT_PORT_OFFSET=20000 and PINPOINT_DB pointing to a fresh private SQLite file. The harness expects HTTP on 28080 and native services on 29991 through 29993. Leave authentication and outbound delivery disabled in the isolated lab.

From the repository root, use Python 3.12 with grpcio and grpcio-tools installed.

```sh
work=$(mktemp -d)
python3 -m grpc_tools.protoc -I grpc/grpc-idl/proto --python_out="$work" --grpc_python_out="$work" grpc/grpc-idl/proto/v1/*.proto
PYTHONPATH="$work" python3 lite/parity/feed.py >"$work/feed.json"
# Wait until the Java span and Inspector samples are visible.
PYTHONPATH="$work" python3 lite/parity/live.py "$work/feed.json"
cat "$work/RESULTS.md"
```

Reuse feed.json to repeat queries against the same time window. The command responders run during the reads. Do not commit results.json. The optional --strict flag returns nonzero for every result outside exact parsed success, including the negative cases. The report compares JSON values, not byte order, HTTP headers or cookies. Normalized rows do not establish equality of ID relationships, time precision or ordering. Generated IDs are used to address the corresponding objects on each server.

## Findings from the recorded run

- 200 requests include repeated state reads and aliases. 124 successful responses matched directly. 50 more differed only in the fields or ordering listed in the report. There were six other successful response differences and 20 Java errors. Eighteen of those errors had the same HTTP status in Lite. Error bodies can differ.
- Four of the six differences were the status timeline, scatter and both filter-map paths. The collectors assigned their own times. The example span arrived 517 ms later in Lite and the shutdown event was 526 ms later. Filtered map node order also differed. The other two differences were feature flags and a host list containing a prior Lite-only test registration. Lite leaves usage reporting off and exposes additional UI features.
- Java returned 404 on the React traceCallTree constant while Lite has an alias to the trace handler. The React client used transaction/trace successfully. Looking up a deleted user returned Java 500 and Lite 200 with an empty list. Java admin actions were disabled for this comparison. Successful privileged deletion is not proven by a matching 403.
- The browser check used the unmodified React app against Lite. It exercised Server Map, View Servers, transaction details and all three trace tabs, Inspector, URL Statistic, Error Analysis, OpenTelemetry Metric, Infrastructure host charts, administration pages and the agent statistic Load action, user groups, alarm and webhook forms, installation, help, experimental settings and general preferences. It did not submit external notifications, erase agents or exhaustively exercise all controls, filters and roles on both servers.
