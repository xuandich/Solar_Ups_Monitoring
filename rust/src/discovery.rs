//! Quét /24 của mạng LAN tìm thiết bị MQ Solar (phản chiếu app/discovery.py).
//! Chỉ gửi GET /api/status tới mỗi địa chỉ (timeout 1 giây).

use std::net::UdpSocket;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Semaphore;

use crate::client::ApiClient;

pub fn local_ip() -> String {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("10.255.255.255:1")?;
            s.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

pub async fn scan_network() -> Map<String, Value> {
    let ip = local_ip();
    if ip == "127.0.0.1" {
        return Map::new();
    }
    let base = ip.rsplit_once('.').map(|(b, _)| b.to_string()).unwrap_or_default();
    let limit = Arc::new(Semaphore::new(32)); // không mở hàng trăm kết nối cùng lúc (router nhỏ)
    let mut handles = Vec::new();
    for i in 1..255 {
        let (target, limit) = (format!("{base}.{i}"), limit.clone());
        handles.push(tokio::spawn(async move {
            let _permit = limit.acquire().await.ok()?;
            let data = ApiClient::fetch_status(&target, Duration::from_secs(1)).await.ok()?;
            data.get("deviceId").is_some().then_some((target, data))
        }));
    }
    let mut out = Map::new();
    for h in handles {
        if let Ok(Some((ip, data))) = h.await {
            out.insert(ip, data);
        }
    }
    out
}

/// `mqsolar --scan`: quét mạng và ghi thêm thiết bị mới vào config.toml (như app/autoconfig.py).
pub async fn autoconfig(config_path: &std::path::Path, example_path: &std::path::Path) -> i32 {
    use std::io::Write;
    if !config_path.exists() {
        if !example_path.exists() {
            eprintln!("Không tìm thấy config.toml hay config.example.toml.");
            return 1;
        }
        if std::fs::copy(example_path, config_path).is_err() {
            eprintln!("Không tạo được {}.", config_path.display());
            return 1;
        }
        println!("Đã tạo {} từ {}.", config_path.display(), example_path.display());
    }

    println!("Đang quét mạng nội bộ tìm thiết bị MQ Solar...");
    let found = scan_network().await;
    if found.is_empty() {
        println!("Không tìm thấy thiết bị nào trong mạng.");
        return 0;
    }

    let existing: std::collections::HashSet<String> = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("local_devices").and_then(|d| d.as_array()).cloned())
        .map(|a| a.iter().filter_map(|d| d.get("host")?.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let new_entries: Vec<_> = found.iter().filter(|(ip, _)| !existing.contains(*ip)).collect();

    println!("Tìm thấy {} thiết bị.", found.len());
    if new_entries.is_empty() {
        println!("Tất cả đã có trong config.toml, không có gì để thêm.");
        return 0;
    }

    let label = |info: &Value| if info.get("device_type").map(|v| v.to_string().trim_matches('"') == "1").unwrap_or(false) { "Inverter" } else { "MPPT Charger" };
    let mut lines = vec![String::new(), "# --- Tự động thêm bởi mqsolar --scan ---".to_string()];
    for (ip, info) in &new_entries {
        let id = info.get("deviceId").and_then(|d| d.as_str()).unwrap_or("unknown");
        lines.push("[[local_devices]]".into());
        lines.push(format!("host = \"{ip}\""));
        lines.push(format!("name = \"{} ({id})\"", label(info)));
        lines.push(String::new());
    }
    let written = std::fs::OpenOptions::new().append(true).open(config_path).and_then(|mut f| writeln!(f, "{}", lines.join("\n")));
    if let Err(e) = written {
        eprintln!("Không ghi được {}: {e}", config_path.display());
        return 1;
    }
    for (ip, info) in &new_entries {
        println!("  + Thêm {ip} -> {}", label(info));
    }
    println!("Đã ghi {} thiết bị mới vào {}.", new_entries.len(), config_path.display());
    0
}
