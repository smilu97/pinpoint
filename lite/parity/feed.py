"""Replay a single native protobuf fixture to isolated Java and Rust collectors."""

import json
import sys
import time
from concurrent.futures import ThreadPoolExecutor

from v1 import Service_pb2_grpc as rpc
from v1 import Span_pb2 as spans
from v1 import Stat_pb2 as stats

import grpc

app = "PairApp" + str(time.time_ns())[-7:]
now = int(time.time() * 1000)
start = now - 60000
agent = "pair-" + str(start)
destination = "orders-db-" + str(start)
tx = spans.PTransactionId(agentId=agent, agentStartTime=start, sequence=1)
info = stats.PAgentInfo(
    hostname="fixture",
    ip="127.0.0.1",
    ports="8080",
    serviceType=1001,
    pid=42,
    agentVersion="4.0.1",
    vmVersion="17",
    jvmInfo=stats.PJvmInfo(),
)
point = stats.PStatMessage(
    agentStat=stats.PAgentStat(
        timestamp=now,
        collectInterval=5000,
        gc=stats.PJvmGc(jvmMemoryHeapUsed=1024, jvmMemoryHeapMax=4096),
        cpuLoad=stats.PCpuLoad(jvmCpuLoad=0.25, systemCpuLoad=0.5),
        transaction=stats.PTransaction(sampledNewCount=10),
    )
)
span = spans.PSpan(
    version=1,
    transactionId=tx,
    spanId=11,
    parentSpanId=-1,
    startTime=now,
    elapsed=120,
    applicationServiceType=1001,
    serviceType=1001,
    acceptEvent=spans.PAcceptEvent(
        rpc="/fixture", endPoint="localhost:8080", remoteAddr="127.0.0.1"
    ),
    spanEvent=[
        spans.PSpanEvent(
            sequence=0,
            depth=1,
            startElapsed=10,
            endElapsed=30,
            serviceType=2101,
            nextEvent=spans.PNextEvent(
                messageEvent=spans.PMessageEvent(
                    nextSpanId=-1, destinationId=destination, endPoint="db:3306"
                )
            ),
        )
    ],
)
stream = "--stream" in sys.argv
benchmark = "--benchmark" in sys.argv or stream
annotations = benchmark or "--annotations" in sys.argv
if annotations:
    span.err = 1
    span.exceptionInfo.intValue = 13
    span.exceptionInfo.stringValue.value = "root"
    span.apiId = 11
    span.annotation.add(key=46).value.intValue = 200
    span.annotation.add(key=41).value.stringValue = "id=7"
    event = span.spanEvent[0]
    event.apiId = 12
    sql = event.annotation.add(key=20).value.intStringStringValue
    sql.intValue = 17
    sql.stringValue2.value = "7"
    event.exceptionInfo.intValue = 13
    event.exceptionInfo.stringValue.value = "bad value"

batches = []
for i in range(5000 if benchmark else 1):
    if i % 100 == 0:
        batches.append(spans.PSpanMessageBatch())
    if benchmark:
        span.transactionId.sequence = i + 1
        span.startTime = now - 5000 + i
        span.elapsed = 100 + i % 700
        span.err = int(i % 20 == 0)
        if not span.err:
            span.ClearField("exceptionInfo")
    batches[-1].span.add().span.CopyFrom(span)
meta = [
    ("agentid", agent),
    ("applicationname", app),
    ("socketid", "1"),
    ("starttime", str(start)),
    ("servicetype", "1001"),
]


def feed(offset):

    def channel(port, offset=offset):
        return grpc.insecure_channel("127.0.0.1:" + str(port + offset))

    with channel(9991) as a, channel(9992) as b, channel(9993) as c:
        client = rpc.AgentStub(a)
        result = client.RequestAgentInfo(info, metadata=meta, timeout=10)
        print(offset, result, file=sys.stderr)
        if not result.success:
            raise RuntimeError(result)

        def heartbeats():
            yield stats.PPing()
            time.sleep(0.5)
            yield stats.PPing()

        pings = client.PingSession(heartbeats(), metadata=meta, timeout=10)
        next(pings)
        if annotations:
            metadata = rpc.MetadataStub(a)
            for send, data in [
                (
                    metadata.RequestApiMetaData,
                    spans.PApiMetaData(
                        apiId=11,
                        apiInfo="demo.controller.OrderController.checkout(java.lang.String)",
                        line=23,
                    ),
                ),
                (
                    metadata.RequestApiMetaData,
                    spans.PApiMetaData(
                        apiId=12, apiInfo="java.sql.PreparedStatement.executeQuery()"
                    ),
                ),
                (
                    metadata.RequestStringMetaData,
                    spans.PStringMetaData(
                        stringId=13, stringValue="java.sql.SQLException"
                    ),
                ),
                (
                    metadata.RequestSqlMetaData,
                    spans.PSqlMetaData(
                        sqlId=17, sql="select * from orders where id = ?"
                    ),
                ),
            ]:
                if not send(data, metadata=meta, timeout=10).success:
                    raise RuntimeError(data)
        collector = rpc.SpanStub(c)
        begin = time.perf_counter()
        if stream:
            collector.SendSpan(
                (msg for batch in batches for msg in batch.span),
                metadata=meta,
                timeout=60,
            )
        else:
            for batch in batches:
                result = collector.SendSpanBatch(batch, metadata=meta, timeout=20)
                if result.partial_success.rejected_spans:
                    raise RuntimeError(result)
        if benchmark:
            print(
                "Stream" if stream else "Batch acknowledgements",
                offset,
                time.perf_counter() - begin,
                file=sys.stderr,
            )
        rpc.StatStub(b).SendAgentStat(iter([point]), metadata=meta, timeout=10)
        list(pings)


offsets = (10000, 20000, 30000) if benchmark else (10000, 20000)
with ThreadPoolExecutor(max_workers=len(offsets)) as workers:
    list(workers.map(feed, offsets))
print(
    json.dumps(
        {
            "application": app,
            "agent": agent,
            "destination": destination,
            "start": start,
            "now": now,
            "trace": f"{agent}^{start}^1",
        }
    )
)
