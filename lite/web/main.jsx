import React from "react";
import { createRoot } from "react-dom/client";
import "../../web-frontend/src/main/v3/apps/web/src/i18n";
import "../../web-frontend/src/main/v3/apps/web/src/index.css";
import "../../web-frontend/src/main/v3/packages/ui/src/globals.css";
import { CallTreeCore } from "../../web-frontend/src/main/v3/packages/ui/src/components/Transaction/call-tree/CallTreeCore";
import "./lite.css";

function nativeEvents(span) {
  const events = [];
  for (const [groupIndex, group] of [span.data, ...span.chunks].entries()) {
    let start = group.key_time || span.start;
    let depth = 1;
    const stack = [];
    for (const event of group.span_event || []) {
      start += event.start_elapsed;
      depth = event.depth || depth;
      while (stack.length && stack.at(-1).depth >= depth) stack.pop();
      const id = span.id + "/" + groupIndex + "/" + events.length;
      events.push({
        id,
        parent: stack.at(-1)?.id || span.id,
        application: span.application,
        service: span.service,
        agent: span.agent,
        start,
        duration: event.end_elapsed,
        error: !!event.exception_info,
        name: event.method || "API " + event.api_id,
        data: event,
      });
      stack.push({ id, depth });
    }
  }
  return events;
}

function CallTree({ spans: source }) {
  const spans = source.flatMap((s) => [s, ...nativeEvents(s)]);
  const start = spans.reduce((min, s) => Math.min(min, s.start), Infinity);
  const end = spans.reduce((max, s) => Math.max(max, s.start + s.duration), 0);
  const rows = new Map(
    spans.map((s, index) => [
      s.id,
      {
        id: index + 1,
        title: s.name,
        applicationName: s.application,
        serviceName: s.service,
        agent: s.agent,
        agentName: s.agent,
        isMethod: true,
        isAuthorized: true,
        begin: s.start,
        end: s.start + s.duration,
        executeTime: s.start,
        elapsedTime: s.duration,
        elapsedTimeNanos: s.duration * 1e6,
        beginOffsetNanos: (s.start - start) * 1e6,
        endOffsetNanos: (s.start - start + s.duration) * 1e6,
        hasException: !!s.error,
        arguments: JSON.stringify(
          s.data.span?.attributes ?? s.data.annotation ?? [],
        ),
        tab: 0,
        subRows: [],
      },
    ]),
  );
  const roots = [];
  for (const s of spans) {
    const row = rows.get(s.id);
    let parent = rows.get(s.parent);
    let depth = 0;
    for (let ancestor = parent; ancestor; ancestor = ancestor.parent) {
      if (ancestor === row || ++depth > 128) {
        parent = null;
        break;
      }
    }
    if (parent) {
      row.parentId = parent.id;
      Object.defineProperty(row, "parent", { value: parent });
      parent.subRows.push(row);
    } else roots.push(row);
  }
  const flat = [];
  function visit(row, depth) {
    row.tab = depth;
    row.hasChild = !!row.subRows.length;
    flat.push(row);
    row.subRows.sort((a, b) => a.begin - b.begin);
    let covered = row.begin;
    let self = row.elapsedTime;
    for (const child of row.subRows) {
      self -= Math.max(
        0,
        Math.min(row.end, child.end) - Math.max(covered, child.begin),
      );
      covered = Math.max(covered, child.end);
      visit(child, depth + 1);
    }
    row.executionMilliseconds = Math.max(0, self);
    row.executionNanos = row.executionMilliseconds * 1e6;
  }
  roots.forEach((row) => visit(row, 0));
  return (
    <div className="tree">
      <CallTreeCore
        data={roots}
        mapData={flat}
        metaData={{
          callStackStart: start,
          callStackEnd: end,
          callTreeTimelineDurationNanos: Math.max(1, (end - start) * 1e6),
        }}
      />
    </div>
  );
}

function metricValue(row) {
  if (row.value != null) return row.value;
  const point = row.data?.point;
  if (row.name !== "agent.stat")
    return point?.count == null ? "—" : point.count + " samples";
  const cpu = point.cpu_load?.jvm_cpu_load;
  const heap = point.gc?.jvm_memory_heap_used;
  const avg = point.response_time?.avg;
  const fields = [];
  if (cpu >= 0) fields.push("CPU " + (cpu * 100).toFixed(2) + "%");
  if (heap >= 0) fields.push("Heap " + (heap / 1048576).toFixed(1) + " MiB");
  if (avg >= 0) fields.push("Avg " + avg + " ms");
  return fields.join(" · ") || "—";
}

