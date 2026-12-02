//! Chiều GHI (tuỳ chọn): đẩy lịch sử nhỏ lên Google Drive qua web app Apps Script (doPost), để có bản sao lưu độc lập, độ phân
//! giải 1 phút, qua các lần khởi động lại router (dữ liệu trên router nằm trong RAM). Cloud của hãng cũng có lịch sử 5 phút
//! của cả hai thiết bị và được nạp lại riêng (poller::sync_cloud_history), nên đây chỉ bổ sung độ chi tiết và dự phòng.
//!
//! Cứ `sample_interval` (mặc định 60 giây) lấy 1 mẫu từ số liệu live của mỗi thiết bị; cứ `push_interval`
//! (mặc định 120 giây) gửi một gói dài `push_window` (mặc định 180 giây): ~2 phút mẫu MỚI + ~1 phút mẫu CŨ
//! (chồng lên gói trước, phía nhận loại trùng theo (id, ts)). Gửi lỗi thì các mẫu chưa được xác nhận được gửi bù
//! ở lần sau. Apps Script giữ 24 giờ rồi tự xoá (google_apps_script/mqsolar_backup.gs).
//!
//! Để dễ theo dõi và ghép lại, mỗi gói có: `session` (epoch giây lúc router khởi động; mỗi lần khởi động là một
//! phiên mới = một điểm bắt đầu mới), `seq` (số thứ tự gói trong phiên, gói 0 = điểm bắt đầu của phiên; số bị
//! nhảy cách là có gói gửi lỗi đã được gửi bù), `start`/`end` (ts mẫu đầu/cuối) và cờ `o` trên từng mẫu cũ chồng
//! lên gói trước (0/không có = mẫu mới). Ghép: sắp theo (session, ts) rồi loại trùng theo (id, t, ts).
//!
//! Chỉ gọi Google, KHÔNG gửi gì tới thiết bị.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::drive_sync;
use crate::poller::Poller;
use crate::util;

const STALE_SECONDS: f64 = 30.0;
const KEEP_SECONDS: f64 = 3600.0; // giữ tối đa 1 giờ mẫu chưa gửi được

const CHARGER_FIELDS: [&str; 6] = ["pvVoltage", "pvCurrent", "batVoltage", "batCurrent", "chargingPower", "temperature"];
const INVERTER_FIELDS: [&str; 5] = ["acVoltage", "dcVoltage", "outputPower", "limiterPower", "temperature"];

struct Sample {
    ts: i64,
    id: String,
    kind: &'static str,
    data: Value,
}

impl Sample {
    /// `old` = mẫu đã được xác nhận ở gói trước, gửi lại chỉ để chồng lên (đánh dấu `o: 1`).
    fn to_json(&self, old: bool) -> Value {
        let mut v = json!({"ts": self.ts, "id": self.id, "t": self.kind, "d": self.data});
        if old {
            v["o"] = json!(1);
        }
        v
    }
}

/// Một mẫu cho mỗi thiết bị đang có số liệu tươi.
fn take_samples(poller: &Poller, now: f64) -> Vec<Sample> {
    let mut out = Vec::new();
    for (id, v) in poller.latest.lock().unwrap().iter() {
        if !util::truthy(v.get("hasData")) || now - util::as_f64(v.get("_ts")).unwrap_or(0.0) > STALE_SECONDS {
            continue;
        }
        for (kind, fields) in [("charger", &CHARGER_FIELDS[..]), ("inverter", &INVERTER_FIELDS[..])] {
            let Some(sub) = v.get(kind).and_then(|s| s.as_object()) else { continue };
            let data: serde_json::Map<String, Value> =
                fields.iter().filter_map(|f| sub.get(*f).filter(|x| x.is_number()).map(|x| (f.to_string(), x.clone()))).collect();
            if !data.is_empty() {
                out.push(Sample { ts: now as i64, id: id.clone(), kind, data: Value::Object(data) });
            }
        }
    }
    out
}

struct Meta {
    session: i64,
    seq: u64,
    last_ok_ts: Option<i64>,
}

async fn push(url: &str, key: &str, samples: &[&Sample], m: &Meta) -> anyhow::Result<usize> {
    let ts_min = samples.iter().map(|s| s.ts).min().unwrap_or(0);
    let ts_max = samples.iter().map(|s| s.ts).max().unwrap_or(0);
    let body = json!({
        "key": key, "session": m.session, "seq": m.seq, "start": ts_min, "end": ts_max,
        "samples": samples.iter().map(|s| s.to_json(m.last_ok_ts.map(|t| s.ts <= t).unwrap_or(false))).collect::<Vec<_>>(),
    });
    let r = util::apost(url.to_string(), body.to_string(), Duration::from_secs(70)).await?;
    let parsed: Option<Value> = serde_json::from_str(&r.body).ok();
    match parsed {
        Some(b) if r.status == 200 && util::truthy(b.get("ok")) => Ok(b.get("stored").and_then(|s| s.as_u64()).unwrap_or(0) as usize),
        Some(b) if b.is_object() => anyhow::bail!("Google Drive từ chối: {}", b.get("error").map(|e| e.to_string()).unwrap_or_else(|| b.to_string())),
        _ => anyhow::bail!("Google Drive trả HTTP {} không đúng định dạng", r.status),
    }
}

