use super::*;
use curl::easy::{Easy, List};
use std::time::Duration;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Targets {
    webhooks: Vec<String>,
    email: Option<String>,
    sms: Option<String>,
    smtp: Option<Smtp>,
}
impl Targets {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        let targets: Self = serde_json::from_str(
            &std::env::var("PINPOINT_NOTIFICATION_TARGETS").unwrap_or_else(|_| "{}".into()),
        )?;
        for url in targets
            .webhooks
            .iter()
            .chain(&targets.email)
            .chain(&targets.sms)
        {
            let uri = url
                .parse::<axum::http::Uri>()
                .map_err(|_| anyhow::anyhow!("invalid notification URL"))?;
            anyhow::ensure!(
                !url.contains(['@', '#', '\\'])
                    && uri.host().is_some()
                    && (uri.scheme_str() == Some("https")
                        || uri.scheme_str() == Some("http")
                            && matches!(uri.host(), Some("127.0.0.1" | "[::1]"))),
                "use HTTPS or loopback HTTP for notification targets"
            );
        }
        anyhow::ensure!(
            targets.email.is_none() || targets.smtp.is_none(),
            "choose one email transport"
        );
        if let Some(smtp) = &targets.smtp {
            anyhow::ensure!(
                smtp.port > 0
                    && !smtp.host.is_empty()
                    && smtp.from.parse::<lettre::message::Mailbox>().is_ok(),
                "invalid SMTP configuration"
            );
            anyhow::ensure!(
                smtp.username.is_none() || std::env::var("PINPOINT_SMTP_PASSWORD").is_ok(),
                "SMTP password required"
            );
        }
        Ok(targets)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Smtp {
    host: String,
    port: u16,
    from: String,
    username: Option<String>,
}
impl Smtp {
    fn send(&self, content: &Value) -> anyhow::Result<()> {
        use lettre::{
            message::{header::ContentType, Mailbox},
            transport::smtp::authentication::Credentials,
            Message, SmtpTransport, Transport,
        };
        let mut mail = Message::builder().from(self.from.parse()?);
        for recipient in content["recipients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str()?.parse::<Mailbox>().ok())
        {
            mail = mail.to(recipient);
        }
        let subject = content["title"]
            .as_str()
            .unwrap_or("")
            .replace(['\r', '\n'], " ");
        let body = content["body"]
            .as_str()
            .unwrap_or("")
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let message = mail
            .subject(subject)
            .header(ContentType::TEXT_HTML)
            .body(format!("<html><body><pre>{body}</pre></body></html>"))?;
        let mut relay = if self.host == "127.0.0.1" && self.username.is_none() {
            SmtpTransport::builder_dangerous(&self.host)
        } else if self.port == 465 {
            SmtpTransport::relay(&self.host)?
        } else {
            SmtpTransport::starttls_relay(&self.host)?
        };
        if let Some(user) = &self.username {
            relay = relay.credentials(Credentials::new(
                user.clone(),
                std::env::var("PINPOINT_SMTP_PASSWORD")?,
            ));
        }
        relay
            .port(self.port)
            .timeout(Some(Duration::from_secs(10)))
            .build()
            .send(&message)?;
        Ok(())
    }
}

fn render(s: &str, rule: &Value, time: &str, results: &[Value]) -> String {
    let mut text = s.replace("${fired_at}", time);
    for (k, field) in [
        ("name", "name"),
        ("severity", "severity"),
        ("description", "description"),
        ("application_name", "applicationName"),
        ("service_name", "serviceName"),
        ("template_name", "templateName"),
        ("data_source", "dataSource"),
    ] {
        text = text.replace(&format!("${{{k}}}"), rule[field].as_str().unwrap_or(""));
    }
    if let Some(r) = results.first() {
        for key in ["value", "op", "threshold", "metric"] {
            text = text.replace(&format!("${{{key}}}"), &display(&r[key]));
        }
    }
    let summary = results
        .iter()
        .map(|r| format!("{}: {}", display(&r["metric"]), display(&r["value"])))
        .collect::<Vec<_>>()
        .join(", ");
    text = text
        .replace("${metrics}", &summary)
        .replace("${check_interval}", &interval(rule));
    for r in results {
        if let Some(metric) = r["metric"].as_str() {
            text = text.replace(&format!("${{{metric}}}"), &r["value"].to_string());
        }
    }
    text
}
fn display(v: &Value) -> String {
    if let Some(n) = v.as_f64() {
        return ((n * 100.).round() / 100.).to_string();
    }
    v.as_str().unwrap_or("").to_string()
}
fn interval(rule: &Value) -> String {
    rule["checkIntervalSec"]
        .as_i64()
        .map(|t| format!("{t}s"))
        .unwrap_or_default()
}
fn default_body(rule: &Value, results: &[Value], time: &str, slack: bool, plain: bool) -> String {
    use std::fmt::Write;
    let bold = |text: &str| {
        if slack {
            format!("*{text}*")
        } else {
            text.to_owned()
        }
    };
    let code = |text: &str| {
        if slack {
            format!("`{text}`")
        } else {
            text.to_owned()
        }
    };
    let mut body = String::new();
    if slack {
        let emoji = match rule["severity"].as_str() {
            Some("CRITICAL") => "🚨",
            Some("WARNING") => "⚠️",
            _ => "🔔",
        };
        body = format!(
            "{emoji} *[{}]* *[{}]* {}\n\n",
            display(&rule["severity"]),
            display(&rule["applicationName"]),
            display(&rule["name"])
        );
    }
    let mut fields = [
        ("📝", "Description:", "description"),
        ("🌐", "Service:", "serviceName"),
        ("📦", "Application:", "applicationName"),
        ("📊", "Data Source:", "dataSource"),
    ];
    if plain {
        fields.rotate_left(1);
    }
    for (icon, label, k) in fields {
        let value = display(&rule[k]);
        if k == "description" && value.trim().is_empty() {
            continue;
        }
        if plain {
            writeln!(body, "{label} {value}").unwrap();
        } else {
            writeln!(body, "• {icon} {} {value}", bold(label)).unwrap();
        }
    }
    if plain {
        body.push_str("Conditions:\n");
    } else {
        writeln!(body, "\n• 🔍 {}", bold("Conditions:")).unwrap();
    }
    for r in results {
        if plain {
            write!(
                body,
                "  {}: {}",
                display(&r["metric"]),
                display(&r["value"])
            )
            .unwrap();
        } else {
            write!(
                body,
                "    └ {} : {}",
                code(&display(&r["metric"])),
                display(&r["value"])
            )
            .unwrap();
        }
        if let Some(op) = r["op"].as_str() {
            write!(
                body,
                " ({}{op} {}",
                if plain { "condition: " } else { "" },
                display(&r["threshold"])
            )
            .unwrap();
            if let Some(secs) = r["window_sec"].as_i64() {
                write!(body, ", window: {secs}s").unwrap();
            }
            body.push(')');
        }
        body.push('\n');
    }
    if let Some(filters) = rule["filters"].as_array().filter(|v| !v.is_empty()) {
        if plain {
            body.push_str("Filters:\n");
        } else {
            writeln!(body, "\n• 🚫 {}", bold("Filters:")).unwrap();
        }
        for f in filters {
            if plain {
                writeln!(
                    body,
                    "  {} {} {}",
                    display(&f["key"]),
                    display(&f["op"]),
                    display(&f["value"])
                )
                .unwrap();
                continue;
            }
            writeln!(
                body,
                "    └ {} {} [{}]",
                code(&display(&f["key"])),
                display(&f["op"]),
                display(&f["value"])
            )
            .unwrap();
        }
    }
    if plain {
        return format!("{body}Check interval: {}\nFired at: {time}", interval(rule));
    }
    write!(
        body,
        "\n• ⏱️ {} {}\n• 🕒 {} {time}",
        bold("Check Interval:"),
        interval(rule),
        bold("Fired At:")
    )
    .unwrap();
    body
}

fn prepare(rule: &Value, channel: &Value, time: &str, results: &[Value]) -> Value {
    let cfg = &channel["config"];
    let custom = |k: &str| cfg[k].as_str().filter(|s| !s.trim().is_empty());
    let title = render(
        custom("title").unwrap_or(if rule["templateName"].is_string() {
            "[${severity}][${application_name}][${template_name}] ${name}"
        } else {
            "[${severity}][${application_name}] ${name}"
        }),
        rule,
        time,
        results,
    );
    let slack = channel["methodType"] == "WEBHOOK"
        && cfg["format"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("SLACK"));
    let body = match custom("template") {
        Some(template) => render(template, rule, time, results),
        None => default_body(
            rule,
            results,
            time,
            slack,
            channel["methodType"] != "WEBHOOK",
        ),
    };
    if channel["methodType"] == "SMS" {
        return json!({"title":title,"body":body,"content":format!("{title}\n{body}")});
    }
    if slack {
        let text = if custom("template").is_none() && custom("title").is_none() {
            body
        } else {
            format!("{title}\n{body}")
        };
        return json!({"text":text});
    }
    json!({"title":title,"body":body})
}

pub(super) fn enqueue(
    c: &Connection,
    svc: &str,
    rule: &Value,
    hid: i64,
    t: i64,
    results: &[Value],
) -> anyhow::Result<usize> {
    let mut channels = vec![];
    if let Some(old) = rule.get("legacy") {
        for (flag, method) in [("emailSend", "EMAIL"), ("smsSend", "SMS")] {
            if old[flag] == true {
                channels.push(json!({"methodType":method,"destination":old["userGroupId"]}));
            }
        }
        if old["webhookSend"] == true {
            let bindings = load(c, svc, "webhookSendInfo")?;
            for w in load(c, svc, "webhook")? {
                if old["webhookIds"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&w["webhookId"]))
                    || bindings
                        .iter()
                        .any(|b| b["ruleId"] == old["ruleId"] && b["webhookId"] == w["webhookId"])
                {
                    channels.push(json!({"methodType":"WEBHOOK","destination":w["url"]}));
                }
            }
        }
    } else {
        for ch in load(c, svc, "channel")? {
            let linked =
                |kind: &str, id: &Value| find(c, svc, "link", &format!("{kind}/{id}/{}", ch["id"]));
            if linked("rule", &rule["id"])?.is_some()
                || linked("template", &rule["templateId"])?.is_some()
            {
                channels.push(ch);
            }
        }
    }
    for ch in &channels {
        let time = DateTime::from_timestamp_millis(t)
            .unwrap()
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string();
        let content = prepare(rule, ch, &time, results);
        c.execute("INSERT INTO notification_outbox(service,rule,history,method,destination,content,due) VALUES(?,?,?,?,?,?,?)",
            params![svc,rule["id"].as_i64(),hid,ch["methodType"].as_str().unwrap_or(""),ch["destination"].as_str().unwrap_or(""),content.to_string(),t])?;
    }
    Ok(channels.len())
}

struct Job {
    id: i64,
    svc: String,
    rule: i64,
    history: i64,
    method: String,
    destination: String,
    content: Value,
    attempt: usize,
}
fn claim(c: &Connection, t: i64) -> anyhow::Result<Option<Job>> {
    let mut st = c.prepare(
        "UPDATE notification_outbox SET due=?1+60000,attempt=attempt+1 WHERE id=(
        SELECT id FROM notification_outbox WHERE due<=?1 ORDER BY due,id LIMIT 1)
        RETURNING id,service,rule,history,method,destination,content,attempt",
    )?;
    let mut rows = st.query([t])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let mut job = Job {
        id: r.get(0)?,
        svc: r.get(1)?,
        rule: r.get(2)?,
        history: r.get(3)?,
        method: r.get(4)?,
        destination: r.get(5)?,
        content: serde_json::from_str(&r.get::<_, String>(6)?)?,
        attempt: r.get(7)?,
    };
    if matches!(job.method.as_str(), "EMAIL" | "SMS") {
        let field = if job.method == "EMAIL" {
            "email"
        } else {
            "phoneNumber"
        };
        let mut addresses = std::collections::BTreeSet::new();
        for m in load(c, "", "member")? {
            if m["userGroupId"] != job.destination {
                continue;
            }
            if let Some(user) = find(c, "", "user", m["memberId"].as_str().unwrap_or(""))? {
                if let Some(addr) = user[field]
                    .as_str()
                    .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))
                {
                    addresses.insert(addr.to_owned());
                }
            }
        }
        job.content["recipients"] = json!(addresses);
    }
    Ok(Some(job))
}
fn post(url: &str, content: &Value) -> Result<u32, curl::Error> {
    let mut client = Easy::new();
    client.url(url)?;
    client.proxy("")?;
    client.follow_location(false)?;
    client.timeout(Duration::from_secs(10))?;
    client.connect_timeout(Duration::from_secs(3))?;
    let mut headers = List::new();
    headers.append("Content-Type: application/json")?;
    client.http_headers(headers)?;
    client.post_fields_copy(content.to_string().as_bytes())?;
    client.write_function(|s| Ok(s.len()))?;
    client.perform()?;
    client.response_code()
}
fn send(targets: &Targets, j: &Job) -> u32 {
    if j.content["recipients"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return 204;
    }
    if j.attempt > 5 {
        return 422;
    }
    if let ("EMAIL", Some(smtp)) = (j.method.as_str(), targets.smtp.as_ref()) {
        return if smtp.send(&j.content).is_ok() {
            200
        } else {
            0
        };
    }
    let url = match j.method.as_str() {
        "WEBHOOK" => targets.webhooks.iter().find(|s| **s == j.destination),
        "EMAIL" => targets.email.as_ref(),
        "SMS" => targets.sms.as_ref(),
        _ => None,
    };
    let Some(url) = url else { return 403 };
    post(url, &j.content).unwrap_or(0)
}
fn finish(c: &Connection, job: Job, status: u32, t: i64) -> anyhow::Result<()> {
    let ok = (200..300).contains(&status);
    let retry = status == 0 || matches!(status, 408 | 429 | 500..=599);
    if !ok && retry && job.attempt < 5 {
        let delay = [60, 300, 900, 3600][job.attempt - 1];
        c.execute(
            "UPDATE notification_outbox SET due=? WHERE id=? AND attempt=?",
            params![t + delay * 1000, job.id, job.attempt],
        )?;
        return Ok(());
    }
    if c.execute(
        "DELETE FROM notification_outbox WHERE id=? AND attempt=?",
        params![job.id, job.attempt],
    )? == 0
    {
        return Ok(());
    }
    let key = job.rule.to_string();
    let kind = format!("history/{key}");
    let id = job.history.to_string();
    if let Some(mut row) = find(c, &job.svc, &kind, &id)? {
        let mut context: Value = serde_json::from_str(row["context"].as_str().unwrap_or("{}"))?;
        let n = &mut context["notification"];
        let field = if ok { "sent" } else { "failed" };
        n[field] = json!(n[field].as_u64().unwrap_or(0) + 1);
        n["pending"] = json!(n["pending"].as_u64().unwrap_or(0).saturating_sub(1));
        row["context"] = json!(context.to_string());
        put(c, &job.svc, &kind, &id, &row)?;
        if ok {
            if let Some(mut state) = find(c, &job.svc, "state", &key)? {
                state["lastNotifiedAt"] = json!(stamp(t));
                put(c, &job.svc, "state", &key, &state)?;
            }
        }
    }
    Ok(())
}
pub(super) async fn dispatch(db: &Db, targets: std::sync::Arc<Targets>) -> anyhow::Result<bool> {
    let Some(job) = db.write(|c| claim(c, now())).await? else {
        return Ok(false);
    };
    let (job, status) = tokio::task::spawn_blocking(move || {
        let status = send(&targets, &job);
        (job, status)
    })
    .await?;
    db.write(move |c| finish(c, job, status, now())).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn outbox_delivery_retry_and_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("delivery.db");
        let db = Db::open(path.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/notify", listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(4);
        let app = axum::Router::new().route(
            "/notify",
            axum::routing::post(move |Json(payload): Json<Value>| async move {
                tx.send(payload).await.unwrap();
                StatusCode::ACCEPTED
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let targets = Arc::new(Targets {
            webhooks: vec![url.clone()],
            email: Some(url.clone()),
            sms: Some(url.clone()),
            smtp: None,
        });
        db.write(move|c|{
            put(c,"","member","group",&json!({"userGroupId":"team","memberId":"a"}))?;
            put(c,"","user","a",&json!({"email":"test@example.invalid","phoneNumber":"0000"}))?;
            for (id,method,dest) in [(1,"WEBHOOK",url.as_str()),(2,"EMAIL","team"),(3,"SMS","team"),(4,"WEBHOOK","https://example.invalid/forbidden")]{
                put(c,"shop","channel",&id.to_string(),&json!({"id":id,"methodType":method,"destination":dest,"config":{"template":"alert"}}))?;
                put(c,"shop","link",&format!("rule/5/{id}"),&json!(true))?;
            }
            let rule=json!({"id":5,"dataSource":"APPLICATION_RESPONSE","applicationName":"Orders","severity":"CRITICAL","name":"Errors",
                "conditions":{"metric":"total_count","op":">=","threshold":0},"actionIntervalSec":120});
            check(c,"shop",&rule,100000)?;
            check(c,"shop",&rule,110000)?;
            assert_eq!(load(c,"shop","history/5")?.len(),1);
            let job=claim(c,110000)?.unwrap();
            finish(c,job,429,110000)?;
            assert_eq!(c.query_row("SELECT due FROM notification_outbox WHERE attempt=1",[],|r|r.get::<_,i64>(0))?,170000);
            Ok(())
        }).await.unwrap();
        drop(db);
        let db = Db::open(path).unwrap();
        for _ in 0..4 {
            assert!(dispatch(&db, targets.clone()).await.unwrap());
        }
        assert!(!dispatch(&db, targets).await.unwrap());
        let mut messages = vec![];
        while let Ok(v) = rx.try_recv() {
            messages.push(v);
        }
        assert_eq!(messages.len(), 3);
        assert!(messages
            .iter()
            .any(|m| m["recipients"] == json!(["test@example.invalid"])));
        assert!(messages.iter().any(|m| m["recipients"] == json!(["0000"])));
        assert!(messages.contains(&json!({"title":"[CRITICAL][Orders] Errors","body":"alert"})));
        db.read(|c| {
            let row = &load(c, "shop", "history/5")?[0];
            let ctx: Value = serde_json::from_str(row["context"].as_str().unwrap())?;
            assert_eq!(ctx["notification"]["pending"], 0);
            assert_eq!(ctx["notification"]["failed"], 1);
            assert_eq!(ctx["notification"]["sent"], 3);
            Ok(())
        })
        .await
        .unwrap();
        server.abort();
    }

    #[test]
    fn sends_email_to_loopback_smtp() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let receiver = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            client.write_all(b"220 localhost\r\n").unwrap();
            let mut data = false;
            let mut message = String::new();
            for line in BufReader::new(client.try_clone().unwrap()).lines() {
                let line = line.unwrap();
                if data && line != "." {
                    message.push_str(&line);
                    continue;
                }
                if line == "DATA" {
                    data = true;
                    client.write_all(b"354 Start input\r\n").unwrap();
                } else if line == "QUIT" {
                    client.write_all(b"221 Bye\r\n").unwrap();
                    break;
                } else {
                    data = false;
                    client.write_all(b"250 OK\r\n").unwrap();
                }
            }
            message
        });
        let smtp = Smtp {
            host: "127.0.0.1".into(),
            port,
            from: "lite@example.invalid".into(),
            username: None,
        };
        smtp.send(
            &json!({"recipients":["tester@example.invalid"],"title":"Alert","body":"details"}),
        )
        .unwrap();
        let message = receiver.join().unwrap();
        assert!(message.contains("Subject: Alert"));
        assert!(message.contains("Content-Type: text/html"));
        assert!(message.contains("tester@example.invalid"));
    }
}

#[cfg(test)]
#[path = "compare.rs"]
mod compare;
