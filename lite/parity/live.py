"""Differential HTTP replay against isolated, disposable Java and Rust installations."""

import argparse
import concurrent.futures
import json
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from pathlib import Path

from commands import session

ap = argparse.ArgumentParser()
ap.add_argument("fixture", type=Path)
ap.add_argument("--strict", action="store_true")
args = ap.parse_args()
fixture = json.loads(args.fixture.read_text())
t, agent = fixture["now"], fixture["agent"]
application = fixture["application"]
bounds = {"from": t - 120000, "to": t + 120000}
app = {"applicationName": application, "serviceTypeName": "JAVA"}
common = dict(
    **app,
    **bounds,
    application=application,
    agentId=agent,
    timestamp=t + 10000,
    traceId=fixture["trace"],
    transactionId=fixture["trace"],
    spanId="11",
    focusTimestamp=t,
    nodeKey=application + "^JAVA",
    linkKey=application + "^JAVA~orders-db^MYSQL_EXECUTE_QUERY",
    callerRange=1,
    calleeRange=1,
    bidirectional="true",
    wasOnly="false",
    xGroupUnit=10,
    yGroupUnit=10,
    limit=100,
    metricDefinitionId="heap",
    metricName="cpu",
    metricGroupName="fixture",
    dataSource="APPLICATION_RESPONSE",
    userGroupId="pair-group",
    applicationId=application,
    hostGroupName=application,
    hostName="fixture",
    groupBy="errorClassName",
    tag="",
    eventTypeCode=10100,
    eventTimestamp=t,
    agentCount=1,
    x1=t - 120000,
    x2=t + 120000,
    y1=0,
    y2=5000,
    dotStatus="false",
    filter="[]",
    startTimeStamp=fixture["start"],
    message="pair",
)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


