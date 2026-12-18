"""Loopback benchmark for Java, pre-rollup Lite and current Lite. Use feed.py --benchmark first."""

import argparse
import http.client
import json
import random
import statistics
import time
import urllib.parse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("fixture", type=Path)
parser.add_argument(
    "--seconds",
    type=int,
    default=0,
    help="Run each mixed test for this long instead of fixing the request count",
)
args = parser.parse_args()
if args.seconds < 0:
    parser.error("seconds cannot be negative")
fixture = json.loads(args.fixture.read_text())
app = fixture["application"]
ports = {"Java": 18080, "baseline": 28080, "Lite": 38080}
bounds = {
    "from": fixture["now"] - 150000,
    "to": fixture["now"] + 150000,
    "serviceTypeName": "JAVA",
}
queries = {
    "map": (
        "servermap/serverMap",
        {
            **bounds,
            "applicationName": app,
            "callerRange": 1,
            "calleeRange": 1,
            "bidirectional": "true",
            "wasOnly": "false",
        },
    ),
    "scatter": (
        "getScatterData",
        {
            **bounds,
            "application": app,
            "xGroupUnit": 10,
            "yGroupUnit": 10,
            "limit": 100,
        },
    ),
    "trace": ("transaction/trace", {"agentId": fixture["agent"], "spanId": 11}),
    "agents": ("agents", {"applicationName": app, "serviceTypeName": "JAVA"}),
}


def client(name):
    return http.client.HTTPConnection("127.0.0.1", ports[name], timeout=20)


def read(c, key, sequence):
    path, args = queries[key]
    if key == "trace":
        args = {
            **args,
            "traceId": fixture["trace"].rsplit("^", 1)[0] + "^" + str(sequence),
        }
    url = "/api/" + path + "?" + urllib.parse.urlencode(args)
    t = time.perf_counter()
    c.request("GET", url, headers={"Accept": "application/json"})
    r = c.getresponse()
    data = r.read()
    elapsed = 1000 * (time.perf_counter() - t)
    assert r.status == 200 and data, (key, r.status, data[:160])
    return elapsed, data


def validate(c):
    for key in queries:
        v = json.loads(read(c, key, 1)[1])
        if key == "map":
            totals = sorted(
                (x["totalCount"], x["errorCount"])
                for x in v["applicationMapData"]["nodeDataArray"]
            )
            assert totals == [(5000, 250), (5000, 250), (5000, 5000)], (c.port, totals)
        elif key == "scatter":
            dots = len(v["scatter"]["dotList"])
            print(f"Scatter dots on {c.port}: {dots}")
            assert 100 <= dots <= 200 and not v["complete"]
        elif key == "trace":
            assert len(v["callStack"]) == 10
        else:
            assert len(v) == 1


def sequential():
    rng = random.Random(312)
    clients = {k: client(k) for k in ports}
    for c in clients.values():
        validate(c)
    samples = {(key, k): [] for key in queries for k in ports}
    for i in range(130):
        keys = list(queries)
        rng.shuffle(keys)
        for key in keys:
            seq = rng.randint(1, 5000)
            order = list(clients)
            rng.shuffle(order)
            for name in order:
                elapsed, data = read(clients[name], key, seq)
                if key == "trace":
                    assert json.loads(data)["callStack"]
                if i >= 30:
                    samples[key, name].append(elapsed)
    for c in clients.values():
        c.close()
    print("API,backend,median_ms,p95_ms")
    for (key, name), values in samples.items():
        print(
            f"{key},{name},{statistics.median(values):.3f},{sorted(values)[94]:.3f}",
            flush=True,
        )


def parallel(name):
    def worker(index):
        c = client(name)
        try:
            values = []
            i = 0
            while (
                time.perf_counter() - start < args.seconds if args.seconds else i < 100
            ):
                seq = (100 * index + i) % 5000 + 1
                values.extend(read(c, key, seq)[0] for key in queries)
                i += 1
            return values
        finally:
            c.close()

    with ThreadPoolExecutor(max_workers=4) as pool:
        start = time.perf_counter()
        values = [v for group in pool.map(worker, range(4)) for v in group]
        duration = time.perf_counter() - start
    print(
        f"{name},{len(values)},{len(values) / duration:.1f},{sorted(values)[(95 * len(values) - 1) // 100]:.3f}",
        flush=True,
    )


sequential()
print("backend,requests,req_per_second,p95_ms")
for backend in ports:
    parallel(backend)
