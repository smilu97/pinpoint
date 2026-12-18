use super::*;

pub(super) fn date(t: i64) -> String {
    DateTime::from_timestamp_millis(t)
        .unwrap()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn chart(v: &Value, times: &[i64], statistics: bool) -> Value {
    let (title, name, unit, keys) = if statistics {
        (
            "Load Avg & Max",
            "loadStatistics",
            "ms",
            &["Avg", "Max"][..],
        )
    } else {
        ("Load", "load", "count", &BINS[..])
    };
    let values: Vec<_> = v["timeSeriesHistogram"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| keys.contains(&s["key"].as_str().unwrap_or("")))
        .map(|s| json!({"fieldName":s["key"],"tags":[],"values":s["values"]}))
        .collect();
    json!({"title":title,"timestamp":times,"metricValueGroups":[{"groupName":name,"unit":unit,"chartType":"area-step","metricValues":values}]})
}

fn summary(key: &str, v: &Value, times: &[i64]) -> Value {
    json!({"key":key,"histogram":v["histogram"],"apdexScore":v["apdex"],"loadStatisticsChart":chart(v,times,true),"loadChart":chart(v,times,false),"responseSummary":v["responseStatistics"]})
}

pub(super) fn pairs(series: &mut Value, times: &[i64], sparse: bool) {
    for field in series.as_array_mut().into_iter().flatten() {
        let Some(values) = field["values"].as_array_mut() else {
            continue;
        };
        let mut entries = vec![];
        for (i, v) in values.drain(..).enumerate() {
            if !sparse || !v.is_null() {
                entries.push(json!([times[i], v]));
            }
        }
        *values = entries;
    }
}

pub(super) fn view(
    path: &str,
    key: &str,
    node: &Node,
    v: &mut Value,
    times: &[i64],
    step: i64,
) -> Option<Value> {
    if path.ends_with("/apdexScore/chart") {
        let first = times[0];
        let last = *times.last().unwrap();
        let range =
            |to| json!({"from":first,"to":to,"fromDateTime":date(first),"toDateTime":date(to)});
        let scores = node.stats.slots(times.len());
        let mut points = vec![];
        let agents: Vec<_> = node
            .agents
            .iter()
            .map(|(a, s)| (a, s.slots(times.len())))
            .collect();
        for (i, t) in times.iter().enumerate() {
            if path.contains("getAgentStat") {
                points.push(json!({"timestamp":t,"value":scores[i],"doubleValue":scores[i]}));
            } else {
                let mut valid: Vec<_> = agents
                    .iter()
                    .filter(|(_, s)| s[i] >= 0.)
                    .map(|(id, s)| (id.as_str(), s[i]))
                    .collect();
                valid.sort_by(|a, b| a.1.total_cmp(&b.1));
                let (minid, min) = valid.first().copied().unwrap_or(("unknown_agent_id", -1.));
                let (maxid, max) = valid.last().copied().unwrap_or(("unknown_agent_id", -1.));
                let avg = if valid.is_empty() {
                    -1.
                } else {
                    valid.iter().map(|v| v.1).sum::<f64>() / valid.len() as f64
                };
                points.push(json!({"timestamp":t,"agentIdForMin":minid,"agentIdForMax":maxid,"yvalForAvg":avg,"yvalForMin":min,"yvalForMax":max}));
            }
        }
        return Some(
            json!({"charts":{"timeWindow":{"windowSlotSize":step,"windowRangeCount":times.len(),"timeseriesWindows":times,"windowRange":range(last),"windowSlotRange":range(last+step)},"charts":{"APDEX_SCORE":{"points":points}}}}),
        );
    }
    if path.ends_with("/getResponseTimeHistogramData") {
        let mut series = json!({});
        for (name, stats) in &node.agents {
            let mut data = stats.view(times.len())["timeSeriesHistogram"].take();
            for field in data.as_array_mut().unwrap() {
                for (i, x) in field["values"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .enumerate()
                {
                    if !stats.series.contains_key(&i) {
                        *x = Value::Null;
                    }
                }
            }
            pairs(&mut data, times, true);
            series[name] = data;
        }
        return Some(json!({"summary":v["agentHistogram"],"timeSeries":series}));
    }
    if path.ends_with("/getResponseTimeHistogramDataV2") {
        pairs(&mut v["timeSeriesHistogram"], times, false);
        for field in v["agentTimeSeriesHistogram"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            pairs(field, times, false);
        }
    }
    if path.ends_with("/serverHistogramData") {
        let list: Vec<_> = node
            .agents
            .iter()
            .map(|(name, stats)| summary(name, &stats.view(times.len()), times))
            .collect();
        return Some(json!({"key":key,"serverList":v["serverList"],"serverHistogramList":list}));
    }
    if path.ends_with("/chart") {
        return Some(chart(v, times, path.contains("/loadStatistics/")));
    }
    if path.ends_with("/histogramData") {
        return Some(summary(key, v, times));
    }
    if path.ends_with("/histogram") {
        return Some(v["histogram"].take());
    }
    if path.ends_with("/responseStatistics") {
        return Some(v["responseStatistics"].take());
    }
    None
}
