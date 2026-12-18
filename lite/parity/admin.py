"""Exercise password-protected operations on a fresh, disposable pair of agents."""

import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

password = os.environ["PINPOINT_ADMIN_PASSWORD"]
if not password:
    raise SystemExit("Set a temporary admin password on both lab servers")
fixture = json.loads(
    subprocess.check_output([sys.executable, Path(__file__).with_name("feed.py")])
)
app, agent = fixture["application"], fixture["agent"]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


client = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


def check(path, status=200, method="GET", **params):
    if path.startswith("admin/"):
        params.setdefault("password", password)
    query = urllib.parse.urlencode({k: v for k, v in params.items() if v is not None})
    values = []
    for port in (18080, 28080):
        request = urllib.request.Request(
            f"http://127.0.0.1:{port}/api/{path}?{query}",
            method=method,
            headers={"Accept-Language": "ko-KR"},
        )
        try:
            with client.open(request, timeout=8) as response:
                assert response.status == status, path
                raw = response.read()
                values.append(raw if method == "DELETE" else json.loads(raw))
        except urllib.error.HTTPError as exc:
            assert exc.code == status, (path, port, exc.code)
            value = json.load(exc)
            values.append([value[k] for k in ("title", "status", "detail")])
    assert values[0] == values[1], path
    print(method, path, status)
    return values[0]


time.sleep(2)
check("admin/agentIdMap", 400, password=None)
check("admin/agentIdMap", 403, password="invalid" if password != "invalid" else "other")
assert agent in check("admin/agentIdMap")
check("admin/getInactiveAgents", 500, applicationName=app, durationDays=1)
check("admin/getInactiveAgents", applicationName=app)
target = {"applicationName": app, "serviceTypeName": "JAVA"}
assert check("admin/agents", method="DELETE", agentId=agent, **target) == b"OK"
check("agents", 400, applicationName=app)
assert check("agents", **target) == []
assert check("admin/applications", method="DELETE", **target) == b"OK"
assert all(item["applicationName"] != app for item in check("applications"))
