//! Đồng bộ lịch sử từ cloud REST API (thống kê theo ngày/giờ) để vá dữ liệu khi máy không chạy
//! (phản chiếu app/cloud_sync.py). kWh trên cloud tính theo phía PV nên được nhân BATTERY_SIDE_FACTOR.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use anyhow::bail;
use serde_json::{json, Map, Value};

use crate::energy::BATTERY_SIDE_FACTOR;
use crate::util;

const API: &str = "https://api.manhquansolar.io.vn/api";
// Cloudflare chặn User-Agent mặc định của thư viện HTTP (lỗi 1010).
const USER_AGENT: &str = "curl/8.5.0";

pub const HOURLY_LOOKBACK_DAYS: f64 = 7.0;

const FIELD_MAP: [(&str, &str); 8] = [
    ("avg_pv_volt", "pvVoltage"),
    ("avg_pv_amp", "pvCurrent"),
    ("avg_bat_volt", "batVoltage"),
    ("avg_bat_amp", "batCurrent"),
    ("avg_chg_power", "chargingPower"),
    ("avg_temp", "temperature"),
    ("kwh_today", "powerToday"),
    ("kwh_total", "powerTotal"),
];

// Trường mà cloud để null khi không có PV: coi là 0 khi lấy trung bình. Các trường khác có null thì bỏ qua.
const NULL_IS_ZERO: [&str; 3] = ["avg_pv_volt", "avg_pv_amp", "avg_chg_power"];
const AVG_FIELDS: [&str; 6] = ["avg_pv_volt", "avg_pv_amp", "avg_bat_volt", "avg_bat_amp", "avg_chg_power", "avg_temp"];

pub async fn fetch_stats(token: &str, device_id: &str, period: &str, start: f64, end: f64) -> anyhow::Result<Vec<Value>> {
    fetch_stats_typed(token, device_id, period, start, end, "MPPT Charger").await
}

/// `device_type`: "MPPT Charger" hoặc "Grid-Tie Inverter" (cùng cách Apps Script gọi cloud).
pub async fn fetch_stats_typed(token: &str, device_id: &str, period: &str, start: f64, end: f64, device_type: &str) -> anyhow::Result<Vec<Value>> {
    let query = vec![
        ("period".to_string(), period.to_string()),
        ("type".to_string(), device_type.to_string()),
        ("from".to_string(), util::iso_utc(start)),
        ("to".to_string(), util::iso_utc(end)),
    ];
    let headers = vec![("User-Agent".to_string(), USER_AGENT.to_string()), ("x-access-token".to_string(), token.to_string())];
    let r = util::aget(format!("{API}/devices/statistic/{device_id}"), Duration::from_secs(30), headers, query).await?;
    let body: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    let ok = r.status == 200 && body.is_object() && util::truthy(body.get("success"));
    if !ok {
        let snippet: String = body.to_string().chars().take(120).collect();
        bail!("cloud stats HTTP {}: {}", r.status, snippet);
    }
    Ok(body.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
}

/// Các dòng theo ngày; lấy từng đoạn ≤ 365 ngày để mỗi yêu cầu không quá lớn (router lấy nhiều năm).
pub async fn fetch_daily(token: &str, device_id: &str, start: f64, end: f64) -> anyhow::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut t = start;
    while t < end {
        rows.extend(fetch_stats(token, device_id, "1d", t, (t + 365.0 * 86400.0).min(end)).await?);
        t += 365.0 * 86400.0;
    }
    Ok(rows)
}

/// {YYYY-MM-DD: kwh_today} từ các dòng period=1d.
pub fn daily_kwh(rows: &[Value]) -> BTreeMap<String, f64> {
    rows.iter()
        .filter_map(|r| {
            let day = r.get("ts")?.as_str()?.get(..10)?.to_string();
            let kwh = r.get("kwh_today").and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))?;
            Some((day, kwh))
        })
        .collect()
}

/// {YYYY-MM-DD: limit_today} của Grid Inverter (kWh lấy từ lưới trong ngày, theo bộ đếm thiết bị).
pub fn daily_limit_kwh(rows: &[Value]) -> BTreeMap<String, f64> {
    rows.iter()
        .filter_map(|r| {
            let day = r.get("ts")?.as_str()?.get(..10)?.to_string();
            let kwh = r.get("limit_today").and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))?;
            Some((day, kwh))
        })
        .collect()
}

fn bucket(ts: &str) -> i64 {
    util::parse_utc(ts).unwrap_or(0)
}

/// Các dòng 5 phút, lấy theo từng đoạn 2 ngày để mỗi yêu cầu không quá lớn.
pub async fn fetch_five_minute(token: &str, device_id: &str, start: f64, end: f64) -> anyhow::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut t = start;
    while t < end {
        rows.extend(fetch_stats(token, device_id, "5m", t, (t + 2.0 * 86400.0).min(end)).await?);
        t += 2.0 * 86400.0;
    }
    Ok(rows)
}

/// Các dòng 5 phút của Grid Inverter, lấy theo từng đoạn 2 ngày.
pub async fn fetch_inverter_five_minute(token: &str, device_id: &str, start: f64, end: f64) -> anyhow::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut t = start;
    while t < end {
        rows.extend(fetch_stats_typed(token, device_id, "5m", t, (t + 2.0 * 86400.0).min(end), "Grid-Tie Inverter").await?);
        t += 2.0 * 86400.0;
    }
    Ok(rows)
}

