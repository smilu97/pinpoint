# Six-service checkout demo

Build the [Lite binary](../README.md) first. Stop any previous Lite process because the demo launches its own collector. Use Node 24, Go 1.25+, JDK 21, uv, curl and tar. From the repository root run

```sh
sh lite/demo/setup.sh
python3 lite/demo/run.py
```

Open http://127.0.0.1:8080 and select a six-span checkout. The driver sends a POST to the gateway roughly every two seconds. Quotes skip payment. Every tenth request simulates a payment timeout with a 503, which travels back as a 502. Select Errors and Search to find those calls. Metrics arrive in batches, so allow a minute for all six agents to report.

| Port | Service | Runtime and agent |
| --- | --- | --- |
| 18101 | Gateway | JavaScript with Pinpoint Node 2.0 |
| 18102 | Orders | Go with Pinpoint Go 2.0 HTTP wrappers |
| 18103 | Inventory | Java on Tomcat with Pinpoint Java 4.0.1 |
| 18104 | Pricing | Python Flask with pinpoint-run 1.1.0 |
| 18105 | Shipping | TypeScript with Pinpoint Node 2.0 |
| 18106 | Payment | Kotlin on Tomcat with Pinpoint Java 4.0.1 |

Only the gateway receives generated requests. Orders calls the four backends over loopback HTTP. Each application runs in its own process. The driver validates HTTP responses. All spans and runtime metrics come from the agents.

```sh
curl -X POST 'http://127.0.0.1:18101/checkout?qty=2'
curl -X POST 'http://127.0.0.1:18101/checkout?qty=2&decline=true'
```

Ctrl+C stops the driver and its children. Logs, dependencies, build artifacts and the isolated one-day SQLite database live under `.runtime/`. Agent metadata persists across runs.
