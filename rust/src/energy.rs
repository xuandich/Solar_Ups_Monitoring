//! Điện năng THỰC vào ắc quy của MPPT, tích phân từ batVoltage × batCurrent
//! (phản chiếu app/energy.py — cùng định dạng file mqsolar_energy.json).
//!
//! Bộ đếm kWh của thiết bị (powerToday/powerTotal, cũng là kwh_today/kwh_total trên cloud) tính
//! theo công suất PV nên cao hơn ~9% so với điện vào ắc quy (BATTERY_SIDE_FACTOR). Mọi số kWh lấy
//! từ thiết bị/cloud phải nhân hệ số này trước khi cộng chung với số tự tích phân.
//!
//! Dữ liệu lưu theo từng NGÀY (giờ địa phương); mỗi ngày có:
//!   live  - Wh tự tích phân khi service chạy
//!   gap   - Wh vá cho quãng service tạm dừng TRONG CÙNG ngày (từ mức tăng bộ đếm thiết bị × hệ số)
//!   cloud - Wh ước tính từ cloud (kwh_today × hệ số)
//!   flag  - ngày có quãng tạm dừng nhiều ngày / không có dữ liệu local: lấy max(live+gap, cloud)

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::util;

pub const BATTERY_SIDE_FACTOR: f64 = 0.91; // đo 2026-10-02: ắc quy 30.27 Wh / PV 33.27 Wh
const MAX_GAP: f64 = 30.0; // khoảng cách mẫu lớn hơn mức này = service đã tạm dừng

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Day {
    #[serde(default)]
    pub live: f64,
    #[serde(default)]
    pub gap: f64,
    #[serde(default)]
    pub cloud: Option<f64>,
    #[serde(default)]
    pub flag: bool,
    /// Wh phía ắc quy theo bộ đếm "hôm nay" của thiết bị (powerToday × hệ số): sàn cho ngày gắn cờ,
    /// để số liệu vẫn tăng theo thời gian thực sau khi router khởi động lại (không chờ đồng bộ cloud).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<f64>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct DeviceState {
    #[serde(default)]
    pub days: BTreeMap<String, Day>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_total: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    pub today: f64,
    pub month: f64,
    pub year: f64,
    pub total: f64,
}

pub struct EnergyTracker {
    path: PathBuf,
    pub state: BTreeMap<String, DeviceState>,
    saved: f64,
    save_interval: f64,
    /// Hệ số nhân số kWh của thiết bị/cloud để về cùng cơ sở với số tự tích phân (MPPT: 0.91; lưới: 1.0).
    factor: f64,
}

fn days_between(a: f64, b: f64) -> Vec<String> {
    let mut days = Vec::new();
    let mut t = a;
    while util::local_day(t) <= util::local_day(b) {
        days.push(util::local_day(t));
        t += 86400.0;
    }
    if days.last().map(|d| d.as_str()) != Some(util::local_day(b).as_str()) {
        days.push(util::local_day(b));
    }
    days
}

fn effective(d: &Day) -> f64 {
    let measured = d.live + d.gap;
    if d.flag {
        measured.max(d.cloud.unwrap_or(0.0)).max(d.dev.unwrap_or(0.0))
    } else {
        measured
    }
}

impl EnergyTracker {
    pub fn new(path: PathBuf, save_interval: f64) -> Self {
        let state = Self::load(&path);
        EnergyTracker { path, state, saved: 0.0, save_interval, factor: BATTERY_SIDE_FACTOR }
    }

    /// Bộ đếm điện lấy lưới của Grid Inverter: số đếm của thiết bị đã là số thực (hệ số 1).
    pub fn new_grid(path: PathBuf, save_interval: f64) -> Self {
        EnergyTracker { factor: 1.0, ..Self::new(path, save_interval) }
    }

    fn load(path: &PathBuf) -> BTreeMap<String, DeviceState> {
        let Ok(text) = std::fs::read_to_string(path) else { return BTreeMap::new() };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else { return BTreeMap::new() };
        map.into_iter()
            .filter(|(_, v)| v.get("days").map(|d| d.is_object()).unwrap_or(false))
            .filter_map(|(k, v)| serde_json::from_value::<DeviceState>(v).ok().map(|s| (k, s)))
            .collect()
    }

    pub fn save(&mut self) {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("tmp");
        let result = serde_json::to_string_pretty(&self.state)
            .map_err(std::io::Error::other)
            .and_then(|s| std::fs::write(&tmp, s))
            .and_then(|_| std::fs::rename(&tmp, &self.path));
        match result {
            Ok(()) => self.saved = util::now(),
            Err(e) => log::warn!("Could not save energy counters: {e}"),
        }
    }

    /// Gọi mỗi lần poll. Trả về kWh {today, month, year, total} hoặc None.
    pub fn update(&mut self, device_id: &str, charger: &Value, now: f64) -> Option<Totals> {
        let v = util::as_f64(charger.get("batVoltage"))?;
        let i = util::as_f64(charger.get("batCurrent"))?;
        let power = v * i.max(0.0);
        let dev_total = util::as_f64(charger.get("powerTotal"));
        let dev_today = util::as_f64(charger.get("powerToday"));
        Some(self.update_power(device_id, power, dev_total, dev_today, now))
    }

