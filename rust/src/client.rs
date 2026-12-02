//! Giao tiếp thiết bị: HTTP local + WebSocket cloud (phản chiếu app/mqsolar_client.py).
//!
//! QUY TẮC AN TOÀN THIẾT BỊ (xem CLAUDE.md): chỉ được gọi
//!   MPPT:          GET /api/status, GET /api/charger/data
//!   Grid Inverter: GET /api/status, GET /api/data
//! Không đoán/dò đường dẫn khác, không gọi liên tục dồn dập. Đừng thêm đường dẫn mới vào file này.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use serde_json::{json, Map, Value};
use tungstenite::Message;

use crate::util;

// ------------------------------------------------------------ normalize ----

fn contains(v: &Value, key: &str) -> bool {
    v.as_object().map(|o| o.contains_key(key)).unwrap_or(false)
}

/// Chuẩn hoá dữ liệu local/cloud về cùng một dạng.
pub fn normalize_data(mut raw: Value) -> Value {
    // Dữ liệu cloud có 'payload' và 'deviceId'.
    if contains(&raw, "payload") && contains(&raw, "deviceId") {
        let device_id = raw["deviceId"].clone();
        let payload = raw["payload"].clone();
        let topic = raw.get("topic").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let p = |k: &str| payload.get(k).cloned().unwrap_or(Value::Null);

        let mut out = Map::new();
        out.insert("_device_id".into(), device_id);
        out.insert("hasData".into(), Value::Bool(true));

        if topic.contains("grid_tie_inverter") || contains(&payload, "dc_voltage") {
            out.insert("_device_type".into(), json!("Inverter"));
            out.insert(
                "inverter".into(),
                json!({
                    "dcVoltage": p("dc_voltage"),
                    "acVoltage": p("ac_voltage"),
                    "outputPower": p("output_power"),
                    "limiterPower": p("limmiter_power"),
                    "limiterToday": p("limmiter_today"),
                    "limiterTotal": p("limmiter_total"),
                    "temperature": p("temperature"),
                    "energyToday": p("energy_today"),
                    "energyTotal": p("energy_total"),
                    "statusText": "Online",
                }),
            );
        } else if topic.contains("mppt_charger") || contains(&payload, "pv_voltage") {
            out.insert("_device_type".into(), json!("Charger"));
            let charging = payload.get("status").and_then(|s| s.as_f64()) == Some(1.0);
            out.insert(
                "charger".into(),
                json!({
                    "pvVoltage": p("pv_voltage"),
                    "pvCurrent": p("pv_current"),
                    "batVoltage": p("bat_voltage"),
                    "batCurrent": p("bat_current"),
                    "chargingPower": p("charge_power"),
                    "powerToday": p("today_kwh"),
                    "powerTotal": p("total_kwh"),
                    "temperature": p("temperature"),
                    "statusText": if charging { "Charging" } else { "Idle" },
                }),
            );
        }
        return Value::Object(out);
    }

    // Dữ liệu local đã có khoá 'inverter'/'charger'.
    if contains(&raw, "inverter") || contains(&raw, "charger") {
        if let Some(o) = raw.as_object_mut() {
            o.insert("hasData".into(), Value::Bool(true));
        }
    }
    raw
}

// ------------------------------------------------------------ local HTTP ----

pub struct ApiClient {
    host: String,
    device_type: Value,
    device_id: Option<String>,
    endpoint: Option<&'static str>,
}

impl ApiClient {
    pub fn new(host: &str) -> Self {
        ApiClient { host: host.to_string(), device_type: Value::Null, device_id: None, endpoint: None }
    }

    /// GET /api/status (chỉ dùng khi quét mạng).
    pub async fn fetch_status(host: &str, timeout: Duration) -> anyhow::Result<Value> {
        let r = util::aget_simple(format!("http://{host}/api/status"), timeout).await?;
        Ok(serde_json::from_str(&r.body)?)
    }

    pub async fn fetch_data(&mut self) -> anyhow::Result<Value> {
        let host = self.host.clone();
        if self.endpoint.is_none() {
            // Chưa có deviceId thì không trả dữ liệu: nếu không, poller sẽ lưu số đo dưới IP như
            // một thiết bị thứ hai (đã xảy ra khi /api/status timeout lúc khởi động).
            let r = util::aget_simple(format!("http://{host}/api/status"), Duration::from_secs(2)).await?;
            if r.status != 200 {
                bail!("/api/status returned HTTP {}", r.status);
            }
            let status: Value = serde_json::from_str(&r.body)?;
            self.device_type = status.get("device_type").cloned().unwrap_or_else(|| json!("Unknown"));
            self.device_id = status.get("deviceId").and_then(|d| d.as_str()).filter(|s| !s.is_empty()).map(String::from);
            if self.device_id.is_none() {
                bail!("/api/status has no deviceId");
            }

            // Lỗi mạng khi dò thì để lần poll sau dò lại, không đoán /api/data
            // (MPPT chỉ được gọi /api/status và /api/charger/data).
            let r = util::aget_simple(format!("http://{host}/api/charger/data"), Duration::from_secs(2)).await?;
            self.endpoint = Some(if r.status == 200 { "/api/charger/data" } else { "/api/data" });
        }

        let endpoint = self.endpoint.unwrap_or("/api/charger/data");
        let result: anyhow::Result<Value> = async {
            let r = util::aget_simple(format!("http://{host}{endpoint}"), Duration::from_secs(5)).await?;
            if r.status != 200 {
                bail!("{endpoint} returned HTTP {}", r.status);
            }
            Ok(serde_json::from_str(&r.body)?)
        }
        .await;
        let mut data = match result {
            Ok(d) => d,
            Err(e) => {
                // Đoán endpoint có thể đã cũ (thiết bị khởi động lại...): dò lại ở lần poll sau.
                self.endpoint = None;
                return Err(e);
            }
        };

        let obj = data.as_object_mut().ok_or_else(|| anyhow!("{endpoint} không trả về JSON object"))?;
        obj.insert("_device_type".into(), self.device_type.clone());
        obj.insert("_device_id".into(), json!(self.device_id));
        Ok(normalize_data(data))
    }
}

