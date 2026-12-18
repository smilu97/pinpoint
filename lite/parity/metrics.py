"""Compare chart queries using an isolated Kafka/Pinot fixture and OTLP HTTP."""

import json
import subprocess
import sys
import time
import urllib.request as u

if len(sys.argv) != 2:
    raise SystemExit("usage: metrics.py disposable-kafka-container")


def request(port, path, body=None):
    return json.load(
        u.urlopen(
            u.Request(
                f"http://127.0.0.1:{port}" + path,
                data=json.dumps(body).encode() if body else None,
                headers={"Content-Type": "application/json"},
            )
        )
    )


t = int(time.time()) // 60 * 60000
app = "Test" + str(t)
common = {
    "serviceName": "",
    "applicationName": app,
    "agentId": "demo",
    "metricGroupName": "demo",
    "metricName": "cpu",
    "fieldName": "load",
    "version": "v1",
    "startTime": t,
}
points = [(t + 2300, 10.0), (t + 5500, 30.0), (t + 27500, 40.0)]


def seed():
    for topic, records in [
        (
            "metadata",
            [
                dict(
                    common,
                    unit="ms",
                    description="",
                    metricType=1,
                    dataType=0,
                    aggreFunc=0,
                    aggreTemporality=0,
                    rawTags="region:us",
                    saveTime=t,
                )
            ],
        ),
        (
            "double-00",
            [
                dict(common, eventTime=ts, tags=["region:us"], value=value, flag=0)
                for ts, value in points
            ],
        ),
    ]:
        subprocess.run(
            [
                "docker",
                "exec",
                "-i",
                sys.argv[1],
                "/opt/kafka/bin/kafka-console-producer.sh",
                "--bootstrap-server",
                "localhost:9092",
                "--topic",
                "otlp-metric-" + topic,
            ],
            input="".join(json.dumps(d) + "\n" for d in records),
            text=True,
            check=True,
        )

    def attrs(**kv):
        return [{"key": k, "value": {"stringValue": v}} for k, v in kv.items()]

    m = {
        "name": "demo.cpu.load",
        "unit": "ms",
        "gauge": {
            "dataPoints": [
                {
                    "timeUnixNano": str(ts * 1000000),
                    "asDouble": value,
                    "attributes": attrs(region="us"),
                }
                for ts, value in points
            ]
        },
    }
    print(
        request(
            24318,
            "/v1/metrics",
            {
                "resourceMetrics": [
                    {
                        "resource": {
                            "attributes": attrs(
                                **{
                                    "service.name": app,
                                    "pinpoint.agentId": "demo",
                                    "pinpoint.metric.version": "v1",
                                }
                            )
                        },
                        "scopeMetrics": [{"metrics": [m]}],
                    }
                ]
            },
        )
    )


seed()


def read(port):
    data = {
        "properties": request(
            port, "/api/otlp/metricDef/property?applicationName=" + app
        )
    }
    for relation in ("field", "tag"):
        for fn in ("AVG", "SUM", "LATEST", "MIN", "MAX"):
            body = {
                "from": str(t + 1000),
                "to": str(t + 35000),
                "applicationName": app,
                "agentId": "demo",
                "metricGroupName": "demo",
                "metricName": "cpu",
                "aggregationFunction": fn,
                "samplingInterval": 10,
                "chartType": "line",
                "primaryForFieldAndTagRelation": relation,
                "fieldNameList": ["load"],
                "tagGroupList": ["region:us"],
            }
            data[(relation, fn)] = request(port, "/api/otlp/metricData", body)
    return data


actual = read(28080)
for _ in range(30):
    reference = read(18080)
    if reference == actual:
        break
    time.sleep(1)
for k, v in reference.items():
    assert v == actual[k], (k, v, actual[k])
    if k != "properties":
        assert v["metricValues"][0]["values"][1:] == [-1, 40, -1]
print("Matched properties and ten populated charts")