function App() {
  const [tab, setTab] = React.useState("traces");
  const [url, setUrl] = React.useState("/api/traces");
  const [rows, setRows] = React.useState([]);
  const [detail, setDetail] = React.useState(null);
  const [error, setError] = React.useState("");
  const [live, setLive] = React.useState(true);
  const [revision, refresh] = React.useReducer((n) => n + 1, 0);
  React.useEffect(() => {
    const controller = new AbortController();
    setError("");
    setRows([]);
    setDetail(null);
    let timer;
    const isDetail = url.startsWith("/api/traces/");
    async function load() {
      try {
        const response = await fetch(url, { signal: controller.signal });
        if (!response.ok)
          throw Error("Request failed (" + response.status + ")");
        const data = await response.json();
        if (controller.signal.aborted) return;
        setError("");
        if (isDetail) setDetail(data);
        else setRows(data);
      } catch (e) {
        if (!controller.signal.aborted) setError(e.message);
      } finally {
        if (live && !isDetail && !controller.signal.aborted)
          timer = setTimeout(load, 3000);
      }
    }
    load();
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [url, revision, live]);
  const [list, setList] = React.useState("/api/traces");
  function browse(path) {
    setList(path);
    setUrl(path);
    refresh();
  }
  return (
    <main>
      <header>
        <strong>
          Pinpoint <span>Lite</span>
        </strong>
        {["traces", "metrics", "logs"].map((t) => (
          <button
            key={t}
            aria-current={t === tab}
            onClick={() => {
              setRows([]);
              setTab(t);
              browse("/api/" + t);
            }}
          >
            {t}
          </button>
        ))}
      </header>
      <section hidden={!!detail}>
        <form
          key={tab}
          onSubmit={(e) => {
            e.preventDefault();
            const params = new URLSearchParams();
            for (const [key, value] of new FormData(e.target))
              if (value)
                params.set(
                  key,
                  key === "from" || key === "to"
                    ? new Date(value).getTime()
                    : value,
                );
            browse("/api/" + tab + "?" + params);
          }}
        >
          <input name="service" aria-label="Service" placeholder="Service" />
          <input
            name="q"
            aria-label="Search"
            placeholder={
              tab === "traces"
                ? "Operation or trace ID"
                : tab === "logs"
                  ? "Log message"
                  : "Metric name"
            }
          />
          <input type="datetime-local" name="from" aria-label="From" />
          <input type="datetime-local" name="to" aria-label="To" />
          {tab === "traces" && (
            <label>
              <input type="checkbox" name="error" value="true" /> Errors
            </label>
          )}
          {tab === "logs" && (
            <select name="severity" aria-label="Minimum severity">
              <option value="">All levels</option>
              <option value="13">Warn+</option>
              <option value="17">Error+</option>
            </select>
          )}
          <button>Search</button>
          <label>
            <input
              type="checkbox"
              checked={live}
              onChange={(e) => setLive(e.target.checked)}
            />{" "}
            Live · 3s
          </label>
        </form>
        {error && (
          <p role="alert">
            {error} <button onClick={() => browse(list)}>Return</button>
          </p>
        )}
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Service</th>
              {tab === "traces" && <th>Spans</th>}
              <th>
                {tab === "traces"
                  ? "Operation"
                  : tab === "metrics"
                    ? "Metric"
                    : "Message"}
              </th>
              <th>
                {tab === "traces"
                  ? "Duration"
                  : tab === "metrics"
                    ? "Value"
                    : "Severity"}
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={tab === "traces" ? r.trace : r.id}>
                <td>{new Date(r.start).toLocaleString()}</td>
                <td>{r.service}</td>
                {tab === "traces" && <td>{r.count}</td>}
                <td>
                  {tab === "traces" ? (
                    <button
                      className="link"
                      onClick={() =>
                        setUrl("/api/traces/" + encodeURIComponent(r.trace))
                      }
                    >
                      {r.error ? (
                        <span style={{ color: "#be3030" }}>Error · </span>
                      ) : (
                        ""
                      )}
                      {r.name || r.trace}
                    </button>
                  ) : (
                    <details>
                      <summary>{r.name}</summary>
                      <pre>{JSON.stringify(r.data, null, 2)}</pre>
                      {r.trace && (
                        <button
                          className="link"
                          onClick={() =>
                            setUrl("/api/traces/" + encodeURIComponent(r.trace))
                          }
                        >
                          View trace
                        </button>
                      )}
                    </details>
                  )}
                </td>
                <td>
                  {tab === "traces"
                    ? r.duration.toFixed(2) + " ms"
                    : tab === "metrics"
                      ? metricValue(r)
                      : r.value}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {!rows.length && !error && (
          <p>No matching {tab}. Submit a search to refresh.</p>
        )}
      </section>
      {detail && (
        <section>
          <button className="link" onClick={() => setUrl(list)}>
            ← Back
          </button>
          <h1>Call Tree</h1>
          <code>{detail.trace}</code>
          <CallTree spans={detail.spans} />
          <h2>Related logs ({detail.logs.length})</h2>
          {detail.logs.map((l, i) => (
            <p key={i}>
              {l.service} · {l.name}
            </p>
          ))}
          <details>
            <summary>Span details</summary>
            <pre>{JSON.stringify(detail.spans, null, 2)}</pre>
          </details>
        </section>
      )}
    </main>
  );
}
createRoot(document.getElementById("root")).render(<App />);
