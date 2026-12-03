//! SQLite: readings thô + rollup theo giờ/ngày (phản chiếu app/storage.py, cùng schema DB).
//!
//! 2 tầng giảm tải độc lập nhau:
//! 1. Khối lượng dữ liệu: Poller chỉ gọi insert_reading() tối đa 1 lần mỗi raw_persist_interval/thiết bị.
//! 2. Tần suất ghi đĩa: mẫu được đệm trong RAM và commit theo lô mỗi `flush_interval` giây. Dừng êm
//!    (SIGTERM/./stop.sh) flush hết phần còn đệm; chỉ mất tối đa `flush_interval` nếu bị kill đột ngột.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;

use crate::util;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS readings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id TEXT NOT NULL,
    device_type TEXT,
    mode TEXT NOT NULL,
    ts REAL NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_readings_device_ts ON readings(device_id, ts);

-- Trung bình mỗi giờ, dùng cho biểu đồ và làm nguồn cho daily_readings.
CREATE TABLE IF NOT EXISTS hourly_readings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id TEXT NOT NULL,
    device_type TEXT,
    mode TEXT NOT NULL,
    bucket_start REAL NOT NULL,
    data TEXT NOT NULL,
    UNIQUE(device_id, bucket_start)
);
CREATE INDEX IF NOT EXISTS idx_hourly_device_ts ON hourly_readings(device_id, bucket_start);

-- Trung bình mỗi ngày (từ hourly_readings).
CREATE TABLE IF NOT EXISTS daily_readings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id TEXT NOT NULL,
    device_type TEXT,
    mode TEXT NOT NULL,
    bucket_start REAL NOT NULL,
    data TEXT NOT NULL,
    UNIQUE(device_id, bucket_start)
);
CREATE INDEX IF NOT EXISTS idx_daily_device_ts ON daily_readings(device_id, bucket_start);
";

const HOUR: f64 = 3600.0;
const DAY: f64 = 86400.0;

/// `_device_type` (JSON) -> giá trị cột TEXT (số 0 thành "0" như SQLite làm với bản Python).
pub fn dtype_str(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// Gộp nhiều bản ghi (charger/inverter) thành 1 bản ghi trung bình cộng; statusText lấy giá trị gần nhất.
pub(crate) fn average_payloads(payloads: &[Value]) -> Option<Value> {
    let valid: Vec<&Value> = payloads.iter().filter(|p| util::truthy(p.get("hasData"))).collect();
    let first = valid.first()?;
    let kind = ["charger", "inverter"].into_iter().find(|k| first.get(*k).is_some())?;

    let mut sums: Vec<(String, f64, u32)> = Vec::new(); // giữ thứ tự xuất hiện
    let mut last_status: Option<Value> = None;
    for p in &valid {
        let Some(sub) = p.get(kind).and_then(|s| s.as_object()) else { continue };
        for (k, v) in sub {
            if let Value::Number(n) = v {
                let x = n.as_f64().unwrap_or(0.0);
                match sums.iter_mut().find(|(name, _, _)| name == k) {
                    Some(e) => {
                        e.1 += x;
                        e.2 += 1;
                    }
                    None => sums.push((k.clone(), x, 1)),
                }
            } else if k == "statusText" {
                last_status = Some(v.clone());
            }
        }
    }
    let mut avg = Map::new();
    for (k, s, c) in sums {
        avg.insert(k, json!(s / c as f64));
    }
    if let Some(s) = last_status {
        avg.insert("statusText".into(), s);
    }
    Some(json!({
        kind: Value::Object(avg),
        "hasData": true,
        "_device_type": first.get("_device_type").cloned().unwrap_or(Value::Null),
    }))
}

struct Row {
    device_id: String,
    device_type: Option<String>,
    mode: String,
    ts: f64,
    data: String,
}

pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    buffer: Mutex<Vec<Row>>,
    flush_task: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone, Debug)]
pub struct KnownDevice {
    pub device_id: String,
    pub device_type: Option<String>,
    pub mode: String,
    pub last_seen: f64,
}

