use serde_json::{json, Value};
use snet_protocol::history::{load_hdb_series, locate_hdb, query_grid};
use std::path::Path;

pub fn plot(
    root: &Path,
    series: &[(u8, u16, String, String)],
    from: i64,
    to: i64,
    data: Option<&str>,
    events: &[Value],
) -> Result<Value, String> {
    if from >= to || to.checked_sub(from).is_none_or(|n| n > 366 * 86400) {
        return Err("invalid time range (maximum 366 days)".into());
    }
    if series.len() > 128 || events.len() > 10000 {
        return Err("too many series or events".into());
    }
    if data.is_some_and(|s| {
        s.len() != 6 || !s.starts_with("Data") || !s.as_bytes()[4..].iter().all(u8::is_ascii_digit)
    }) {
        return Err("data must be a DataNN folder name".into());
    }
    let location = locate_hdb(root, data)
        .map_err(|e| e.to_string().replace(&*root.to_string_lossy(), "<project>"))?;
    let keys: Vec<_> = series.iter().map(|s| (s.0, s.1)).collect();
    let loaded = load_hdb_series(&location.files, Some(&keys), Some(from), Some(to));
    let step = ((to - from + 1999) / 2000).max(1);
    let mut result = Vec::new();
    for (station, index, tag, unit) in series {
        let mut points = Vec::new();
        if let Some(s) = loaded.series.get(&(*station, *index)) {
            let grid = query_grid(s, from, to, step, 2001).map_err(|e| e.to_string())?;
            let mut last_span = None;
            for p in grid {
                let index = s.spans.partition_point(|sp| sp.end < p.time);
                let span = s.spans.get(index).filter(|sp| p.time >= sp.start);
                if span.is_none() || !p.value.is_finite() {
                    if last_span.take().is_some() {
                        points.push(Value::Null);
                    }
                    continue;
                }
                if let Some(previous) = last_span {
                    if (previous..index).any(|i| {
                        let a = &s.spans[i];
                        let b = &s.spans[i + 1];
                        b.start.saturating_sub(a.end) > a.dt.max(b.dt)
                    }) {
                        points.push(Value::Null);
                    }
                }
                points.push(json!([p.time, p.value]));
                last_span = Some(index);
            }
        }
        result.push(
            json!({"station":station,"packed_index":index,"tag":tag,"unit":unit,"points":points}),
        );
    }
    let events: Vec<_> = events
        .iter()
        .filter(|e| e["time_ms"].is_i64() && e["label"].is_string())
        .collect();
    Ok(
        json!({"schema_version":1,"truncated":loaded.truncated.len(),"from":from,"to":to,"step_seconds":step,"series":result,"events":events,"skipped":loaded.skipped.len()}),
    )
}

pub fn html(report: &Value) -> Result<String, String> {
    let payload = serde_json::to_string(report)
        .map_err(|e| e.to_string())?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");
    Ok(PAGE.replace("__DATA__", &payload))
}

const PAGE: &str = include_str!("trend.html");

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_history_grid() {
        let root = std::env::temp_dir().join(format!(
            "snet-trend-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = root.join("Data63/hdata/0");
        std::fs::create_dir_all(&folder).unwrap();
        let mut bytes = vec![0xff; 0x1f80014];
        bytes[0..4].copy_from_slice(b"UW00");
        for (at, value) in [(4, 1000u32), (8, 1000), (12, 1010)] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[0xfc0014..0xfc0018].copy_from_slice(&0u32.to_le_bytes());
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&0i32.to_le_bytes());
        chunk.extend_from_slice(&1i32.to_le_bytes());
        chunk.extend_from_slice(&[11, 2, 0x40, 2]);
        chunk.extend_from_slice(&3f32.to_le_bytes());
        chunk.extend_from_slice(&3f32.to_le_bytes());
        chunk.extend_from_slice(&[0, 10]);
        chunk.extend_from_slice(&4u16.to_le_bytes());
        chunk.extend_from_slice(&8u16.to_le_bytes());
        chunk.extend_from_slice(&[0, 5]);
        chunk.extend_from_slice(&(-1i32).to_le_bytes());
        bytes[0xfc0010..0xfc0014].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend(chunk);
        std::fs::write(folder.join("0.hdb"), bytes).unwrap();
        let report = plot(
            &root,
            &[(0, 0, "测试".into(), "℃".into())],
            1002,
            1008,
            None,
            &[json!({"time_ms":1005000,"label":"操作"})],
        )
        .unwrap();
        assert_eq!(report["series"][0]["points"][0], json!([1002, 3.0]));
        assert_eq!(report["events"][0]["label"], "操作");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn escapes_script_data() {
        let s = html(&json!({"tag":"</script><img src=x>"})).unwrap();
        assert!(!s.contains("</script><img"));
        assert!(s.contains("\\u003c/script\\u003e"));
    }
    #[test]
    fn rejects_invalid_input() {
        assert!(plot(Path::new("."), &[], 2, 1, None, &[]).is_err());
        assert!(plot(Path::new("."), &[], 1, 2, Some("../bad"), &[]).is_err());
    }
}
