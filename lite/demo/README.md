# Six-service checkout demo

Build the [Lite binary](../README.md) first. Stop any previous Lite process because the demo launches its own collector. Use Node 24, Go 1.25+, JDK 21, uv, curl and tar. From the repository root run

```sh
sh lite/demo/setup.sh
python3 lite/demo/run.py
```

Open [OrdersGo](http://127.0.0.1:8080/serverMap/OrdersGo@GO) to see the gateway and four downstream services. Drag over points in the scatter plot, then select a /checkout row to inspect Call Tree, Server Map and Flame Graph. The driver sends a POST to the gateway roughly every two seconds. Quotes skip payment. Every tenth request simulates a payment timeout with a 503, which travels back as a 502. Red points indicate failures. Metrics arrive in batches, so allow a minute for all six agents to report. Raw stats are available at [the Lite metrics endpoint](http://127.0.0.1:8080/api/metrics).

| Port | Service | Runtime and agent |
| --- | --- | --- |
| 18101 | Gateway | JavaScript with Pinpoint Node 2.0 |
| 18102 | Orders | Go with Pinpoint Go 2.0 HTTP wrappers |
| 18103 | Inventory | Java on Tomcat with Pinpoint Java 4.0.1 |
| 18104 | Pricing | Python Flask with pinpoint-run 1.1.0 |
| 18105 | Shipping | TypeScript with Pinpoint Node 2.0 |
| 18106 | Payment | Kotlin on Tomcat with Pinpoint Java 4.0.1 |

Only the gateway receives generated requests. Orders calls the four backends over loopback HTTP. Each application runs in its own process. The driver validates HTTP responses. The agents produce all spans and runtime stats. The driver also measures gateway HTTP round trips and posts an OTLP gauge named `gateway.roundtrip` with route and status labels. It initializes an empty GatewayJS dashboard once per scope, preserving subsequent edits.

- [Inspector](http://127.0.0.1:8080/inspector/Inventory@JAVA) shows JVM statistics and live commands.
- [URL Statistic](http://127.0.0.1:8080/urlStatistic/OrdersGo@GO) separates checkout and quote traffic.
- [Error Analysis](http://127.0.0.1:8080/errorAnalysis/OrdersGo@GO) shows the failed requests.
- [OpenTelemetry Metric](http://127.0.0.1:8080/openTelemetryMetric/GatewayJS@NODE) shows the measured latency series.
- [Infrastructure](http://127.0.0.1:8080/systemMetric) lists service groups. Select demo-inventory for JVM host statistics.

```sh
curl -X POST 'http://127.0.0.1:18101/checkout?qty=2'
curl -X POST 'http://127.0.0.1:18101/checkout?qty=2&decline=true'
```

Ctrl+C stops the driver and its children. Logs, dependencies, build artifacts and the isolated one-day SQLite database live under `.runtime/`. Agent metadata persists across runs.