impl Storage {
    pub fn connect(db_path: &str, flush_interval: f64) -> anyhow::Result<Arc<Self>> {
        if let Some(dir) = std::path::Path::new(db_path).parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(SCHEMA)?;
        let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        let me = Arc::new(Storage { conn: Arc::new(Mutex::new(conn)), buffer: Mutex::new(Vec::new()), flush_task: Mutex::new(None) });
        let weak = me.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs_f64(flush_interval)).await;
                if let Err(e) = weak.flush_buffer().await {
                    log::warn!("Flush readings thất bại: {e}");
                }
            }
        });
        *me.flush_task.lock().unwrap() = Some(task);
        Ok(me)
    }

    pub async fn close(&self) {
        if let Some(t) = self.flush_task.lock().unwrap().take() {
            t.abort();
        }
        if let Err(e) = self.flush_buffer().await {
            log::warn!("Flush readings thất bại: {e}");
        }
    }

    async fn with_conn<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let c = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut g = c.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut g).map_err(anyhow::Error::from)
        })
        .await?
    }

    pub fn insert_reading(&self, device_id: &str, device_type: Option<String>, mode: &str, data: &Value, ts: Option<f64>) {
        let row = Row {
            device_id: device_id.to_string(),
            device_type,
            mode: mode.to_string(),
            ts: ts.unwrap_or_else(util::now),
            data: data.to_string(),
        };
        self.buffer.lock().unwrap().push(row);
    }

    async fn flush_buffer(&self) -> anyhow::Result<()> {
        let batch = std::mem::take(&mut *self.buffer.lock().unwrap());
        if batch.is_empty() {
            return Ok(());
        }
        self.with_conn(move |c| {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare("INSERT INTO readings (device_id, device_type, mode, ts, data) VALUES (?, ?, ?, ?, ?)")?;
                for r in &batch {
                    st.execute(params![r.device_id, r.device_type, r.mode, r.ts, r.data])?;
                }
            }
            tx.commit()
        })
        .await
    }

    pub async fn get_history(&self, device_id: &str, since: Option<f64>, until: Option<f64>, limit: i64) -> anyhow::Result<Vec<Value>> {
        let id = device_id.to_string();
        self.with_conn(move |c| {
            let mut q = String::from("SELECT ts, data FROM readings WHERE device_id = ?1");
            let mut args: Vec<rusqlite::types::Value> = vec![id.into()];
            if let Some(s) = since {
                args.push(s.into());
                q.push_str(&format!(" AND ts >= ?{}", args.len()));
            }
            if let Some(u) = until {
                args.push(u.into());
                q.push_str(&format!(" AND ts <= ?{}", args.len()));
            }
            args.push(limit.into());
            q.push_str(&format!(" ORDER BY ts DESC LIMIT ?{}", args.len()));
            let mut st = c.prepare(&q)?;
            let rows = st.query_map(rusqlite::params_from_iter(args), |r| Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?)))?;
            rows.map(|r| r.map(|(ts, d)| json!({"ts": ts, "data": serde_json::from_str::<Value>(&d).unwrap_or(Value::Null)}))).collect()
        })
        .await
    }

    pub async fn cleanup_old(&self, retention_days: i64) -> anyhow::Result<()> {
        let cutoff = util::now() - retention_days as f64 * DAY;
        self.with_conn(move |c| c.execute("DELETE FROM readings WHERE ts < ?", [cutoff]).map(|_| ())).await
    }

    pub async fn cleanup_old_charts(&self, retention_days: i64) -> anyhow::Result<()> {
        let cutoff = util::now() - retention_days as f64 * DAY;
        self.with_conn(move |c| {
            c.execute("DELETE FROM hourly_readings WHERE bucket_start < ?", [cutoff])?;
            c.execute("DELETE FROM daily_readings WHERE bucket_start < ?", [cutoff])?;
            Ok(())
        })
        .await
    }

    async fn rollup_bucket(&self, src: &'static str, dst: &'static str, ts_col: &'static str, device_id: &str,
                           device_type: Option<String>, mode: &str, start: f64, span: f64) -> anyhow::Result<()> {
        let (id, mode) = (device_id.to_string(), mode.to_string());
        self.with_conn(move |c| {
            let q = format!("SELECT data FROM {src} WHERE device_id = ? AND {ts_col} >= ? AND {ts_col} < ?");
            let rows: Vec<String> = c
                .prepare(&q)?
                .query_map(params![id, start, start + span], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?;
            if rows.is_empty() {
                return Ok(());
            }
            let payloads: Vec<Value> = rows.iter().filter_map(|s| serde_json::from_str(s).ok()).collect();
            let Some(avg) = average_payloads(&payloads) else { return Ok(()) };
            c.execute(
                &format!(
                    "INSERT INTO {dst} (device_id, device_type, mode, bucket_start, data) VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT(device_id, bucket_start) DO UPDATE SET data = excluded.data"
                ),
                params![id, device_type, mode, start, avg.to_string()],
            )?;
            Ok(())
        })
        .await
    }

    async fn rollup_hour(&self, id: &str, dt: Option<String>, mode: &str, hour_start: f64) -> anyhow::Result<()> {
        self.rollup_bucket("readings", "hourly_readings", "ts", id, dt, mode, hour_start, HOUR).await
    }

    pub async fn rollup_day(&self, id: &str, dt: Option<String>, mode: &str, day_start: f64) -> anyhow::Result<()> {
        self.rollup_bucket("hourly_readings", "daily_readings", "bucket_start", id, dt, mode, day_start, DAY).await
    }

    /// Nạp mẫu khôi phục (từ Drive) trực tiếp vào bảng readings, rồi tạo dòng theo giờ cho những giờ CHƯA có dòng
    /// (không ghi đè số đo local hay số cloud) và tính lại dòng theo ngày. Trả về số mẫu đã nạp.
    pub async fn restore_readings(&self, rows: Vec<(String, f64, Value)>) -> anyhow::Result<usize> {
        self.ingest_readings(rows, "restore", None).await
    }

    /// Dựng lại đồ thị từ cloud (mẫu 5 phút). Mẫu `cloud` cũ trong cùng khoảng bị THAY bằng bản mới (gọi lại nhiều lần không
    /// nhân đôi, và sửa được số cũ); mẫu nào đã có số đo khác (local/restore) của thiết bị trong ±150 giây thì bỏ qua để
    /// không chồng lên số đo trực tiếp.
    pub async fn backfill_cloud_readings(&self, rows: Vec<(String, f64, Value)>) -> anyhow::Result<usize> {
        self.ingest_readings(rows, "cloud", Some(150.0)).await
    }

    async fn ingest_readings(&self, rows: Vec<(String, f64, Value)>, mode: &'static str, skip_within: Option<f64>) -> anyhow::Result<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        let rows = self
            .with_conn(move |c| {
                let tx = c.transaction()?;
                let mut kept = Vec::new();
                if skip_within.is_some() {
                    // thay mẫu cloud cũ trong khoảng sẽ nạp lại, theo từng thiết bị
                    let mut range: std::collections::BTreeMap<&str, (f64, f64)> = std::collections::BTreeMap::new();
                    for (id, ts, _) in &rows {
                        let e = range.entry(id.as_str()).or_insert((*ts, *ts));
                        e.0 = e.0.min(*ts);
                        e.1 = e.1.max(*ts);
                    }
                    for (id, (lo, hi)) in range {
                        tx.execute("DELETE FROM readings WHERE mode = 'cloud' AND device_id = ? AND ts >= ? AND ts <= ?", params![id, lo - 150.0, hi + 150.0])?;
                    }
                }
                {
                    let mut exists = tx.prepare("SELECT 1 FROM readings WHERE device_id = ? AND ts >= ? AND ts <= ? AND mode != 'cloud' LIMIT 1")?;
                    let mut ins = tx.prepare("INSERT INTO readings (device_id, device_type, mode, ts, data) VALUES (?, '0', ?, ?, ?)")?;
                    for (id, ts, data) in rows {
                        if let Some(w) = skip_within {
                            if exists.exists(params![id, ts - w, ts + w])? {
                                continue;
                            }
                        }
                        ins.execute(params![id, mode, ts, data.to_string()])?;
                        kept.push((id, ts));
                    }
                }
                tx.commit()?;
                Ok(kept)
            })
            .await?;
        let n = rows.len();
        if n == 0 {
            return Ok(0);
        }
        let mut hours: std::collections::BTreeSet<(String, i64)> = std::collections::BTreeSet::new();
        for (id, ts) in &rows {
            hours.insert((id.clone(), (*ts - *ts % HOUR) as i64));
        }
        let mut days: std::collections::BTreeSet<(String, i64)> = std::collections::BTreeSet::new();
        for (id, hour) in hours {
            if skip_within.is_some() || self.get_hourly(&id, hour as f64).await?.is_none() {
                self.rollup_hour(&id, Some("0".into()), "local", hour as f64).await?;
            }
            days.insert((id, hour - hour % DAY as i64));
        }
        for (id, day) in days {
            self.rollup_day(&id, Some("0".into()), "local", day as f64).await?;
        }
        Ok(n)
    }

    /// Các dòng trung bình theo giờ trong [since, until): (bucket_start, data).
    pub async fn hourly_range(&self, device_id: &str, since: f64, until: f64) -> anyhow::Result<Vec<(f64, Value)>> {
        let id = device_id.to_string();
        self.with_conn(move |c| {
            let mut st = c.prepare("SELECT bucket_start, data FROM hourly_readings WHERE device_id = ?1 AND bucket_start >= ?2 AND bucket_start < ?3 ORDER BY bucket_start")?;
            let rows = st.query_map(params![id, since, until], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?)))?;
            rows.map(|r| r.map(|(t, d)| (t, serde_json::from_str::<Value>(&d).unwrap_or(Value::Null)))).collect()
        })
        .await
    }

    /// Chèn 1 dòng theo giờ chỉ khi chưa có (không ghi đè số đo local). Trả true nếu đã chèn.
    pub async fn insert_hourly_if_missing(&self, id: &str, dt: Option<String>, mode: &str, bucket: f64, data: &Value) -> anyhow::Result<bool> {
        let (id, mode, data) = (id.to_string(), mode.to_string(), data.to_string());
        self.with_conn(move |c| {
            let n = c.execute(
                "INSERT OR IGNORE INTO hourly_readings (device_id, device_type, mode, bucket_start, data) VALUES (?, ?, ?, ?, ?)",
                params![id, dt, mode, bucket, data],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn get_hourly(&self, id: &str, bucket: f64) -> anyhow::Result<Option<Value>> {
        let id = id.to_string();
        self.with_conn(move |c| {
            let s: Option<String> = c
                .query_row("SELECT data FROM hourly_readings WHERE device_id = ? AND bucket_start = ?", params![id, bucket], |r| r.get(0))
                .optional()?;
            Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
        })
        .await
    }

    /// Chèn/cập nhật dòng theo giờ lấy từ cloud/Drive. Trả true nếu có chèn hoặc cập nhật.
    ///
    /// - Chưa có dòng: chèn.
    /// - Đã có dòng cùng nguồn (`_scaled`): thay nếu dòng mới đầy đủ hơn (nhiều mẫu hơn) hoặc đã được
    ///   tính lại với PV null = 0 (`_zeroFilled`) trong khi dòng cũ chưa.
    /// - Đã có dòng đo ở local: giữ nguyên, TRỪ khi dòng local chỉ phủ một phần giờ (service bị dừng
    ///   giữa giờ) còn cloud phủ đủ lâu hơn nhiều. Mỗi dòng cloud (5 phút/mẫu) = 300 giây phủ.
    pub async fn upsert_cloud_hourly(&self, id: &str, dt: Option<String>, mode: &str, bucket: f64, data: &Value, raw_interval: f64) -> anyhow::Result<bool> {
        let Some(existing) = self.get_hourly(id, bucket).await? else {
            return self.insert_hourly_if_missing(id, dt, mode, bucket, data).await;
        };
        let samples = |v: &Value| v.get("_samples").and_then(|s| s.as_f64()).unwrap_or(0.0);
        let cloud_samples = samples(data);
        let replace = if util::truthy(existing.get("_scaled")) {
            let existing_samples = samples(&existing);
            cloud_samples > existing_samples
                || (util::truthy(data.get("_zeroFilled")) && !util::truthy(existing.get("_zeroFilled")) && cloud_samples >= existing_samples)
        } else {
            let cloud_cover = cloud_samples * 300.0;
            let idc = id.to_string();
            let n_raw: i64 = self
                .with_conn(move |c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM readings WHERE device_id = ? AND ts >= ? AND ts < ?",
                        params![idc, bucket, bucket + HOUR],
                        |r| r.get(0),
                    )
                })
                .await?;
            let local_cover = n_raw as f64 * raw_interval;
            cloud_cover >= 1800.0 && local_cover < 0.6 * cloud_cover
        };
        if !replace {
            return Ok(false);
        }
        let (idc, d) = (id.to_string(), data.to_string());
        self.with_conn(move |c| {
            c.execute("UPDATE hourly_readings SET data = ? WHERE device_id = ? AND bucket_start = ?", params![d, idc, bucket])?;
            Ok(true)
        })
        .await
    }

    /// Tính lại giờ/ngày hiện tại + trước đó cho mọi thiết bị (tự chốt số liệu nếu từng bị dừng giữa chừng).
    pub async fn run_rollups(&self) -> anyhow::Result<()> {
        let now = util::now();
        let cur_hour = now - now % HOUR;
        let cur_day = now - now % DAY;
        for d in self.known_devices().await? {
            for h in [cur_hour - HOUR, cur_hour] {
                self.rollup_hour(&d.device_id, d.device_type.clone(), &d.mode, h).await?;
            }
            for day in [cur_day - DAY, cur_day] {
                self.rollup_day(&d.device_id, d.device_type.clone(), &d.mode, day).await?;
            }
        }
        Ok(())
    }

    /// Dữ liệu biểu đồ. range: "12h" | "day" | "month".
    pub async fn get_chart(&self, device_id: &str, range: &str) -> anyhow::Result<Vec<Value>> {
        let now = util::now();
        let (table, since, limit) = match range {
            "12h" => ("hourly_readings", now - 12.0 * HOUR, 12),
            "day" => ("hourly_readings", now - 24.0 * HOUR, 24),
            "month" => ("daily_readings", now - 31.0 * DAY, 31),
            other => anyhow::bail!("range_ không hợp lệ: {other}"),
        };
        let id = device_id.to_string();
        self.with_conn(move |c| {
            let q = format!("SELECT bucket_start, data FROM {table} WHERE device_id = ? AND bucket_start >= ? ORDER BY bucket_start ASC LIMIT ?");
            let mut st = c.prepare(&q)?;
            let rows = st.query_map(params![id, since, limit], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?)))?;
            rows.map(|r| r.map(|(ts, d)| json!({"ts": ts, "data": serde_json::from_str::<Value>(&d).unwrap_or(Value::Null)}))).collect()
        })
        .await
    }

    pub async fn known_devices(&self) -> anyhow::Result<Vec<KnownDevice>> {
        self.with_conn(|c| {
            let mut st = c.prepare(
                "SELECT device_id, device_type, mode, MAX(ts) as last_seen FROM readings GROUP BY device_id ORDER BY last_seen DESC",
            )?;
            let rows = st.query_map([], |r| {
                Ok(KnownDevice { device_id: r.get(0)?, device_type: r.get(1)?, mode: r.get(2)?, last_seen: r.get(3)? })
            })?;
            rows.collect()
        })
        .await
    }
}