    /// Điện lấy lưới (limiterPower > 0 = đang lấy từ lưới; âm = phát lên lưới thì không tính).
    /// `limiterToday` của thiết bị (kWh) là sàn cho ngày gắn cờ.
    pub fn update_grid(&mut self, device_id: &str, inverter: &Value, now: f64) -> Option<Totals> {
        let power = util::as_f64(inverter.get("limiterPower"))?.max(0.0);
        let dev_today = util::as_f64(inverter.get("limiterToday"));
        Some(self.update_power(device_id, power, None, dev_today, now))
    }

    fn update_power(&mut self, device_id: &str, power: f64, dev_total: Option<f64>, dev_today: Option<f64>, now: f64) -> Totals {
        let factor = self.factor;

        let e = self.state.entry(device_id.to_string()).or_default();
        let day = util::local_day(now);
        // State rỗng (vd router vừa khởi động, số liệu nằm trong RAM) thì phần đầu của ngày hôm nay không có
        // số đo local: gắn cờ để lấy max(live + gap, cloud) thay vì chỉ đếm từ lúc khởi động. (Khác bản Python,
        // nơi state luôn nằm trên đĩa; không ảnh hưởng kết quả khi state đã có.)
        let fresh = e.ts.is_none() && e.days.is_empty();
        let dev_today = dev_today.map(|k| k * 1000.0 * factor);
        {
            let d = e.days.entry(day.clone()).or_default();
            d.flag |= fresh;
            if dev_today.is_some() {
                d.dev = dev_today;
            }
        }
        if let Some(last) = e.ts {
            let dt = now - last;
            if dt > 0.0 && dt <= MAX_GAP {
                let add = (e.power.unwrap_or(power) + power) / 2.0 * dt / 3600.0;
                if let Some(d) = e.days.get_mut(&day) {
                    d.live += add;
                }
            } else if dt > MAX_GAP {
                Self::handle_pause(e, last, now, dev_total, factor);
            }
        }
        e.ts = Some(now);
        e.power = Some(power);
        if dev_total.is_some() {
            e.dev_total = dev_total;
        }

        if now - self.saved >= self.save_interval {
            self.save();
        }
        self.totals(device_id, now)
    }

    /// Service vừa chạy lại sau một quãng tạm dừng (máy tắt, restart...).
    fn handle_pause(e: &mut DeviceState, last_ts: f64, now: f64, dev_total: Option<f64>, factor: f64) {
        let span = days_between(last_ts, now);
        if span.len() == 1 {
            if let (Some(prev), Some(cur)) = (e.dev_total, dev_total) {
                // Cùng 1 ngày: bộ đếm thiết bị tăng bao nhiêu trong lúc tạm dừng thì đó chính là
                // điện bị bỏ lỡ (chính xác, không cần cloud).
                let missing = (cur - prev).max(0.0) * 1000.0 * factor;
                e.days.entry(span[0].clone()).or_default().gap += missing;
                log::info!("Vá {missing:.1} Wh bị bỏ lỡ trong lúc tạm dừng ({})", span[0]);
                return;
            }
        }
        for d in &span {
            e.days.entry(d.clone()).or_default().flag = true;
        }
        log::info!(
            "Tạm dừng kéo dài nhiều ngày {}..{}: chờ đồng bộ cloud để vá",
            span.first().unwrap(),
            span.last().unwrap()
        );
    }

    pub fn totals(&self, device_id: &str, now: f64) -> Totals {
        let today = util::local_day(now);
        let mut out = Totals::default();
        if let Some(e) = self.state.get(device_id) {
            for (day, d) in &e.days {
                let wh = effective(d);
                out.total += wh;
                if day[..4] == today[..4] {
                    out.year += wh;
                }
                if day[..7] == today[..7] {
                    out.month += wh;
                }
                if *day == today {
                    out.today += wh;
                }
            }
        }
        let r = |v: f64| util::round_to(v / 1000.0, 3);
        Totals { today: r(out.today), month: r(out.month), year: r(out.year), total: r(out.total) }
    }

    /// kWh hiệu dụng theo từng ngày (cùng số với totals), cộng gộp mọi thiết bị.
    pub fn days_kwh(&self) -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        for e in self.state.values() {
            for (day, d) in &e.days {
                *out.entry(day.clone()).or_insert(0.0) += effective(d) / 1000.0;
            }
        }
        out
    }

    /// daily_kwh: {YYYY-MM-DD: kwh_today theo cloud (phía PV)} → Wh phía ắc quy (giữ số lớn nhất).
    pub fn apply_cloud_days(&mut self, device_id: &str, daily_kwh: &BTreeMap<String, f64>) {
        let e = self.state.entry(device_id.to_string()).or_default();
        for (day, kwh) in daily_kwh {
            let d = e.days.entry(day.clone()).or_insert_with(|| Day {
                flag: true, // không có số đo local nào cho ngày này
                ..Default::default()
            });
            // Cloud REST (mới) và bản sao Drive (có thể cũ vài giờ) cùng ghi vào đây, nên giữ số
            // lớn hơn để số cũ không ghi đè số mới.
            d.cloud = Some(d.cloud.unwrap_or(0.0).max(kwh * 1000.0 * self.factor));
        }
        self.save();
    }
}
