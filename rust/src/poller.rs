//! Poll thiết bị local / nghe cloud WebSocket, giữ bản ghi mới nhất mỗi thiết bị trong RAM
//! (phản chiếu app/poller.py). Dữ liệu live KHÔNG đi qua DB nên /api/status luôn nhanh/tươi.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;

use crate::client::{ApiClient, CloudClient};
use crate::config::{AppConfig, LocalDevice};
use crate::energy::EnergyTracker;
use crate::storage::{dtype_str, Storage};
use crate::util;
use crate::{cloud_sync, drive_sync};

// Local ưu tiên; chỉ dùng cloud khi local không đọc được quá LOCAL_FRESH_SECONDS. Số cloud chỉ dùng khi
// bản tin còn mới (CLOUD_FRESH_SECONDS). Bản ghi live quá STALE_SECONDS không được cập nhật => mất kết nối.
const LOCAL_FRESH_SECONDS: f64 = 15.0;
const CLOUD_FRESH_SECONDS: f64 = 10.0;
const STALE_SECONDS: f64 = 30.0;

pub enum SyncError {
    /// Chưa đọc được thiết bị MPPT nào (vd: vừa bật máy, mạng/thiết bị chưa sẵn sàng).
    NoDevice(String),
    Other(String),
}

impl From<anyhow::Error> for SyncError {
    fn from(e: anyhow::Error) -> Self {
        SyncError::Other(e.to_string())
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::NoDevice(s) | SyncError::Other(s) => write!(f, "{s}"),
        }
    }
}

pub struct Poller {
    pub config: Arc<AppConfig>,
    pub storage: Arc<Storage>,
    pub latest: Mutex<Map<String, Value>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    cloud_client: Mutex<Option<Arc<CloudClient>>>,
    last_persist: Mutex<HashMap<String, f64>>,
    pub energy: Mutex<EnergyTracker>,
    /// Điện lấy lưới của Grid Inverter (limiterPower dương), cùng cơ chế với `energy`.
    pub grid: Mutex<EnergyTracker>,
    sync_lock: tokio::sync::Mutex<()>,
    pub last_sync: Mutex<Option<Value>>,
    local_ok_at: Mutex<HashMap<String, f64>>, // lần cuối đọc local thành công
    names: Mutex<HashMap<String, String>>,    // tên hiển thị đã biết (từ cấu hình local)
    /// Lúc tiến trình khởi động (epoch giây) = mã phiên của chiều ghi lịch sử (src/push.rs).
    pub started_at: f64,
}

fn has_charger(v: &Value) -> bool {
    util::truthy(v.get("charger"))
}

impl Poller {
    pub fn new(config: Arc<AppConfig>, storage: Arc<Storage>, energy_path: PathBuf) -> Arc<Self> {
        let grid = EnergyTracker::new_grid(energy_path.with_file_name("mqsolar_grid.json"), config.energy_save_interval);
        let energy = EnergyTracker::new(energy_path, config.energy_save_interval);
        Arc::new(Poller {
            config,
            storage,
            latest: Mutex::new(Map::new()),
            tasks: Mutex::new(Vec::new()),
            cloud_client: Mutex::new(None),
            last_persist: Mutex::new(HashMap::new()),
            energy: Mutex::new(energy),
            grid: Mutex::new(grid),
            sync_lock: tokio::sync::Mutex::new(()),
            last_sync: Mutex::new(None),
            local_ok_at: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            started_at: util::now().floor(),
        })
    }

    /// Gắn batToday/batMonth/batYear/batTotal (kWh thực vào ắc quy) vào dữ liệu MPPT.
    fn track_battery_energy(&self, device_id: &str, data: &mut Value) {
        let Some(charger) = data.get_mut("charger").filter(|c| util::truthy(Some(c))) else { return };
        let Some(t) = self.energy.lock().unwrap().update(device_id, charger, util::now()) else { return };
        if let Some(c) = charger.as_object_mut() {
            c.insert("batToday".into(), json!(t.today));
            c.insert("batMonth".into(), json!(t.month));
            c.insert("batYear".into(), json!(t.year));
            c.insert("batTotal".into(), json!(t.total));
        }
    }

