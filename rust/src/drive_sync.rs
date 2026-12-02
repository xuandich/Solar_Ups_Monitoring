//! Đọc bản sao lưu thống kê MPPT trên Google Drive qua web app Google Apps Script
//! (google_apps_script/mqsolar_backup.gs, hàm doGet). Phản chiếu app/drive_sync.py.

use std::time::Duration;

use anyhow::bail;
use serde_json::Value;

use crate::util;

const ATTEMPTS: usize = 3;
const RETRY_DELAYS: [u64; 2] = [5, 15]; // giây chờ trước lần thử 2 và 3
const ATTEMPT_TIMEOUT: u64 = 70; // web app Apps Script khởi động nguội có thể mất ~1 phút

pub async fn fetch_backup(url: &str, key: &str, device_id: &str, since: Option<f64>) -> anyhow::Result<Value> {
    let mut query = vec![("key".to_string(), key.to_string()), ("device".to_string(), device_id.to_string())];
    if let Some(s) = since {
        query.push(("since".to_string(), util::iso_utc(s)));
    }
    fetch_ok_json(url, query).await
}

/// Lịch sử nhỏ do router tự đẩy lên (action=live, doGet): {ok, samples:[{ts,id,t,d,s,q}], sessions}.
pub async fn fetch_live(url: &str, key: &str, since: f64) -> anyhow::Result<Value> {
    let query = vec![
        ("action".to_string(), "live".to_string()),
        ("key".to_string(), key.to_string()),
        ("since".to_string(), (since as i64).to_string()),
    ];
    fetch_ok_json(url, query).await
}

async fn fetch_ok_json(url: &str, query: Vec<(String, String)>) -> anyhow::Result<Value> {
    let mut last_err = String::new();
    for attempt in 0..ATTEMPTS {
        // Web app Apps Script đôi khi trả trang lỗi tạm thời (404), thường sau một lần khởi động nguội,
        // và lần gọi kế tiếp chạy bình thường -> thử lại vài lần. Web app trả 302 sang
        // script.googleusercontent.com; ureq tự theo.
        match util::aget(url.to_string(), Duration::from_secs(ATTEMPT_TIMEOUT), vec![], query.clone()).await {
            Ok(r) => {
                let body: Option<Value> = serde_json::from_str(&r.body).ok();
                if r.status == 200 {
                    if let Some(b) = &body {
                        if b.is_object() && util::truthy(b.get("ok")) {
                            return Ok(body.unwrap());
                        }
                    }
                }
                if let Some(b) = body.filter(|b| b.is_object()) {
                    // JSON hợp lệ nhưng ok=false (vd sai mã) -> không thử lại
                    let why = b.get("error").map(|e| e.to_string()).unwrap_or_else(|| b.to_string());
                    bail!("Google Drive từ chối: {why}");
                }
                last_err = format!(
                    "Google Drive tạm thời không phản hồi đúng (HTTP {}; thường do web app Apps Script khởi động chậm, hoặc chưa cho 'Bất kỳ ai' truy cập)",
                    r.status
                );
            }
            Err(e) => {
                let msg = e.to_string();
                last_err = if msg.to_lowercase().contains("timed out") {
                    format!("Google Drive không phản hồi trong {ATTEMPT_TIMEOUT} giây")
                } else {
                    format!("không kết nối được Google Drive: {msg}")
                };
            }
        }
        if attempt < ATTEMPTS - 1 {
            tokio::time::sleep(Duration::from_secs(RETRY_DELAYS[attempt])).await;
        }
    }
    bail!("{last_err} (đã thử {ATTEMPTS} lần)")
}
