//! Đọc config.toml — cùng schema với bản Python (app/config.py).

use std::path::Path;

use anyhow::{anyhow, bail, Context};
use toml::Value;

#[derive(Clone, Debug)]
pub struct LocalDevice {
    pub host: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CloudConfig {
    pub token: String,
    pub device_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    /// Các địa chỉ lắng nghe (config: `host = "0.0.0.0"` hoặc `host = ["192.168.2.1", "192.168.191.2"]`).
    pub server_hosts: Vec<String>,
    pub server_port: u16,
    pub poll_interval: f64,
    pub retention_days: i64,
    pub chart_retention_days: i64,
    pub raw_persist_interval: f64,
    pub db_flush_interval: f64,
    pub db_path: String,
    pub storage_enabled: bool,
    /// Chu kỳ ghi mqsolar_energy.json (giây). Router: tăng lên để bớt ghi flash; mất điện thì phần thiếu được vá từ bộ đếm thiết bị.
    pub energy_save_interval: f64,
    /// Nơi lưu mqsolar_energy.json (mặc định: cạnh config.toml). Router: đặt trong RAM (/tmp) để không ghi flash.
    pub energy_path: Option<String>,
    /// Số ngày lấy thống kê theo ngày từ cloud để dựng số điện năng tháng/năm/tích luỹ (mặc định 40).
    pub daily_lookback_days: f64,
    pub local_devices: Vec<LocalDevice>,
    pub cloud: Option<CloudConfig>,
    pub cloud_api_token: Option<String>,
    pub cloud_sync_per_day: u32,
    pub drive_backup_url: Option<String>,
    pub drive_backup_key: Option<String>,
    /// Chiều GHI: router tự đẩy lịch sử nhỏ lên Google Drive (Apps Script doPost). Xem src/push.rs.
    pub push_enabled: bool,
    pub push_interval: f64,
    pub push_window: f64,
    pub push_sample_interval: f64,
    /// Khi khởi động, nạp lại lịch sử nhỏ đã đẩy lên Drive (action=live) vào DB trong RAM. Mặc định bật khi push_enabled.
    pub push_restore: bool,
}

fn num(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Integer(i)) => *i as f64,
        Some(Value::Float(f)) => *f,
        _ => default,
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn hosts(v: Option<&Value>) -> Vec<String> {
    let list: Vec<String> = match v {
        Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).collect(),
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect(),
        _ => vec![],
    };
    let list: Vec<String> = list.into_iter().filter(|h| !h.is_empty()).collect();
    if list.is_empty() { vec!["0.0.0.0".to_string()] } else { list }
}

pub fn load(path: &Path) -> anyhow::Result<AppConfig> {
    if !path.exists() {
        bail!(
            "Không tìm thấy file cấu hình '{}'. Hãy copy config.example.toml thành config.toml rồi chỉnh sửa thông tin thiết bị.",
            path.display()
        );
    }
    let raw: Value = std::fs::read_to_string(path)
        .with_context(|| format!("không đọc được {}", path.display()))?
        .parse::<toml::Table>()
        .map(Value::Table)
        .map_err(|e| anyhow!("config.toml không hợp lệ: {e}"))?;

    let server = raw.get("server");
    let polling = raw.get("polling");
    let p = |k: &str| polling.and_then(|t| t.get(k));

    let local_devices: Vec<LocalDevice> = raw
        .get("local_devices")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    Some(LocalDevice { host: d.get("host")?.as_str()?.to_string(), name: text(d.get("name")) })
                })
                .collect()
        })
        .unwrap_or_default();

    let cloud = raw.get("cloud").and_then(|c| {
        let token = text(c.get("token"))?;
        let device_ids = c
            .get("device_ids")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        Some(CloudConfig { token, device_ids })
    });

    let cloud_api = raw.get("cloud_api");
    let drive = raw.get("drive_backup");

    if local_devices.is_empty() && cloud.is_none() {
        bail!("Cần cấu hình ít nhất 1 thiết bị trong [[local_devices]] hoặc [cloud] trong config.toml");
    }

    Ok(AppConfig {
        server_hosts: hosts(server.and_then(|s| s.get("host"))),
        server_port: num(server.and_then(|s| s.get("port")), 8000.0) as u16,
        poll_interval: num(p("interval_seconds"), 2.0),
        retention_days: num(p("retention_days"), 30.0) as i64,
        chart_retention_days: num(p("chart_retention_days"), 180.0) as i64,
        raw_persist_interval: num(p("raw_persist_interval_seconds"), 120.0),
        db_flush_interval: num(p("db_flush_interval_seconds"), 600.0),
        db_path: text(p("db_path")).unwrap_or_else(|| "mqsolar.db".into()),
        storage_enabled: p("storage_enabled").and_then(|v| v.as_bool()).unwrap_or(true),
        energy_save_interval: num(p("energy_save_interval_seconds"), 30.0).max(1.0),
        energy_path: text(p("energy_path")),
        daily_lookback_days: num(cloud_api.and_then(|c| c.get("daily_lookback_days")), 40.0).max(1.0),
        local_devices,
        cloud,
        cloud_api_token: text(cloud_api.and_then(|c| c.get("token"))),
        cloud_sync_per_day: (num(cloud_api.and_then(|c| c.get("sync_per_day")), 4.0) as i64).max(1) as u32,
        drive_backup_url: text(drive.and_then(|c| c.get("url"))),
        drive_backup_key: text(drive.and_then(|c| c.get("key"))),
        push_enabled: drive.and_then(|c| c.get("push_enabled")).and_then(|v| v.as_bool()).unwrap_or(false),
        push_interval: num(drive.and_then(|c| c.get("push_interval_seconds")), 120.0).max(1.0),
        push_window: num(drive.and_then(|c| c.get("push_window_seconds")), 180.0).max(1.0),
        push_sample_interval: num(drive.and_then(|c| c.get("push_sample_interval_seconds")), 60.0).max(1.0),
        push_restore: drive.and_then(|c| c.get("push_restore")).and_then(|v| v.as_bool()).unwrap_or(true),
    })
}