pub async fn run(poller: Arc<Poller>) {
    let cfg = poller.config.clone();
    let (Some(url), Some(key)) = (cfg.drive_backup_url.clone(), cfg.drive_backup_key.clone()) else { return };
    let overlap = (cfg.push_window - cfg.push_interval).max(0.0);
    log::info!(
        "Đẩy lịch sử lên Google Drive: mẫu {:.0}s, gửi mỗi {:.0}s, gói dài {:.0}s (chồng {:.0}s)",
        cfg.push_sample_interval, cfg.push_interval, cfg.push_window, overlap
    );

    let mut ring: VecDeque<Sample> = VecDeque::new();
    let mut last_ok_ts: Option<i64> = None; // mẫu mới nhất đã được xác nhận
    let session = poller.started_at as i64; // mã phiên = lúc khởi động
    let mut seq: u64 = 0;
    let mut failing = false;
    let mut next_push = util::now() + cfg.push_interval;
    loop {
        tokio::time::sleep(Duration::from_secs_f64(cfg.push_sample_interval)).await;
        let now = util::now();
        ring.extend(take_samples(&poller, now));
        while ring.front().map(|s| now - s.ts as f64 > KEEP_SECONDS).unwrap_or(false) {
            ring.pop_front();
        }
        if now < next_push {
            continue;
        }
        next_push = now + cfg.push_interval;

        // Mẫu chưa xác nhận + phần chồng cũ; lần đầu thì lấy trong cửa sổ.
        let from = match last_ok_ts {
            Some(t) => t as f64 - overlap,
            None => now - cfg.push_window,
        };
        let batch: Vec<&Sample> = ring.iter().filter(|s| s.ts as f64 > from).collect();
        if batch.is_empty() {
            continue;
        }
        let meta = Meta { session, seq, last_ok_ts };
        seq += 1;
        match push(&url, &key, &batch, &meta).await {
            Ok(stored) => {
                last_ok_ts = batch.iter().map(|s| s.ts).max();
                if failing || stored > 0 && last_ok_ts == batch.iter().map(|s| s.ts).min() {
                    log::info!("Đẩy lịch sử lên Google Drive: OK (phiên {session}, gói {}, {} mẫu)", meta.seq, batch.len());
                }
                failing = false;
            }
            Err(e) => {
                failing = true;
                log::warn!("Đẩy lịch sử lên Google Drive thất bại (sẽ gửi bù ở lần sau): {e}");
            }
        }
    }
}

/// Khôi phục khi khởi động: lấy lại từ Drive (action=live) các mẫu của CÁC PHIÊN TRƯỚC (ts < lúc khởi động) trong
/// phạm vi còn giữ cục bộ, nạp vào DB trong RAM và tạo lại các mốc theo giờ còn thiếu. Mẫu của phiên hiện tại do
/// chính app ghi nên không nạp lại. Nhờ vậy đường công suất của Grid Inverter ở độ phân giải 1 phút (cloud chỉ có 5 phút) và các
/// giờ MPPT mà bản sao lưu còn thiếu vẫn có sau khi router khởi động lại. Chạy MỘT lần, có thử lại nếu Drive lỗi.
pub async fn restore(poller: Arc<Poller>) {
    let cfg = poller.config.clone();
    let (Some(url), Some(key)) = (cfg.drive_backup_url.clone(), cfg.drive_backup_key.clone()) else { return };
    tokio::time::sleep(Duration::from_secs(15)).await; // để vòng poll đầu và đồng bộ cloud chạy trước
    let since = util::now() - cfg.chart_retention_days.max(1) as f64 * 86400.0;
    for attempt in 1..=3 {
        match drive_sync::fetch_live(&url, &key, since).await {
            Ok(body) => {
                let samples = body.get("samples").and_then(|s| s.as_array()).cloned().unwrap_or_default();
                let mut rows = Vec::new();
                for s in &samples {
                    let (Some(ts), Some(id), Some(kind), Some(d)) =
                        (util::as_f64(s.get("ts")), s.get("id").and_then(|x| x.as_str()), s.get("t").and_then(|x| x.as_str()), s.get("d"))
                    else {
                        continue;
                    };
                    if ts >= poller.started_at || ts < since || !matches!(kind, "charger" | "inverter") {
                        continue; // phiên hiện tại do app tự ghi; ngoài phạm vi giữ cục bộ thì bỏ
                    }
                    rows.push((id.to_string(), ts, json!({
                        "hasData": true, kind: d, "_device_type": 0, "_device_id": id, "_source": "restore", "_ts": ts,
                    })));
                }
                let sessions = body.get("sessions").and_then(|s| s.as_object()).map(|o| o.len()).unwrap_or(0);
                match poller.storage.restore_readings(rows).await {
                    Ok(n) => log::info!("Khôi phục từ Google Drive: nạp {n} mẫu của các phiên trước ({sessions} phiên trên Drive)"),
                    Err(e) => log::warn!("Khôi phục từ Google Drive: không ghi được vào DB: {e}"),
                }
                return;
            }
            Err(e) => {
                log::warn!("Khôi phục từ Google Drive thất bại (lần {attempt}/3): {e}");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}
