//! Thống kê điện năng cho trang /stats: Solar (vào ắc quy) và điện lấy lưới theo giờ / ngày / tháng.
//!
//! - ngày, tháng: cộng từ số liệu theo ngày của hai bộ đếm (cùng số với các ô KPI trên dashboard);
//! - giờ: Solar = công suất sạc trung bình mỗi giờ × hệ số phía ắc quy; lấy lưới = tích phân phần dương của
//!   limiterPower từ mẫu thô (cùng cách tính với đồ thị 24 giờ). Mẫu thô/giờ chỉ còn trong thời gian lưu giữ
//!   (router: 2 ngày), ngoài đó giờ đó trả null.

use std::collections::BTreeMap;

use chrono::{Datelike, Local, LocalResult, NaiveDate, TimeZone};
use serde_json::{json, Value};

use crate::energy::BATTERY_SIDE_FACTOR;
use crate::poller::Poller;
use crate::storage::Storage;
use crate::util;

const GAP_S: f64 = 900.0; // quãng thiếu mẫu dài hơn mức này thì không nội suy (giống đồ thị 24 giờ)
const MAX_DAYS: i64 = 800;

fn parse_day(s: &str) -> anyhow::Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| anyhow::anyhow!("ngày phải có dạng YYYY-MM-DD"))
}

fn midnight(d: NaiveDate) -> f64 {
    match Local.from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap()) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.timestamp() as f64,
        LocalResult::None => 0.0,
    }
}

fn r3(x: f64) -> f64 {
    util::round_to(x, 3)
}

fn sum_opt(v: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    v.fold(None, |a, x| match (a, x) {
        (None, x) => x,
        (a, None) => a,
        (Some(a), Some(b)) => Some(a + b),
    })
}

pub async fn compute(poller: &Poller, storage: &Storage, unit: &str, from: &str, to: &str) -> anyhow::Result<Value> {
    let (d0, d1) = (parse_day(from)?, parse_day(to)?);
    if d1 < d0 {
        anyhow::bail!("to phải sau from");
    }
    if (d1 - d0).num_days() > MAX_DAYS {
        anyhow::bail!("khoảng thời gian quá dài");
    }
    let mut buckets: Vec<(String, Option<f64>, Option<f64>)> = Vec::new();
    match unit {
        "hour" => {
            if d0 != d1 {
                anyhow::bail!("unit=hour chỉ nhận một ngày");
            }
            let (t0, t1) = (midnight(d0), midnight(d0.succ_opt().unwrap()));
            let mut solar: Vec<Option<f64>> = vec![None; 24];
            let mut grid: Vec<Option<f64>> = vec![None; 24];
            let hour_of = |t: f64| (((t - t0) / 3600.0).floor() as i64).clamp(0, 23) as usize;

            let charger_ids: Vec<String> = poller.energy.lock().unwrap().state.keys().cloned().collect();
            for id in &charger_ids {
                for (t, data) in storage.hourly_range(id, t0, t1).await? {
                    if let Some(p) = util::as_f64(data.pointer("/charger/chargingPower")) {
                        let h = hour_of(t);
                        solar[h] = Some(solar[h].unwrap_or(0.0) + p.max(0.0) * BATTERY_SIDE_FACTOR / 1000.0);
                    }
                }
            }

            let grid_ids: Vec<String> = poller.grid.lock().unwrap().state.keys().cloned().collect();
            for id in &grid_ids {
                // get_history trả mới -> cũ
                let mut rows = storage.get_history(id, Some(t0 - GAP_S), Some(t1), 20000).await?;
                rows.reverse();
                let pts: Vec<(f64, f64)> = rows
                    .iter()
                    .filter_map(|r| Some((util::as_f64(r.get("ts"))?, util::as_f64(r.pointer("/data/inverter/limiterPower"))?.max(0.0))))
                    .collect();
                for w in pts.windows(2) {
                    let dt = w[1].0 - w[0].0;
                    if dt <= 0.0 || dt > GAP_S {
                        continue;
                    }
                    let mid = (w[0].0 + w[1].0) / 2.0;
                    if mid < t0 || mid >= t1 {
                        continue;
                    }
                    let h = hour_of(mid);
                    grid[h] = Some(grid[h].unwrap_or(0.0) + (w[0].1 + w[1].1) / 2.0 * dt / 3600.0 / 1000.0);
                }
            }
            for h in 0..24 {
                buckets.push((format!("{h:02}:00"), solar[h], grid[h]));
            }
        }
        "day" | "month" => {
            let solar_days: BTreeMap<String, f64> = poller.energy.lock().unwrap().days_kwh();
            let grid_days: BTreeMap<String, f64> = poller.grid.lock().unwrap().days_kwh();
            let mut d = d0;
            if unit == "day" {
                while d <= d1 {
                    let k = d.format("%Y-%m-%d").to_string();
                    buckets.push((k.clone(), solar_days.get(&k).copied(), grid_days.get(&k).copied()));
                    d = d.succ_opt().unwrap();
                }
            } else {
                let mut by_month: BTreeMap<String, (Option<f64>, Option<f64>)> = BTreeMap::new();
                while d <= d1 {
                    let k = d.format("%Y-%m-%d").to_string();
                    let e = by_month.entry(format!("{:04}-{:02}", d.year(), d.month())).or_default();
                    e.0 = sum_opt([e.0, solar_days.get(&k).copied()].into_iter());
                    e.1 = sum_opt([e.1, grid_days.get(&k).copied()].into_iter());
                    d = d.succ_opt().unwrap();
                }
                buckets = by_month.into_iter().map(|(k, (s, g))| (k, s, g)).collect();
            }
        }
        _ => anyhow::bail!("unit phải là hour, day hoặc month"),
    }
    let solar_total = sum_opt(buckets.iter().map(|b| b.1));
    let grid_total = sum_opt(buckets.iter().map(|b| b.2));
    Ok(json!({
        "unit": unit, "from": from, "to": to,
        "buckets": buckets.iter().map(|(k, s, g)| json!({"key": k, "solar": s.map(r3), "grid": g.map(r3)})).collect::<Vec<_>>(),
        "totals": {"solar": solar_total.map(r3), "grid": grid_total.map(r3)},
    }))
}
