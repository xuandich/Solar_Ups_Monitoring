//! REST + dashboard (phản chiếu app/server.py). Dashboard HTML được nhúng sẵn vào binary
//! nên chỉ cần copy MỘT file lên router. Sửa app/static/index.html thì phải build lại.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::discovery;
use crate::poller::Poller;
use crate::storage::Storage;
use crate::util;

const INDEX_HTML: &str = include_str!("../../app/static/index.html");
const STATS_HTML: &str = include_str!("../../app/static/stats.html");

#[derive(Clone)]
struct AppState {
    poller: Arc<Poller>,
    storage: Arc<Storage>,
}

fn detail(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "detail": msg }))).into_response()
}

fn server_error(e: anyhow::Error) -> Response {
    log::error!("Lỗi xử lý yêu cầu: {e}");
    detail(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

pub fn router(poller: Arc<Poller>, storage: Arc<Storage>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/stats", get(|| async { Html(STATS_HTML) }))
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/api/status", get(status))
        .route("/api/sync", post(sync).get(sync_last))
        .route("/api/status/:device_id", get(status_device))
        .route("/api/devices", get(devices))
        .route("/api/history/:device_id", get(history))
        .route("/api/chart/:device_id", get(chart))
        .route("/api/stats", get(stats))
        .route("/api/scan", get(scan))
        .with_state(AppState { poller, storage })
}

async fn status(State(s): State<AppState>) -> Json<Value> {
    Json(s.poller.status_snapshot())
}

/// Đồng bộ ngay từ cloud và Google Drive (không đụng tới thiết bị MPPT).
async fn sync(State(s): State<AppState>) -> Json<Value> {
    Json(s.poller.sync_now().await)
}

async fn sync_last(State(s): State<AppState>) -> Json<Value> {
    Json(s.poller.last_sync.lock().unwrap().clone().unwrap_or_else(|| json!({})))
}

async fn status_device(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    match s.poller.latest.lock().unwrap().get(&id) {
        Some(v) => Json(v.clone()).into_response(),
        None => detail(StatusCode::NOT_FOUND, "Device not found"),
    }
}

/// Danh sách thiết bị: gộp DB (lịch sử) + RAM (live) — khi tắt lưu trữ DB luôn rỗng nên phải lấy từ poller.
async fn devices(State(s): State<AppState>) -> Response {
    let known = match s.storage.known_devices().await {
        Ok(k) => k,
        Err(e) => return server_error(e),
    };
    let mut result: Vec<Value> = known
        .iter()
        .map(|d| json!({"device_id": d.device_id, "device_type": d.device_type, "mode": d.mode, "last_seen": d.last_seen}))
        .collect();
    let now = util::now();
    for (id, data) in s.poller.latest.lock().unwrap().iter() {
        if !known.iter().any(|d| &d.device_id == id) {
            result.push(json!({"device_id": id, "device_type": data.get("_device_type"), "mode": "-", "last_seen": now}));
        }
    }
    Json(result).into_response()
}

#[derive(Deserialize)]
struct HistoryQuery {
    since: Option<f64>,
    until: Option<f64>,
    limit: Option<i64>,
}

async fn history(State(s): State<AppState>, Path(id): Path<String>, Query(q): Query<HistoryQuery>) -> Response {
    let limit = q.limit.unwrap_or(500);
    if limit > 5000 {
        return detail(StatusCode::UNPROCESSABLE_ENTITY, "limit phải ≤ 5000");
    }
    match s.storage.get_history(&id, q.since, q.until, limit).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => server_error(e),
    }
}

#[derive(Deserialize)]
struct ChartQuery {
    range: Option<String>,
}

async fn chart(State(s): State<AppState>, Path(id): Path<String>, Query(q): Query<ChartQuery>) -> Response {
    let range = q.range.unwrap_or_else(|| "12h".into());
    if !matches!(range.as_str(), "12h" | "day" | "month") {
        return detail(StatusCode::UNPROCESSABLE_ENTITY, "range phải là 12h, day hoặc month");
    }
    match s.storage.get_chart(&id, &range).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => server_error(e),
    }
}

/// Quét /24 của mạng LAN tìm thiết bị MQ Solar.
async fn scan() -> Json<Value> {
    Json(Value::Object(discovery::scan_network().await))
}

#[derive(Deserialize)]
struct StatsQuery {
    unit: String,
    from: String,
    to: String,
}

/// Điện năng Solar / lấy lưới (kWh) theo giờ, ngày hoặc tháng trong khoảng [from, to] (YYYY-MM-DD, giờ địa phương).
async fn stats(State(s): State<AppState>, Query(q): Query<StatsQuery>) -> Response {
    match crate::stats::compute(&s.poller, &s.storage, &q.unit, &q.from, &q.to).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => detail(StatusCode::UNPROCESSABLE_ENTITY, &e.to_string()),
    }
}
