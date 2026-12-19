"""Run one fresh, isolated Lite instance against a running local six-service demo."""

import argparse
import base64
import http.client
import json
import math
import re
import sqlite3
import subprocess
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlencode

import grpc
from google.protobuf.json_format import ParseDict
from v1 import Service_pb2_grpc as rpc
from v1 import Span_pb2 as spans
from v1 import Stat_pb2 as stats


def millis():
    return time.time_ns() // 1_000_000


def summarize(values):
    ordered = sorted(values)
    return [len(values)] + [
        round(ordered[math.ceil(len(values) * q) - 1], 2) if values else None
        for q in (0.5, 0.95, 0.99, 1)
    ]


def proto(value):
    if isinstance(value, list):
        return list(map(proto, value))
    if not isinstance(value, dict):
        return value
    result = {}
    for key, item in value.items():
        if item is None or key == "collector_accept_time":
            continue
        if key == "field":
            result.update(proto(item))
            continue
        name = re.sub(r"_([a-z0-9])", lambda m: m[1].upper(), key)
        if name.lower().startswith("bytes") and isinstance(item, list):
            item = base64.b64encode(bytes(item)).decode()
        result[name[0].lower() + name[1:]] = proto(item)
    return result


def recent(db, after):
    return db.execute(
        """SELECT f.seq,s.session,s.payload FROM map_facts f
    JOIN spans s USING(trace_id,span_id) WHERE f.seq>? AND f.role<>2 ORDER BY f.seq""",
        (after,),
    ).fetchall()


def mirror(span_client, stat_client, meta, end):
    counts = Counter()
    db = sqlite3.connect(
        (Path(__file__).resolve().parents[1] / "demo/.runtime/demo.db").as_uri()
        + "?mode=ro",
        uri=True,
    )
    last = db.execute("SELECT max(seq) FROM map_facts").fetchone()[0]
    while time.monotonic() < end:
        point = stats.PStatMessage(
            agentStat=stats.PAgentStat(
                timestamp=millis(),
                collectInterval=2000,
                cpuLoad=stats.PCpuLoad(jvmCpuLoad=0.25, systemCpuLoad=0.5),
            )
        )
        stat_client.SendAgentStat(iter([point]), metadata=meta, timeout=10)
        for seq, session, payload in recent(db, last):
            last = seq
            headers = list(
                zip(
                    ("servicename", "applicationname", "agentid", "starttime"),
                    json.loads(session),
                )
            )
            batch = spans.PSpanMessageBatch()
            if isinstance(payload, bytes):
                import zstandard

                batch.span.add().span.ParseFromString(
                    zstandard.ZstdDecompressor().decompress(
                        payload, max_output_size=4 * 1024 * 1024
                    )
                )
            else:
                ParseDict(proto(json.loads(payload)), batch.span.add().span)
            reply = span_client.SendSpanBatch(batch, metadata=headers, timeout=10)
            assert not reply.partial_success.rejected_spans
            counts[headers[1][1]] += 1
        time.sleep(min(2, max(0, end - time.monotonic())))
    db.close()
    return dict(counts)


def snapshot(container):
    out = subprocess.check_output(
        [
            "docker",
            "exec",
            container,
            "sh",
            "-ec",
            """
    cd /sys/fs/cgroup
    cat cpu.stat memory.events
    echo peak $(cat memory.peak)
    echo current $(cat memory.current)
    echo rss $(awk '/VmRSS/{print $2}' /proc/1/status)
    echo disk $(du -sb /data | cut -f1)
    """,
        ],
        text=True,
    )
    return {k: int(v) for k, v in (line.split() for line in out.splitlines())}