/// Dòng 5 phút của cloud (avg_out_power, avg_limit_power, ...) -> mẫu thô cùng dạng local `inverter`, đặt ở GIỮA khoảng
/// 5 phút (ts cloud là đầu khoảng). Chỉ lấy khoảng đã kết thúc (trước `now`). Dùng để dựng lại đồ thị sau khi khởi động.
pub fn inverter_samples(device_id: &str, rows: &[Value], now: f64) -> Vec<(String, f64, Value)> {
    const MAP: [(&str, &str); 5] = [
        ("avg_out_power", "outputPower"),
        ("avg_limit_power", "limiterPower"),
        ("avg_ac_volt", "acVoltage"),
        ("avg_dc_volt", "dcVoltage"),
        ("avg_temp", "temperature"),
    ];
    rows.iter()
        .filter_map(|r| {
            let start = util::parse_utc(r.get("ts")?.as_str()?)? as f64;
            if start + 300.0 > now {
                return None; // khoảng 5 phút chưa kết thúc
            }
            let mut inv = Map::new();
            for (src, dst) in MAP {
                if let Some(x) = r.get(src).and_then(|v| v.as_f64()) {
                    inv.insert(dst.to_string(), json!(x));
                }
            }
            if inv.is_empty() {
                return None;
            }
            // Cloud để avg_out_power = null khi inverter đang chờ (vẫn online: có điện áp, đủ mẫu) = không phát = 0 W.
            inv.entry("outputPower".to_string()).or_insert_with(|| json!(0.0));
            let ts = start + 150.0;
            Some((device_id.to_string(), ts, json!({
                "hasData": true, "inverter": inv, "_device_type": 0, "_device_id": device_id, "_source": "cloud", "_ts": ts,
            })))
        })
        .collect()
}

/// Tính lại các trường trung bình của dòng theo giờ từ các dòng 5 phút. Cloud tính trung bình theo giờ
/// chỉ trên các khoảng có số, bỏ qua khoảng null (PV = 0 lúc chiều tối/sáng sớm) nên công suất theo giờ
/// bị cao hơn thực tế. Ở đây khoảng null của PV được tính là 0; khoảng hoàn toàn không có dòng
/// (thiết bị offline) vẫn bỏ qua. Dòng đã sửa có `_zero_filled = true`.
pub fn zero_fill_hourly(hour_rows: Vec<Value>, five_rows: &[Value]) -> Vec<Value> {
    let mut by_hour: HashMap<i64, Vec<&Value>> = HashMap::new();
    for f in five_rows {
        let b = bucket(f.get("ts").and_then(|t| t.as_str()).unwrap_or(""));
        by_hour.entry(b - b.rem_euclid(3600)).or_default().push(f);
    }
    hour_rows
        .into_iter()
        .map(|r| {
            let key = bucket(r.get("ts").and_then(|t| t.as_str()).unwrap_or(""));
            let Some(fives) = by_hour.get(&key) else { return r };
            let mut r2 = r.clone();
            let obj = r2.as_object_mut().expect("dòng giờ là object");
            for k in AVG_FIELDS {
                let vals: Vec<f64> = fives
                    .iter()
                    .filter_map(|f| match f.get(k) {
                        Some(Value::Number(n)) => n.as_f64(),
                        _ if NULL_IS_ZERO.contains(&k) => Some(0.0),
                        _ => None,
                    })
                    .collect();
                if !vals.is_empty() {
                    obj.insert(k.to_string(), json!(vals.iter().sum::<f64>() / vals.len() as f64));
                }
            }
            obj.insert("_zero_filled".into(), json!(true));
            r2
        })
        .collect()
}

/// Đổi 1 dòng period=1h của cloud sang (bucket_start, data) cùng dạng rollup local. Các trường kWh nhân
/// hệ số phía ắc quy, đánh dấu `_scaled` để không nhân lần 2.
pub fn hourly_row(r: &Value, device_type: &Value) -> (f64, Value) {
    let bucket = bucket(r.get("ts").and_then(|t| t.as_str()).unwrap_or("")) as f64;
    let mut charger = Map::new();
    for (src, dst) in FIELD_MAP {
        if let Some(v) = r.get(src).filter(|v| !v.is_null()) {
            charger.insert(dst.to_string(), v.clone());
        }
    }
    for k in ["powerToday", "powerTotal"] {
        if let Some(x) = charger.get(k).and_then(|v| v.as_f64()) {
            charger.insert(k.to_string(), json!(util::round_to(x * BATTERY_SIDE_FACTOR, 4)));
        }
    }
    let charging = r.get("last_status").and_then(|v| v.as_f64()) == Some(1.0);
    charger.insert("statusText".into(), json!(if charging { "CHARGING" } else { "IDLE" }));

    let mut data = Map::new();
    data.insert("charger".into(), Value::Object(charger));
    data.insert("hasData".into(), json!(true));
    data.insert("_device_type".into(), device_type.clone());
    data.insert("_scaled".into(), json!(BATTERY_SIDE_FACTOR));
    data.insert("_samples".into(), r.get("sample_count").cloned().unwrap_or(Value::Null));
    if util::truthy(r.get("_zero_filled")) {
        data.insert("_zeroFilled".into(), json!(true));
    }
    (bucket, Value::Object(data))
}
