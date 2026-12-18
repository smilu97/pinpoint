"""Run the six instrumented services and send real traffic through the gateway."""
import http.client
import json
import os
from pathlib import Path
import random
import signal
import socket
import subprocess
import time

os.chdir(Path(__file__).resolve().parent)
runtime = Path(".runtime")
children = {}


def start(name, *command, **env):
    with (runtime / f"{name}.log").open("wb") as log:
        children[name] = subprocess.Popen(
            command, stdout=log, stderr=subprocess.STDOUT, env={**os.environ, **env}
        )


def check_children():
    for name, child in children.items():
        if child.poll() is not None:
            raise RuntimeError(f"{name} exited. See .runtime/{name}.log")


def wait_for(port):
    for _ in range(600):
        check_children()
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"Port {port} did not become ready")


def jvm(service, main):
    start(service, "java", "-Xms32m", "-Xmx128m",
          "-javaagent:.runtime/pinpoint-agent-4.0.1/pinpoint-bootstrap.jar",
          f"-Dpinpoint.applicationName={main}", f"-Dpinpoint.serviceName=demo-{service}",
          "-Dprofiler.transport.grpc.collector.ip=127.0.0.1",
          "-Dprofiler.sampling.counting.sampling-rate=1",
          "-cp", (runtime / "classpath").read_text().strip(), main)


def node(service, app, script):
    start(service, "node", script, PINPOINT_SERVICE_NAME="demo-" + service,
          PINPOINT_APPLICATION_NAME=app, PINPOINT_SAMPLING_RATE="1",
          PINPOINT_COLLECTOR_IP="127.0.0.1")


def traffic():
    sequence = 0
    while True:
        check_children()
        sequence += 1
        decline = sequence % 10 == 3
        path = "/quote" if sequence % 4 == 0 else "/checkout"
        quantity = random.randint(1, 5)
        conn = http.client.HTTPConnection("127.0.0.1", 18101, timeout=6)
        try:
            conn.request("POST", f"{path}?qty={quantity}&decline={str(decline).lower()}")
            response = conn.getresponse()
            order = json.loads(response.read())
            expected = 502 if decline else 200
            if response.status != expected or order["quantity"] != quantity:
                raise RuntimeError(f"Unexpected order response: {response.status} {order}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as error:
            print(f"Gateway request failed: {error}", flush=True)
        finally:
            conn.close()
        time.sleep(2)


def stop(*_):
    raise SystemExit


signal.signal(signal.SIGTERM, stop)
try:
    start("collector", "../target/release/pinpoint-lite",
          PINPOINT_DB=".runtime/demo.db", PINPOINT_DAYS="1", PINPOINT_BIND="127.0.0.1")
    for port in (8080, 9991, 9992, 9993):
        wait_for(port)
    jvm("inventory", "Inventory")
    jvm("payment", "PaymentKt")
    start("pricing", ".runtime/py/bin/pinpoint-run", "--app-name", "PricingPython",
          "--service-name", "demo-pricing", "--collector", "127.0.0.1",
          "--", ".runtime/py/bin/python", "pricing.py")
    node("shipping", "ShippingTS", "shipping.ts")
    start("orders", ".runtime/orders")
    node("gateway", "GatewayJS", "gateway.js")
    for port in range(18101, 18107):
        wait_for(port)
    print("Pinpoint Lite at http://127.0.0.1:8080 · Ctrl+C to stop", flush=True)
    traffic()
except KeyboardInterrupt:
    pass
finally:
    for child in reversed(list(children.values())):
        if child.poll() is None:
            child.terminate()
    for child in children.values():
        try:
            child.wait(timeout=4)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
