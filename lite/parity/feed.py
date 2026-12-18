"""Replay a single native protobuf fixture to isolated Java and Rust collectors."""

import json
import sys
import time

from v1 import Service_pb2_grpc as rpc
from v1 import Span_pb2 as spans
from v1 import Stat_pb2 as stats

import grpc

app = "PairApp" + str(time.time_ns())[-7:]
now = int(time.time() * 1000)
start = now - 60000
agent = "pair-" + str(start)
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
                    nextSpanId=-1, destinationId="orders-db", endPoint="db:3306"
                )
            ),
        )
    ],
)
batch = spans.PSpanMessageBatch(span=[spans.PSpanMessage(span=span)])
meta = [
    ("agentid", agent),
    ("applicationname", app),
    ("socketid", "1"),
    ("starttime", str(start)),
    ("servicetype", "1001"),
]
for offset in (10000, 20000):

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
        result = rpc.SpanStub(c).SendSpanBatch(batch, metadata=meta, timeout=10)
        if result.partial_success.rejected_spans:
            raise RuntimeError(result)
        rpc.StatStub(b).SendAgentStat(iter([point]), metadata=meta, timeout=10)
        list(pings)
print(
    json.dumps(
        {
            "application": app,
            "agent": agent,
            "start": start,
            "now": now,
            "trace": f"{agent}^{start}^1",
        }
    )
)
