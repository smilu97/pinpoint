"""Respond to native command requests for the loopback replay agent."""

from contextlib import contextmanager
from threading import Event, Thread

from v1 import Cmd_pb2 as cmd
from v1 import Service_pb2_grpc as rpc

import grpc


@contextmanager
def session(port, fixture):
    meta = [
        ("agentid", fixture["agent"]),
        ("applicationname", fixture["application"]),
        ("starttime", str(fixture["start"])),
        ("servicetype", "1001"),
        ("socketid", "2"),
        ("supportcommandcode", "710;740;750"),
    ]
    stop = Event()
    started = Event()
    errors = []

    def messages():
        started.set()
        yield cmd.PCmdMessage(
            handshakeMessage=cmd.PCmdServiceHandshake(
                supportCommandServiceKey=[710, 740, 750]
            )
        )
        stop.wait(90)

    with grpc.insecure_channel(f"127.0.0.1:{port}") as channel:
        stub = rpc.ProfilerCommandServiceStub(channel)
        stream = stub.HandleCommandV2(messages(), metadata=meta, timeout=100)

        def serve():
            try:
                for request in stream:
                    common = cmd.PCmdResponse(responseId=request.requestId)
                    if request.HasField("commandEcho"):
                        stub.CommandEcho(
                            cmd.PCmdEchoResponse(
                                commonResponse=common,
                                message=request.commandEcho.message,
                            ),
                            metadata=meta,
                            timeout=5,
                        )
                    elif request.HasField("commandActiveThreadDump"):
                        stub.CommandActiveThreadDump(
                            cmd.PCmdActiveThreadDumpRes(
                                commonResponse=common, type="java", version="17"
                            ),
                            metadata=meta,
                            timeout=5,
                        )
                    elif request.HasField("commandActiveThreadLightDump"):
                        stub.CommandActiveThreadLightDump(
                            cmd.PCmdActiveThreadLightDumpRes(
                                commonResponse=common, type="java", version="17"
                            ),
                            metadata=meta,
                            timeout=5,
                        )
            except grpc.RpcError as error:
                if not stop.is_set():
                    errors.append(error)

        thread = Thread(target=serve, daemon=True)
        thread.start()
        try:
            if not started.wait(5):
                raise RuntimeError("command stream startup failed")
            yield
        finally:
            stop.set()
            stream.cancel()
            thread.join(6)
        if errors:
            raise errors[0]