    /// Gắn gridToday/gridMonth/gridYear/gridTotal (kWh lấy từ lưới) vào dữ liệu Grid Inverter.
    fn track_grid_energy(&self, device_id: &str, data: &mut Value) {
        let Some(inv) = data.get_mut("inverter").filter(|c| util::truthy(Some(c))) else { return };
        let Some(t) = self.grid.lock().unwrap().update_grid(device_id, inv, util::now()) else { return };
        if let Some(c) = inv.as_object_mut() {
            c.insert("gridToday".into(), json!(t.today));
            c.insert("gridMonth".into(), json!(t.month));
            c.insert("gridYear".into(), json!(t.year));
            c.insert("gridTotal".into(), json!(t.total));
        }
    }

    /// MPPT đã biết: đang đọc được ở local/cloud HOẶC đã từng ghi nhận (số điện năng đã lưu). Nhờ vậy đồng
    /// bộ cloud/Drive vẫn chạy khi máy ở mạng khác và không với tới thiết bị.
    fn charger_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.latest.lock().unwrap().iter().filter(|(_, v)| has_charger(v)).map(|(k, _)| k.clone()).collect();
        for d in self.energy.lock().unwrap().state.keys() {
            if !ids.contains(d) {
                ids.push(d.clone());
            }
        }
        ids
    }

    /// Grid Inverter đã biết (đang đọc được ở local/cloud).
    fn inverter_ids(&self) -> Vec<String> {
        self.latest.lock().unwrap().iter().filter(|(_, v)| util::truthy(v.get("inverter"))).map(|(k, _)| k.clone()).collect()
    }

    fn device_type(&self, device_id: &str) -> Value {
        self.latest.lock().unwrap().get(device_id).and_then(|v| v.get("_device_type")).cloned().unwrap_or(json!(0))
    }

    /// latest + xử lý thiết bị mất kết nối:
    /// - MPPT không còn cập nhật (quá STALE_SECONDS) hoặc chưa từng đọc được: bản ghi `_offline` chỉ chứa
    ///   số điện năng đã lưu, để dashboard không hiện toàn số 0.
    /// - Thiết bị khác (Grid Inverter) không còn cập nhật: giữ dữ liệu cũ nhưng `hasData = false`.
    pub fn status_snapshot(&self) -> Value {
        let now = util::now();
        let mut out = Map::new();
        for (id, v) in self.latest.lock().unwrap().iter() {
            let ts = util::as_f64(v.get("_ts")).unwrap_or(now);
            if now - ts <= STALE_SECONDS {
                out.insert(id.clone(), v.clone());
            } else if !has_charger(v) {
                let mut stale = v.clone();
                if let Some(o) = stale.as_object_mut() {
                    o.insert("hasData".into(), json!(false));
                    o.insert("_stale".into(), json!(true));
                }
                out.insert(id.clone(), stale);
            }
        }
        let energy = self.energy.lock().unwrap();
        let names = self.names.lock().unwrap();
        for id in energy.state.keys() {
            if out.contains_key(id) {
                continue;
            }
            let t = energy.totals(id, now);
            out.insert(
                id.clone(),
                json!({
                    "_offline": true, "hasData": false, "_device_id": id, "_device_type": 0,
                    "_name": names.get(id).cloned().unwrap_or_else(|| format!("MPPT ({id})")),
                    "charger": {"batToday": t.today, "batMonth": t.month, "batYear": t.year, "batTotal": t.total},
                }),
            );
        }
        Value::Object(out)
    }

    // ------------------------------------------------------------ sync ----

    async fn sync_cloud_history(&self) -> Result<Value, SyncError> {
        let token = self.config.cloud_api_token.clone().unwrap_or_default();
        let device_ids = self.charger_ids();
        let inverter_ids = self.inverter_ids();
        if device_ids.is_empty() && inverter_ids.is_empty() {
            return Err(SyncError::NoDevice("chưa đọc được thiết bị MPPT nào, sẽ thử lại".into()));
        }
        let now = util::now();
        let (mut devices, mut days_n, mut hours, mut filled_total) = (0usize, 0usize, 0usize, 0usize);
        // Grid Inverter: dựng lại đồ thị từ dòng 5 phút của cloud trong phạm vi còn giữ cục bộ (vd 2 ngày gần nhất).
        let mut inverter_points = 0usize;
        if self.config.storage_enabled {
            for id in inverter_ids {
                let since = now - self.hourly_lookback_days() * 86400.0;
                let rows = cloud_sync::fetch_inverter_five_minute(&token, &id, since, now + 300.0).await?;
                let n = self.storage.backfill_cloud_readings(cloud_sync::inverter_samples(&id, &rows, now)).await?;
                inverter_points += n;
                match cloud_sync::fetch_stats_typed(&token, &id, "1d", now - self.config.daily_lookback_days * 86400.0, now + 86400.0, "Grid-Tie Inverter").await {
                    Ok(daily) => self.grid.lock().unwrap().apply_cloud_days(&id, &cloud_sync::daily_limit_kwh(&daily)),
                    Err(e) => log::warn!("Không lấy được điện lấy lưới theo ngày từ cloud: {e}"),
                }
                log::info!("Cloud sync {id}: dựng lại đồ thị Grid Inverter, nạp {n}/{} điểm 5 phút", rows.len());
            }
        }
        for device_id in device_ids {
            let rows = cloud_sync::fetch_daily(&token, &device_id, now - self.config.daily_lookback_days * 86400.0, now + 86400.0).await?;
            self.energy.lock().unwrap().apply_cloud_days(&device_id, &cloud_sync::daily_kwh(&rows));
            days_n += rows.len();

            let (mut filled, mut hourly) = (0usize, 0usize);
            if self.config.storage_enabled {
                let dtype = self.device_type(&device_id);
                let dtype_s = dtype_str(Some(&dtype));
                let since = now - self.hourly_lookback_days() * 86400.0;
                let rows = cloud_sync::fetch_stats(&token, &device_id, "1h", since, now + 3600.0).await?;
                hourly = rows.len();
                // trung bình giờ chính xác hơn: tính lại từ khoảng 5 phút, PV null = 0
                let rows = match cloud_sync::fetch_five_minute(&token, &device_id, since, now + 300.0).await {
                    Ok(five) => cloud_sync::zero_fill_hourly(rows, &five),
                    Err(e) => {
                        log::warn!("Không lấy được dữ liệu 5 phút để tính lại trung bình giờ: {e}");
                        rows
                    }
                };
                let mut days = HashSet::new();
                for r in &rows {
                    let (bucket, data) = cloud_sync::hourly_row(r, &dtype);
                    if self.storage.upsert_cloud_hourly(&device_id, dtype_s.clone(), "local", bucket, &data, self.config.raw_persist_interval).await? {
                        filled += 1;
                        days.insert((bucket - bucket % 86400.0) as i64);
                    }
                }
                for day in days {
                    self.storage.rollup_day(&device_id, dtype_s.clone(), "local", day as f64).await?;
                }
            }
            devices += 1;
            hours += hourly;
            filled_total += filled;
            log::info!("Cloud sync {device_id}: vá {filled}/{hourly} giờ vào DB, cập nhật số liệu ngày");
        }
        Ok(json!({"devices": devices, "days": days_n, "hours": hours, "filled": filled_total, "inverter_points": inverter_points}))
    }

    /// Đọc bản sao lưu trên Google Drive: kiểm tra chéo với DB local và vá số liệu còn thiếu.
    async fn sync_drive_backup(&self) -> Result<Value, SyncError> {
        let cfg = &self.config;
        let (url, key) = (cfg.drive_backup_url.clone().unwrap_or_default(), cfg.drive_backup_key.clone().unwrap_or_default());
        let device_ids = self.charger_ids();
        if device_ids.is_empty() {
            return Err(SyncError::NoDevice("chưa đọc được thiết bị MPPT nào, sẽ thử lại".into()));
        }
        let now = util::now();
        let mut sum = [0usize; 6]; // devices, hours, days, filled, checked, mismatched
        for device_id in device_ids {
            let body = drive_sync::fetch_backup(&url, &key, &device_id, Some(now - self.hourly_lookback_days() * 86400.0)).await?;
            let values = |k: &str| -> Vec<Value> {
                match body.get(k) {
                    Some(Value::Object(o)) => o.values().cloned().collect(),
                    Some(Value::Array(a)) => a.clone(),
                    _ => vec![],
                }
            };
            let (hourly_rows, daily_rows) = (values("hourly"), values("daily"));
            self.energy.lock().unwrap().apply_cloud_days(&device_id, &cloud_sync::daily_kwh(&daily_rows));
            let (mut filled, mut checked, mut mismatched) = (0usize, 0usize, 0usize);
            if cfg.storage_enabled {
                let dtype = self.device_type(&device_id);
                let dtype_s = dtype_str(Some(&dtype));
                let mut days = HashSet::new();
                for r in &hourly_rows {
                    let (bucket, data) = cloud_sync::hourly_row(r, &dtype);
                    if self.storage.upsert_cloud_hourly(&device_id, dtype_s.clone(), "local", bucket, &data, cfg.raw_persist_interval).await? {
                        filled += 1;
                        days.insert((bucket - bucket % 86400.0) as i64);
                        continue;
                    }
                    let Some(local) = self.storage.get_hourly(&device_id, bucket).await? else { continue };
                    if util::truthy(local.get("_scaled")) {
                        continue; // dòng này vốn từ cloud/Drive, không phải số đo local độc lập
                    }
                    let a = util::as_f64(local.get("charger").and_then(|c| c.get("chargingPower")));
                    let b = util::as_f64(data.get("charger").and_then(|c| c.get("chargingPower")));
                    let (Some(a), Some(b)) = (a, b) else { continue };
                    checked += 1;
                    if (a - b).abs() > 30f64.max(0.25 * a.max(b)) {
                        mismatched += 1;
                        log::warn!("Drive vs local lệch giờ {}: local {a:.0} W, Drive {b:.0} W", util::fmt_local(bucket, "%d/%m %H:00"));
                    }
                }
                for day in days {
                    self.storage.rollup_day(&device_id, dtype_s.clone(), "local", day as f64).await?;
                }
            }
            log::info!(
                "Drive backup {device_id}: {} giờ / {} ngày; vá {filled} giờ; so khớp {checked} giờ (lệch {mismatched})",
                hourly_rows.len(), daily_rows.len()
            );
            for (i, v) in [1, hourly_rows.len(), daily_rows.len(), filled, checked, mismatched].into_iter().enumerate() {
                sum[i] += v;
            }
        }
        Ok(json!({"devices": sum[0], "hours": sum[1], "days": sum[2], "filled": sum[3], "checked": sum[4], "mismatched": sum[5]}))
    }

    /// Chỉ vá lịch sử giờ trong phạm vi còn được giữ cục bộ (chart_retention_days), tối đa 7 ngày.
    fn hourly_lookback_days(&self) -> f64 {
        cloud_sync::HOURLY_LOOKBACK_DAYS.min((self.config.chart_retention_days as f64).max(1.0))
    }

    fn has_cloud(&self) -> bool {
        self.config.cloud_api_token.is_some()
    }

    fn has_drive(&self) -> bool {
        self.config.drive_backup_url.is_some() && self.config.drive_backup_key.is_some()
    }

    /// Đồng bộ ngay theo yêu cầu (nút trên dashboard): cloud REST API + bản sao Google Drive.
    /// Chỉ gọi cloud/Google, KHÔNG gửi gì tới thiết bị MPPT. Một lượt tại một thời điểm.
    pub async fn sync_now(&self) -> Value {
        let (has_cloud, has_drive) = (self.has_cloud(), self.has_drive());
        if !(has_cloud || has_drive) {
            return json!({"ok": false, "configured": false, "errors": {"config": "Chưa cấu hình [cloud_api] hoặc [drive_backup]"}});
        }
        let Ok(_guard) = self.sync_lock.try_lock() else {
            return json!({"ok": false, "busy": true, "errors": {"busy": "Đang có một lượt đồng bộ khác"}});
        };
        let mut result = Map::new();
        result.insert("cloud".into(), Value::Null);
        result.insert("drive".into(), Value::Null);
        let mut errors = Map::new();
        for (name, enabled) in [("cloud", has_cloud), ("drive", has_drive)] {
            if !enabled {
                continue;
            }
            let r = if name == "cloud" { self.sync_cloud_history().await } else { self.sync_drive_backup().await };
            match r {
                Ok(v) => {
                    result.insert(name.into(), v);
                }
                Err(e) => {
                    let msg: String = e.to_string().chars().take(200).collect();
                    log::warn!("Đồng bộ thủ công ({name}) thất bại: {e}");
                    errors.insert(name.into(), json!(msg));
                }
            }
        }
        result.insert("ok".into(), json!(errors.is_empty()));
        result.insert("errors".into(), Value::Object(errors));
        result.insert("at".into(), json!(util::now()));
        let v = Value::Object(result);
        *self.last_sync.lock().unwrap() = Some(v.clone());
        v
    }

    /// Đồng bộ khi khởi động và sau đó cloud_sync_per_day lần mỗi ngày (mặc định 4 = 6 giờ/lần).
    ///
    /// Lịch tính theo GIỜ THỰC và kiểm tra mỗi 30 giây, không dùng một lần sleep dài: bộ đếm monotonic
    /// không chạy khi máy ngủ (suspend) nên lượt đồng bộ sẽ bị trễ hàng giờ. Phát hiện máy vừa thức dậy
    /// (đồng hồ nhảy quá 2 phút giữa hai lần kiểm tra) thì đồng bộ sớm, sau ~30 giây để mạng kịp kết nối lại.
    async fn run_cloud_sync(self: Arc<Self>) {
        let interval = 86400.0 / self.config.cloud_sync_per_day as f64;
        let tick = 30.0;
        tokio::time::sleep(Duration::from_secs(30)).await; // chờ vòng poll đầu tiên có dữ liệu
        let mut next_due = util::now();
        let mut last_check = util::now();
        loop {
            let now = util::now();
            if now - last_check > 4.0 * tick {
                next_due = next_due.min(now + tick);
                log::info!("Phát hiện máy vừa thức dậy sau {:.0} phút, sẽ đồng bộ sớm", (now - last_check) / 60.0);
            }
            if now >= next_due {
                let (mut ok, mut retry) = (true, 600u64);
                {
                    let _guard = self.sync_lock.lock().await; // chung khoá với nút đồng bộ thủ công
                    for (enabled, label) in [(self.has_cloud(), "Cloud sync"), (self.has_drive(), "Drive backup sync")] {
                        if !enabled {
                            continue;
                        }
                        let r = if label == "Cloud sync" { self.sync_cloud_history().await } else { self.sync_drive_backup().await };
                        match r {
                            Ok(_) => {}
                            Err(SyncError::NoDevice(e)) => {
                                ok = false;
                                retry = 60;
                                log::info!("{label}: {e}");
                            }
                            Err(SyncError::Other(e)) => {
                                ok = false;
                                log::warn!("{label} thất bại, thử lại sau {} phút: {e}", retry / 60);
                            }
                        }
                    }
                }
                next_due = util::now() + if ok { interval } else { retry as f64 };
            }
            last_check = util::now();
            tokio::time::sleep(Duration::from_secs_f64(tick)).await;
        }
    }

    /// Ghi xuống DB tối đa 1 lần mỗi raw_persist_interval/thiết bị. RAM (latest) vẫn cập nhật mỗi lần
    /// poll — chỉ THAO TÁC GHI ĐĨA bị hạ tần suất.
    fn maybe_persist(&self, device_id: &str, mode: &str, data: &Value) {
        if !self.config.storage_enabled || !util::truthy(data.get("hasData")) {
            return;
        }
        let now = util::now();
        {
            let mut lp = self.last_persist.lock().unwrap();
            if now - lp.get(device_id).copied().unwrap_or(0.0) < self.config.raw_persist_interval {
                return;
            }
            lp.insert(device_id.to_string(), now);
        }
        self.storage.insert_reading(device_id, dtype_str(data.get("_device_type")), mode, data, None);
    }

    pub async fn start(self: &Arc<Self>) {
        let mut tasks = self.tasks.lock().unwrap();
        for device in self.config.local_devices.clone() {
            tasks.push(tokio::spawn(self.clone().run_local(device)));
        }
        if let Some(c) = &self.config.cloud {
            let client = CloudClient::new(c.token.clone(), c.device_ids.clone());
            client.start();
            *self.cloud_client.lock().unwrap() = Some(client);
            tasks.push(tokio::spawn(self.clone().run_cloud()));
        }
        if self.has_cloud() || self.has_drive() {
            tasks.push(tokio::spawn(self.clone().run_cloud_sync()));
        }
        if self.config.push_enabled && self.has_drive() {
            tasks.push(tokio::spawn(crate::push::run(self.clone())));
            if self.config.push_restore && self.config.storage_enabled {
                tasks.push(tokio::spawn(crate::push::restore(self.clone())));
            }
        }
        if self.config.storage_enabled {
            tasks.push(tokio::spawn(self.clone().run_cleanup()));
            tasks.push(tokio::spawn(self.clone().run_rollup()));
        }
    }

    pub async fn stop(&self) {
        let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap());
        for t in &tasks {
            t.abort();
        }
        for t in tasks {
            let _ = t.await;
        }
        self.energy.lock().unwrap().save();
        self.grid.lock().unwrap().save();
        if let Some(c) = self.cloud_client.lock().unwrap().as_ref() {
            c.stop();
        }
    }

    async fn run_local(self: Arc<Self>, device: LocalDevice) {
        let mut api = ApiClient::new(&device.host);
        loop {
            match api.fetch_data().await {
                Ok(mut data) => {
                    let device_id = data.get("_device_id").and_then(|d| d.as_str()).map(String::from).unwrap_or_else(|| device.host.clone());
                    let name = device.name.clone().unwrap_or_else(|| device_id.clone());
                    let ts = util::now();
                    if let Some(o) = data.as_object_mut() {
                        o.insert("_name".into(), json!(name));
                        o.insert("_source".into(), json!("local"));
                        o.insert("_ts".into(), json!(ts));
                    }
                    self.names.lock().unwrap().insert(device_id.clone(), name);
                    self.local_ok_at.lock().unwrap().insert(device_id.clone(), ts);
                    self.track_battery_energy(&device_id, &mut data);
                    self.track_grid_energy(&device_id, &mut data);
                    self.maybe_persist(&device_id, "local", &data);
                    self.latest.lock().unwrap().insert(device_id, data);
                }
                Err(e) => log::warn!("Local poll failed for {}: {e}", device.host),
            }
            tokio::time::sleep(Duration::from_secs_f64(self.config.poll_interval)).await;
        }
    }

    /// Nguồn dự phòng: realtime từ cloud WebSocket, dùng khi local không đọc được (vd: máy đang ở mạng
    /// khác). Local luôn được ưu tiên khi còn đọc được; bản tin cloud cũ bị bỏ qua.
    async fn run_cloud(self: Arc<Self>) {
        let Some(client) = self.cloud_client.lock().unwrap().clone() else { return };
        loop {
            let now = util::now();
            let snapshot: Vec<(String, Value)> = client.data.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for (device_id, raw) in snapshot {
                let ts = client.data_ts.lock().unwrap().get(&device_id).copied().unwrap_or(0.0);
                if now - ts > CLOUD_FRESH_SECONDS {
                    continue; // cloud không còn gửi (thiết bị offline): không dùng số cũ
                }
                if now - self.local_ok_at.lock().unwrap().get(&device_id).copied().unwrap_or(0.0) <= LOCAL_FRESH_SECONDS {
                    continue; // local đang đọc được: ưu tiên local
                }
                let mut data = raw;
                if has_charger(&data) {
                    data["_device_type"] = json!(0); // cùng kiểu với local để không lệch giữa 2 nguồn
                }
                let name = self.names.lock().unwrap().get(&device_id).cloned().unwrap_or_else(|| format!("MPPT Charger ({device_id})"));
                data["_name"] = json!(name);
                data["_source"] = json!("cloud");
                data["_ts"] = json!(now);
                self.track_battery_energy(&device_id, &mut data);
                    self.track_grid_energy(&device_id, &mut data);
                self.maybe_persist(&device_id, "cloud", &data);
                self.latest.lock().unwrap().insert(device_id, data);
            }
            tokio::time::sleep(Duration::from_secs_f64(self.config.poll_interval)).await;
        }
    }

    async fn run_cleanup(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            let r = async {
                self.storage.cleanup_old(self.config.retention_days).await?;
                self.storage.cleanup_old_charts(self.config.chart_retention_days).await
            }
            .await;
            if let Err(e) = r {
                log::warn!("Cleanup failed: {e}");
            }
        }
    }

    /// Tổng hợp dữ liệu thô thành trung bình theo giờ/ngày cho biểu đồ lịch sử.
    async fn run_rollup(self: Arc<Self>) {
        loop {
            if let Err(e) = self.storage.run_rollups().await {
                log::warn!("Rollup failed: {e}");
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    }
}