// ----------------------------------------------------------- cloud (WS) ----

const WS_HOST: &str = "api.manhquansolar.io.vn";
const PING_EVERY: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(75);

pub struct CloudClient {
    token: String,
    device_ids: Vec<String>,
    pub data: Mutex<HashMap<String, Value>>,
    /// device_id -> thời điểm (epoch giây) nhận bản tin cuối.
    pub data_ts: Mutex<HashMap<String, f64>>,
    closing: AtomicBool,
}

type Socket = tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("giao thức TLS mặc định")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(cfg)
}

impl CloudClient {
    pub fn new(token: String, device_ids: Vec<String>) -> Arc<Self> {
        Arc::new(CloudClient {
            token,
            device_ids,
            data: Mutex::new(HashMap::new()),
            data_ts: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
        })
    }

    /// Chạy luồng nền: kết nối, nghe và tự kết nối lại khi rớt (không bao giờ thoát trừ khi stop()).
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("cloud-ws".into())
            .spawn(move || me.run())
            .expect("không tạo được luồng cloud-ws");
    }

    pub fn stop(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    fn sleep(&self, secs: u64) {
        // Ngủ từng giây để stop() có hiệu lực nhanh.
        for _ in 0..secs {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn run(self: Arc<Self>) {
        let cfg = tls_config();
        while !self.closing.load(Ordering::SeqCst) {
            match self.connect(&cfg) {
                Ok(mut ws) => {
                    log::info!("Connected to MQ Solar Cloud");
                    match self.listen(&mut ws) {
                        Ok(()) => log::warn!("WebSocket connection closed, will reconnect"),
                        Err(e) => log::error!("WebSocket receive error: {e}, will reconnect"),
                    }
                    let _ = ws.close(None);
                    self.sleep(3);
                }
                Err(e) => {
                    log::error!("Failed to connect to MQ Solar Cloud: {e}");
                    self.sleep(10);
                }
            }
        }
    }

    fn connect(&self, cfg: &Arc<rustls::ClientConfig>) -> anyhow::Result<Socket> {
        let addr = (WS_HOST, 443).to_socket_addrs()?.next().ok_or_else(|| anyhow!("không phân giải được {WS_HOST}"))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(15))?;
        tcp.set_read_timeout(Some(Duration::from_secs(15)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(15)))?;
        let server_name = rustls::pki_types::ServerName::try_from(WS_HOST)?.to_owned();
        let conn = rustls::ClientConnection::new(cfg.clone(), server_name)?;
        let stream = rustls::StreamOwned::new(conn, tcp);
        let url = format!("wss://{WS_HOST}/ws?token={}", self.token);
        let (mut ws, _resp) = tungstenite::client::client(url.as_str(), stream).map_err(|e| anyhow!("{e}"))?;

        let sub = json!({"topic": "subscribe", "payload": {"devices": self.device_ids}});
        ws.send(Message::Text(sub.to_string()))?;
        // Từ đây đọc theo từng đoạn ngắn để còn kiểm tra ping/đóng kết nối.
        ws.get_ref().get_ref().set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok(ws)
    }

    fn listen(&self, ws: &mut Socket) -> anyhow::Result<()> {
        let mut last_rx = Instant::now();
        let mut last_ping = Instant::now();
        while !self.closing.load(Ordering::SeqCst) {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    last_rx = Instant::now();
                    self.on_text(&t);
                }
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => last_rx = Instant::now(), // ping/pong/binary
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            if last_ping.elapsed() >= PING_EVERY {
                ws.send(Message::Ping(Vec::new()))?;
                last_ping = Instant::now();
            }
            if last_rx.elapsed() >= DEAD_AFTER {
                bail!("không nhận được gì trong {} giây", DEAD_AFTER.as_secs());
            }
        }
        Ok(())
    }

    fn on_text(&self, text: &str) {
        let Ok(data) = serde_json::from_str::<Value>(text) else { return };
        if let Some(id) = data.get("deviceId").and_then(|d| d.as_str()).map(String::from) {
            let normalized = normalize_data(data);
            self.data.lock().unwrap().insert(id.clone(), normalized);
            self.data_ts.lock().unwrap().insert(id, util::now());
        } else if data.get("ok").map(|v| util::truthy(Some(v))).unwrap_or(false) && data.get("subscribed").is_some() {
            log::info!("Successfully subscribed to devices: {}", data["subscribed"]);
        }
    }
}