def run(container, offset, rate, seconds):
    def channel(port):
        return grpc.insecure_channel(f"127.0.0.1:{port + offset}")

    client = rpc.SpanStub(channel(9993))
    stat = rpc.StatStub(channel(9992))
    epoch = millis()
    app = f"Micro{rate}"
    agent = "micro-" + str(rate)
    meta = [
        ("agentid", agent),
        ("applicationname", app),
        ("starttime", str(epoch)),
        ("servicetype", "1001"),
        ("socketid", "1"),
    ]
    assert (
        rpc.AgentStub(channel(9991))
        .RequestAgentInfo(
            stats.PAgentInfo(
                hostname="load",
                ip="127.0.0.1",
                serviceType=1001,
                pid=42,
                agentVersion="4.0.1",
            ),
            metadata=meta,
            timeout=10,
        )
        .success
    )
    span = spans.PSpan(
        version=1,
        transactionId=spans.PTransactionId(agentId=agent, agentStartTime=epoch),
        spanId=11,
        parentSpanId=-1,
        applicationServiceType=1001,
        serviceType=1001,
        acceptEvent=spans.PAcceptEvent(
            rpc="/checkout", endPoint="localhost:8080", remoteAddr="127.0.0.1"
        ),
    )
    span.annotation.add(key=46).value.intValue = 200
    event = span.spanEvent.add(
        depth=1, startElapsed=10, endElapsed=30, serviceType=2101
    )
    event.nextEvent.messageEvent.CopyFrom(
        spans.PMessageEvent(
            nextSpanId=-1, destinationId="orders-db", endPoint="db:3306"
        )
    )
    event.annotation.add(key=20).value.intStringStringValue.intValue = 17
    errors = Counter()
    ack = []
    lag = []
    sent = []
    latest = 0
    size = rate // 10

    def send(tick, due):
        nonlocal latest
        batch = spans.PSpanMessageBatch()
        template = spans.PSpan()
        template.CopyFrom(span)
        template.startTime = millis()
        for i in range(tick * size + 1, (tick + 1) * size + 1):
            template.transactionId.sequence = i
            template.elapsed = 100 + i % 700
            template.err = int(i % 20 == 0)
            batch.span.add().span.CopyFrom(template)
        t = time.monotonic()
        sent.append((t - due) * 1000)
        try:
            reply = client.SendSpanBatch(batch, metadata=meta, timeout=10)
            if reply.partial_success.rejected_spans:
                errors["rejected"] += reply.partial_success.rejected_spans
                return
        except grpc.RpcError as e:
            errors[e.code().name] += size
            return
        latest = max(latest, (tick + 1) * size)
        ack.append((time.monotonic() - t) * 1000)
        lag.append((time.monotonic() - due) * 1000)

    def read(key):
        c = http.client.HTTPConnection("127.0.0.1", 8080 + offset, timeout=10)
        samples = []
        for i in range(seconds):
            if not wait(begin + i + 0.5):
                continue
            now = millis()
            bounds = dict(serviceTypeName="JAVA", **{"from": now - 300000, "to": now})
            path, args = {
                "map": (
                    "servermap/serverMap",
                    dict(
                        bounds,
                        applicationName=app,
                        callerRange=1,
                        calleeRange=1,
                        bidirectional="true",
                        wasOnly="false",
                    ),
                ),
                "scatter": (
                    "getScatterData",
                    dict(
                        bounds, application=app, xGroupUnit=10, yGroupUnit=10, limit=100
                    ),
                ),
                "trace": (
                    "transaction/trace",
                    {
                        "agentId": agent,
                        "spanId": 11,
                        "traceId": f"{agent}^{epoch}^{latest}",
                    },
                ),
                "agents": (
                    "agents",
                    {"applicationName": app, "serviceTypeName": "JAVA"},
                ),
            }[key]
            t = time.monotonic()
            try:
                c.request(
                    "GET",
                    "/api/" + path + "?" + urlencode(args),
                    headers={"Accept": "application/json"},
                )
                r = c.getresponse()
                data = r.read()
                elapsed = (time.monotonic() - t) * 1000
                obj = json.loads(data)
                if r.status != 200 or not {
                    "map": lambda obj: obj["applicationMapData"]["nodeDataArray"],
                    "scatter": lambda obj: obj["scatter"]["dotList"],
                    "trace": lambda obj: obj["callStack"],
                    "agents": lambda obj: isinstance(obj, list) and obj,
                }[key](obj):
                    raise ValueError(key)
                samples.append(elapsed)
            except (
                OSError,
                http.client.HTTPException,
                ValueError,
                KeyError,
                TypeError,
            ) as e:
                errors[key + "." + type(e).__name__] += 1
                c.close()
        c.close()
        return summarize(samples)

    def wait(due):
        delay = due - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        return time.monotonic() < due + 0.95

    initial = snapshot(container)
    begin = time.monotonic()
    with ThreadPoolExecutor(13) as pool:
        demo = pool.submit(mirror, client, stat, meta, begin + seconds)
        reads = {k: pool.submit(read, k) for k in ("map", "scatter", "trace", "agents")}
        pending = []
        for tick in range(seconds * 10):
            due = begin + tick / 10
            if wait(due):
                pending.append(pool.submit(send, tick, due))
            if tick % 600 == 599:
                for job in pending:
                    job.result()
                pending.clear()
                print(
                    json.dumps(
                        {
                            "rate": rate,
                            "tick": tick,
                            "acked": len(ack) * size,
                            "p99": summarize(ack)[3],
                            "errors": errors,
                        }
                    ),
                    flush=True,
                )
        for job in pending:
            job.result()
        mirrored = demo.result()
        web = {k: v.result() for k, v in reads.items()}
    duration = time.monotonic() - begin
    final = snapshot(container)

    def sql(query):
        return subprocess.check_output(
            [
                "docker",
                "exec",
                container,
                "sqlite3",
                "-readonly",
                "/data/micro.db",
                query,
            ],
            text=True,
        )

    delays = list(
        map(
            int,
            sql(
                f"SELECT accepted_ms-start_ms FROM map_facts WHERE role<>2 AND application='{app}'"
            ).splitlines(),
        )
    )
    print(
        json.dumps(
            {
                "rate": rate,
                "seconds": seconds,
                "duration": duration,
                "offered": rate * seconds,
                "ack_ms": summarize(ack),
                "scheduled_ack_ms": summarize(lag),
                "dispatch_ms": summarize(sent),
                "accept_ms": summarize(delays),
                "web_ms": web,
                "errors": errors,
                "demo": mirrored,
                "initial": initial,
                "final": final,
            }
        ),
        flush=True,
    )
    return mirrored


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("container")
    parser.add_argument("offset", type=int)
    parser.add_argument("seconds", type=int)
    parser.add_argument("rates", type=int, nargs="+")
    args = parser.parse_args()
    assert args.seconds > 0 and all(r >= 10 and r % 10 == 0 for r in args.rates)
    assert len(set(args.rates)) == len(args.rates)
    expected = Counter()
    for rate in args.rates:
        reflected = run(args.container, args.offset, rate, args.seconds)
        expected.update(reflected)
        expected[f"Micro{rate}"] = args.seconds * rate
    rows = subprocess.check_output(
        [
            "docker",
            "exec",
            args.container,
            "sqlite3",
            "-readonly",
            "/data/micro.db",
            "SELECT application,count(*) FROM spans GROUP BY application",
        ],
        text=True,
    )
    actual = {
        key: int(count) for key, count in (row.split("|") for row in rows.splitlines())
    }
    print(json.dumps({"stored": actual, "expected": dict(expected)}), flush=True)
    if actual != expected:
        raise SystemExit("Stored span counts differ from offered load")