def request(port, path, method, query, payload):
    url = f"http://127.0.0.1:{port}{path}"
    if query:
        url += "?" + urllib.parse.urlencode(query)
    body = None if payload is None else json.dumps(payload).encode()
    mime = "application/json"
    if path in ("/api/transactionmetadata", "/api/bind"):
        mime = "application/x-www-form-urlencoded"
        body = urllib.parse.urlencode(payload).encode()
    req = urllib.request.Request(
        url,
        data=body,
        method=method,
        headers={"Content-Type": mime, "Accept": "application/json"},
    )
    try:
        with opener.open(req, timeout=12) as response:
            raw = response.read()
            try:
                return response.status, json.loads(raw)
            except ValueError:
                return response.status, raw.decode(errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace")[:1024]
    except OSError as e:
        return 0, str(e)


def compare(case):
    method, path, query, body = case
    pair = lambda x: x if isinstance(x, tuple) else (x, x)
    results = [
        request(*params)
        for params in zip(
            (18080, 28080), pair(path), (method, method), pair(query), pair(body)
        )
    ]
    (a, x), (b, y) = results
    status = "different"
    if not 200 <= a < 300:
        status = "reference-error"
    elif a == b:
        if x == y:
            status = "equal"
        elif normalized(x, clocks=True) == normalized(y, clocks=True):
            status = "clock-only"
        elif normalized(x, ids=True) == normalized(y, ids=True):
            status = "id-only"
        elif normalized(x, order=True) == normalized(y, order=True):
            status = "order-only"
        elif normalized(x, ids=True, clocks=True) == normalized(
            y, ids=True, clocks=True
        ):
            status = "id-and-clock"
    return {
        "method": method,
        "path": path,
        "status": status,
        "java": a,
        "rust": b,
        "reference": x,
        "actual": y,
    }


def normalized(value, ids=False, clocks=False, order=False):
    def walk(v, key=""):
        if isinstance(v, list):
            if order and key in ("nodeDataArray", "linkDataArray"):
                v = sorted(v, key=lambda row: row["key"])
            return [walk(item) for item in v]
        if isinstance(v, dict):
            return {k: walk(w, k) for k, w in v.items()}
        if (
            ids
            and key
            in (
                "number",
                "id",
                "templateId",
                "templateItemId",
                "ruleId",
                "webhookId",
                "webhookSendInfoId",
            )
            and str(v).isdigit()
        ):
            return "<id>"
        if clocks:
            if key in (
                "currentServerTime",
                "collectorAcceptTime",
                "lastStateUpdateTimestamp",
                "eventTimestamp",
            ) and isinstance(v, int):
                return "<clock>"
            if key in ("updatedAt", "nextCheckAt") and isinstance(v, str):
                return "<clock>"
        return v

    return walk(value)


inventory = Path(__file__).with_name("INVENTORY.md").read_text()
reads = []
for path in sorted(
    set(re.findall(r"^\| GET \| `(/api[^\x60]+)`", inventory, re.MULTILINE))
):
    if "remove" in path or "insertAgentCount" in path:
        continue
    path = (
        path.replace("{type}", "load")
        .replace("{id}", "1")
        .replace("{ruleId}", "1")
        .replace("{templateId}", "1")
    )
    q = common.copy()
    q.pop("application")
    if path.endswith("overview") or "Scatter" in path:
        q["application"] = q.pop("applicationName")
    if "heatmap/applicationData" in path:
        q.pop("agentId")
    if "heatmap/drag" in path:
        q["application"] = q.pop("applicationName")
    if "systemMetric" in path:
        q["metricDefinitionId"] = "cpu"
    if "chartList" in path:
        q["metricDefinitionId"] = "dataSource"
    if "filterServerMap" in path:
        q.update(
            originTo=bounds["to"],
            originFrom=bounds["from"],
            filter=json.dumps([{"a": application, "st": "JAVA"}]),
        )
    if "getLink" in path:
        q.update(
            fromApplicationName=application,
            toApplicationName="orders-db",
            fromServiceTypeCode=1001,
            toServiceTypeCode=2101,
            fromServiceTypeName="JAVA",
            toServiceTypeName="MYSQL_EXECUTE_QUERY",
        )
    if "webhookSendInfo" in path:
        q["webhookId"] = "1"
    if "alarmRule" in path:
        q.pop("userGroupId")
    if "isAvailable" in path:
        q.update(agentId="unassigned", applicationName="Unused")
    if path.endswith("agentStat/chart"):
        q.pop("applicationId")
    if "getApplicationStat" in path or "getWas" in path:
        q.pop("agentId", None)
    q.update(
        type="total",
        orderBy="timestamp",
        orderby="totalCount",
        count=100,
        isDesc="true",
        uri="/fixture",
        exceptionId=1,
        applicationType="JAVA",
        minElapsedTime=0,
        maxElapsedTime=10000,
        originTo=bounds["to"],
    )
    if "filterServerMap" not in path:
        q.pop("filter")
    if path in (
        "/api/applications",
        "/api/v2/services",
        "/api/configuration",
        "/api/user",
        "/api/userGroup",
    ):
        q = {}
    if "serverMap" in path or "statistics" in path or "getWas" in path:
        for k in ("agentId", "filter", "linkKey", "nodeKey"):
            q.pop(k, None)
    if "statistics/links" in path:
        q["linkKey"] = common["linkKey"]
    reads.append(("GET", path, q, None))
    if "getResponseTimeHistogramDataV2" in path:
        reads.append(
            (
                "POST",
                path,
                dict(**app, **bounds),
                {"fromApplications": [], "toApplications": []},
            )
        )
reads.append(
    (
        "GET",
        "/api/transaction/traceCallTree",
        {"traceId": fixture["trace"], "spanId": "11"},
        None,
    )
)
for target in ("agents", "applications"):
    reads.append(
        (
            "DELETE",
            "/api/admin/" + target,
            {
                "applicationName": "MissingReplayApp",
                "serviceTypeName": "JAVA",
                "agentId": "missing-replay",
                "password": "invalid",
            },
            None,
        )
    )
reads.append(
    (
        "POST",
        "/api/transactionmetadata",
        {},
        {"ApplicationName": application, "I0": fixture["trace"], "T0": t, "R0": 120},
    )
)
reads.append(
    ("POST", "/api/bind", {}, {"type": "sql", "metaData": "SELECT 1", "bind": "1"})
)
for path in ("histogramData", "serverHistogramData", "load/chart"):
    reads.append(
        (
            "POST",
            "/api/getNode/" + path,
            dict(**app, **bounds),
            {"fromApplications": [], "toApplications": []},
        )
    )
with (
    session(19991, fixture),
    session(29991, fixture),
    concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool,
):
    commands = [c for c in reads if "/command/" in c[1] or "/activeThread" in c[1]]
    results = list(pool.map(compare, [c for c in reads if c not in commands]))
    results.extend(map(compare, commands))
    events = next(r for r in results if r["path"] == "/api/getAgentEvents")
    if all(
        isinstance(events[key], list) and events[key] for key in ("reference", "actual")
    ):
        queries = tuple(
            dict(common, eventTimestamp=events[k][0]["eventTimestamp"])
            for k in ("reference", "actual")
        )
        results.append(compare(("GET", "/api/getAgentEvent", queries, None)))
name = "pair" + str(time.time_ns())[-9:]
for method, path, query, body in [
    (
        "POST",
        "/api/user",
        {},
        {
            "userId": name,
            "name": "Pair",
            "department": "team",
            "phoneNumber": "1234",
            "email": "pair@example.org",
        },
    ),
    ("GET", "/api/user", {"userId": name}, None),
    (
        "PUT",
        "/api/user",
        {},
        {
            "userId": name,
            "name": "Updated",
            "department": "team",
            "phoneNumber": "1234",
            "email": "pair@example.org",
        },
    ),
    ("GET", "/api/user", {"userId": name}, None),
    ("POST", "/api/userGroup", {}, {"id": name, "userId": name}),
    ("GET", "/api/userGroup/member", {"userGroupId": name}, None),
    ("POST", "/api/userGroup/member", {}, {"userGroupId": name, "memberId": name}),
    ("GET", "/api/userGroup/member", {"userGroupId": name}, None),
    ("DELETE", "/api/userGroup/member", {}, {"userGroupId": name, "memberId": name}),
    ("POST", "/api/v2/services", {}, {"serviceName": name}),
    ("GET", "/api/v2/services", {}, None),
    ("DELETE", "/api/v2/services/service", {"serviceName": name}, None),
    (
        "POST",
        "/api/otlp/metricData",
        {},
        dict(
            **{k: str(v) for k, v in bounds.items()},
            applicationName=application,
            metricGroupName="fixture",
            metricName="cpu",
            aggregationFunction="AVG",
            samplingInterval=10,
            chartType="line",
            primaryForFieldAndTagRelation="field",
            fieldNameList=["value"],
            tagGroupList=[],
        ),
    ),
    (
        "PATCH",
        "/api/otlp/metricDef/userDefined",
        {},
        {"applicationName": name, "appMetricDefinitionList": []},
    ),
    ("GET", "/api/otlp/metricDef/userDefined", {"applicationName": name}, None),
    ("DELETE", "/api/user", {}, {"userId": name}),
    ("GET", "/api/user", {"userId": name}, None),
    ("GET", "/api/insertAgentCount", {"agentCount": 1, "timestamp": t}, None),
    ("GET", "/api/selectLatestAgentCount", {}, None),
]:
    results.append(compare((method, path, query, body)))


def paired(method, path, query=None, body=None):
    java, rust = [path.format(**ids) for ids in keys]
    result = compare((method, (java, rust), query, body))
    result["path"] = path
    results.append(result)
    return [result["reference"], result["actual"]]


keys = [{}, {}]
presets = next(
    r["reference"] for r in results if r["path"] == "/api/alarm/template-presets"
)
item = next(
    rule
    for preset in presets
    for rule in preset["rules"]
    if rule["conditions"]["metric"] == "error_rate"
)
item = dict(item, name=item["name"]["en"], description=item["description"]["en"])
template = {"name": name, "items": [item]}
channel = {"channelName": name, "methodType": "EMAIL", "destination": name}
for kind, data in [("template", template), ("channel", channel)]:
    path = "/api/alarm/" + kind
    values = paired("POST", path, {}, data)
    for key, value in zip(keys, values):
        if isinstance(value, dict) and "id" in value:
            key[kind] = value["id"]
    if all(kind in key for key in keys):
        paired("GET", path + "/{" + kind + "}")
        paired("PUT", path + "/{" + kind + "}", {}, data)
selection = {"applicationName": application, "applicationType": "JAVA"}
if all("template" in key for key in keys):
    applications = "/api/alarm/template/{template}/applications"
    selection = {"applicationName": application, "applicationType": "JAVA"}
    values = paired("POST", applications, selection)
    for key, value in zip(keys, values):
        if isinstance(value, list) and value:
            key["rule"] = value[0]["id"]
    if all("rule" in key for key in keys):
        for suffix in ["", "/state", "/history"]:
            paired(
                "GET", "/api/alarm/rule/{rule}" + suffix, dict(**selection, **bounds)
            )
        paired("PATCH", "/api/alarm/rule/{rule}", selection, {"enabled": False})
    if all("channel" in key for key in keys):
        for kind in ["rule", "template"]:
            if all(kind in key for key in keys):
                path = "/api/alarm/channel/" + kind + "/{" + kind + "}"
                paired("POST", path + "/{channel}", selection)
                paired("GET", path, selection)
                paired("DELETE", path + "/{channel}", selection)
    paired("DELETE", applications, selection)
for kind in ["channel", "template"]:
    if all(kind in key for key in keys):
        paired("DELETE", "/api/alarm/" + kind + "/{" + kind + "}")
rule = dict(item, applicationName=application, applicationType="JAVA", enabled=True)
values = paired("POST", "/api/alarm/rule", {}, rule)
for key, value in zip(keys, values):
    if isinstance(value, dict) and "id" in value:
        key["direct"] = value["id"]
if all("direct" in key for key in keys):
    paired("GET", "/api/alarm/rule/{direct}", selection)
    paired("PUT", "/api/alarm/rule/{direct}", selection, rule)
    paired("DELETE", "/api/alarm/rule/{direct}", selection)
for prefix in ("/api/", "/api/application/"):
    rule = {
        "applicationId": application,
        "serviceType": "JAVA",
        "checkerName": "ERROR_RATE",
        "threshold": 99,
        "userGroupId": name,
        "notes": "fixture",
        "smsSend": False,
        "emailSend": False,
        "webhookSend": False,
    }
    hook = {
        "applicationId": application,
        "alias": name,
        "url": "https://sink.invalid/unused",
    }

    def crud(resource, data, with_hooks=False, prefix=prefix):
        route = prefix + resource
        write = route + ("/includeWebhooks" if with_hooks else "")
        key = "ruleId" if resource == "alarmRule" else resource + "Id"
        values = paired("POST", write, {}, data)
        if not all(isinstance(v, dict) and key in v for v in values):
            return None
        ids = [v[key] for v in values]
        records = [dict(data, **{key: value}) for value in ids]
        update = (
            records
            if not with_hooks
            else [dict(data, rule=dict(data["rule"], ruleId=value)) for value in ids]
        )
        paired("PUT", write, {}, tuple(update))
        return records

    hooks = crud("webhook", hook)
    rules = crud("alarmRule", rule)
    if rules:
        paired("GET", prefix + "alarmRule", {"applicationId": application})
        if hooks:
            body = tuple(
                {"ruleId": r["ruleId"], "webhookId": h["webhookId"]}
                for r, h in zip(rules, hooks)
            )
            values = paired("POST", prefix + "webhookSendInfo", {}, body)
            if all(isinstance(v, dict) and "webhookSendInfoId" in v for v in values):
                records = tuple(
                    dict(d, webhookSendInfoId=v["webhookSendInfoId"])
                    for d, v in zip(body, values)
                )
                paired("PUT", prefix + "webhookSendInfo", {}, records)
                paired("DELETE", prefix + "webhookSendInfo", {}, records)
        paired("DELETE", prefix + "alarmRule", {}, tuple(rules))
    combined = crud("alarmRule", {"rule": rule, "webhookIds": []}, True)
    if combined:
        paired(
            "DELETE",
            prefix + "alarmRule",
            {},
            tuple(dict(rule, ruleId=r["ruleId"]) for r in combined),
        )
    if hooks:
        paired("DELETE", prefix + "webhook", {}, tuple(hooks))
paired("DELETE", "/api/userGroup", {}, {"id": name})
endpoints = (
    Path(__file__).resolve().parents[2]
    / "web-frontend/src/main/v3/packages/ui/src/constants/EndPoints.ts"
)
ui_paths = {
    "/api" + s
    for s in re.findall(
        r"^export const .*?\$\{LOCAL_API_PATH\}([^\x60]+)",
        endpoints.read_text(),
        re.MULTILINE,
    )
}
missing = ui_paths - {r["path"] for r in results}
assert len(ui_paths) >= 69 and not missing, missing
counts = Counter(r["status"] for r in results)
summary = [
    "# Live comparison",
    "",
    f"{len(results)} requests, covering {len(ui_paths)} React endpoint paths including error cases.",
    "",
    "Java 4.0.1 and Lite, native fixture plus HTTP state transitions. Each row compares status and parsed response. Clock-only ignores numeric currentServerTime, collectorAcceptTime, lastStateUpdateTimestamp, eventTimestamp and date strings updatedAt and nextCheckAt. Order-only sorts map nodes and edges by key. ID-only ignores generated numeric number, id, templateId, templateItemId, ruleId, webhookId and webhookSendInfoId. Reference errors include expected negative tests and are never passes. IDs in braces refer to resources allocated by each backend.",
    "",
    ", ".join(f"{k} {v}" for k, v in sorted(counts.items())),
    "",
    "|Result|Java|Rust|Method|Path|",
    "|---|---|---|---|---|",
]
summary.extend("|{status}|{java}|{rust}|{method}|{path}|".format(**r) for r in results)
args.fixture.with_name("RESULTS.md").write_text("\n".join(summary) + "\n")
args.fixture.with_name("results.json").write_text(
    json.dumps(results, indent=2, ensure_ascii=False)
)
for case in results:
    print(case["status"], case["java"], case["rust"], case["method"], case["path"])
if args.strict and any(r["status"] != "equal" for r in results):
    raise SystemExit(1)
