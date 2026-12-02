//! Tiện ích thời gian + HTTP dùng chung.

use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, LocalResult, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Ngày (giờ địa phương) dạng YYYY-MM-DD.
pub fn local_day(ts: f64) -> String {
    match Local.timestamp_opt(ts.floor() as i64, 0) {
        LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.format("%Y-%m-%d").to_string(),
        LocalResult::None => "1970-01-01".to_string(),
    }
}

pub fn fmt_local(ts: f64, fmt: &str) -> String {
    match Local.timestamp_opt(ts.floor() as i64, 0) {
        LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.format(fmt).to_string(),
        LocalResult::None => String::new(),
    }
}

/// UTC ISO-8601 (giây) dạng 2026-10-30T07:00:00Z.
pub fn iso_utc(ts: f64) -> String {
    Utc.timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// Epoch (UTC) của chuỗi `YYYY-MM-DDTHH:MM:SS...` (chỉ đọc 19 ký tự đầu).
pub fn parse_utc(s: &str) -> Option<i64> {
    let head = s.get(..19)?;
    NaiveDateTime::parse_from_str(head, "%Y-%m-%dT%H:%M:%S").ok().map(|d| d.and_utc().timestamp())
}

/// Giá trị JSON "truthy" theo kiểu Python (None/0/""/[]/{} là false).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn as_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| x.as_f64())
}

/// Làm tròn kiểu `round(x, n)` của Python (đủ dùng cho số liệu hiển thị).
pub fn round_to(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (x * m).round() / m
}

// ---------------------------------------------------------------- HTTP ----

pub struct Resp {
    pub status: u16,
    pub body: String,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| ureq::AgentBuilder::new().user_agent("mqsolar-rs/0.1").build())
}

/// GET chặn luồng (gọi qua `aget`). Trả về cả mã lỗi HTTP (4xx/5xx) thay vì lỗi.
pub fn get(url: &str, timeout: Duration, headers: &[(String, String)], query: &[(String, String)]) -> anyhow::Result<Resp> {
    let mut req = agent().get(url).timeout(timeout);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    for (k, v) in query {
        req = req.query(k, v);
    }
    match req.call() {
        Ok(r) => {
            let status = r.status();
            Ok(Resp { status, body: r.into_string()? })
        }
        Err(ureq::Error::Status(code, r)) => Ok(Resp { status: code, body: r.into_string().unwrap_or_default() }),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}

/// POST JSON chặn luồng (gọi qua `apost`). Apps Script trả 302 sang script.googleusercontent.com, ureq tự theo.
pub fn post_json(url: &str, body: String, timeout: Duration) -> anyhow::Result<Resp> {
    let req = agent().post(url).timeout(timeout).set("Content-Type", "application/json");
    match req.send_string(&body) {
        Ok(r) => {
            let status = r.status();
            Ok(Resp { status, body: r.into_string()? })
        }
        Err(ureq::Error::Status(code, r)) => Ok(Resp { status: code, body: r.into_string().unwrap_or_default() }),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}

pub async fn apost(url: String, body: String, timeout: Duration) -> anyhow::Result<Resp> {
    tokio::task::spawn_blocking(move || post_json(&url, body, timeout)).await?
}

/// GET bất đồng bộ (chạy trên luồng blocking).
pub async fn aget(url: String, timeout: Duration, headers: Vec<(String, String)>, query: Vec<(String, String)>) -> anyhow::Result<Resp> {
    tokio::task::spawn_blocking(move || get(&url, timeout, &headers, &query)).await?
}

pub async fn aget_simple(url: String, timeout: Duration) -> anyhow::Result<Resp> {
    aget(url, timeout, vec![], vec![]).await
}
