//! Đối chiếu với bản Python: fixture `tests/fixtures/parity.json` do chính app/*.py sinh ra
//! (storage._average_payloads, cloud_sync.*, EnergyTracker). Chạy: `TZ=UTC cargo test`
//! (TZ=UTC vì cách tính "ngày" phụ thuộc múi giờ địa phương và fixture được sinh với UTC).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::energy::EnergyTracker;
use crate::{cloud_sync, storage};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/parity.json")).expect("fixture JSON")
}

/// So sánh JSON, số so theo sai số tương đối 1e-9, khoá object không phụ thuộc thứ tự.
fn same(a: &Value, b: &Value, path: &str) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            assert!((x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0), "{path}: {x} != {y}");
        }
        (Value::Object(x), Value::Object(y)) => {
            let kx: std::collections::BTreeSet<_> = x.keys().collect();
            let ky: std::collections::BTreeSet<_> = y.keys().collect();
            assert_eq!(kx, ky, "{path}: khác tập khoá");
            for k in x.keys() {
                same(&x[k], &y[k], &format!("{path}.{k}"));
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            assert_eq!(x.len(), y.len(), "{path}: khác độ dài");
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                same(p, q, &format!("{path}[{i}]"));
            }
        }
        _ => assert_eq!(a, b, "{path}"),
    }
}

#[test]
fn average_payloads_matches_python() {
    for (i, case) in fixture()["average"].as_array().unwrap().iter().enumerate() {
        let input: Vec<Value> = case["input"].as_array().unwrap().clone();
        let got = storage::average_payloads(&input).unwrap_or(Value::Null);
        same(&got, &case["expected"], &format!("average[{i}]"));
    }
}

#[test]
fn hourly_row_matches_python() {
    for (i, case) in fixture()["hourly_row"].as_array().unwrap().iter().enumerate() {
        let (bucket, data) = cloud_sync::hourly_row(&case["input"], &case["device_type"]);
        let exp = case["expected"].as_array().unwrap();
        same(&Value::from(bucket), &exp[0], &format!("hourly_row[{i}].bucket"));
        same(&data, &exp[1], &format!("hourly_row[{i}].data"));
    }
}

#[test]
fn zero_fill_matches_python() {
    let f = fixture();
    let z = &f["zero_fill"];
    let got = cloud_sync::zero_fill_hourly(z["hours"].as_array().unwrap().clone(), z["fives"].as_array().unwrap());
    same(&Value::Array(got), &z["expected"], "zero_fill");
}

#[test]
fn daily_kwh_matches_python() {
    let f = fixture();
    let d = &f["daily_kwh"];
    let got = cloud_sync::daily_kwh(d["input"].as_array().unwrap());
    let exp: BTreeMap<String, f64> = d["expected"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap())).collect();
    assert_eq!(got, exp);
}

#[test]
fn energy_tracker_matches_python() {
    let f = fixture();
    let e = &f["energy"];
    let path = std::env::temp_dir().join(format!("mqsolar_parity_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut t = EnergyTracker::new(path.clone(), 30.0);

    for (i, (step, exp)) in e["steps"].as_array().unwrap().iter().zip(e["expected_updates"].as_array().unwrap()).enumerate() {
        let now = step[0].as_f64().unwrap();
        let got = t.update("DEV", &step[1], now);
        match (got, exp) {
            (None, Value::Null) => {}
            (Some(g), Value::Object(x)) => {
                for (k, v) in [("today", g.today), ("month", g.month), ("year", g.year), ("total", g.total)] {
                    same(&Value::from(v), &x[k], &format!("step[{i}].{k}"));
                }
            }
            (g, x) => panic!("step[{i}]: {g:?} != {x}"),
        }
    }
    for cd in e["cloud_days"].as_array().unwrap() {
        let m: BTreeMap<String, f64> = cd.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap())).collect();
        t.apply_cloud_days("DEV", &m);
    }
    let g = t.totals("DEV", e["final_now"].as_f64().unwrap());
    for (k, v) in [("today", g.today), ("month", g.month), ("year", g.year), ("total", g.total)] {
        same(&Value::from(v), &e["expected_totals"][k], &format!("totals.{k}"));
    }
    for (day, exp) in e["expected_days"].as_object().unwrap() {
        let d = &t.state["DEV"].days[day];
        same(&Value::from(d.live), &exp["live"], &format!("{day}.live"));
        same(&Value::from(d.gap), &exp["gap"], &format!("{day}.gap"));
        same(&d.cloud.map(Value::from).unwrap_or(Value::Null), &exp["cloud"], &format!("{day}.cloud"));
        assert_eq!(d.flag, exp["flag"].as_bool().unwrap(), "{day}.flag");
    }
    let _ = std::fs::remove_file(&path);
}

/// Router khởi động lại giữa ngày (state trong RAM bị mất): số cloud của hôm nay phải được dùng thay vì
/// chỉ số đo từ lúc khởi động.
#[test]
fn fresh_state_uses_cloud_total_for_today() {
    let path = std::env::temp_dir().join(format!("mqsolar_fresh_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut t = EnergyTracker::new(path.clone(), 3600.0);
    let now = 1_796_000_000.0 - (1_796_000_000.0 % 86400.0) + 36000.0;
    let charger = serde_json::json!({"batVoltage": 38.4, "batCurrent": 4.5, "powerTotal": 95.0});
    t.update("DEV", &charger, now);
    t.update("DEV", &charger, now + 2.0);
    let measured = t.totals("DEV", now + 2.0).today; // chỉ vài giây ≈ 0
    assert!(measured < 0.001);
    let today = crate::util::local_day(now);
    t.apply_cloud_days("DEV", &BTreeMap::from([(today, 1.0)]));
    let got = t.totals("DEV", now + 2.0).today;
    assert!((got - 0.91).abs() < 1e-9, "today = {got}, mong đợi 0.91 (= 1.0 kWh cloud × 0.91)");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn inverter_samples_from_cloud_five_minute_rows() {
    // dòng thật của cloud (rút gọn): ts là ĐẦU khoảng 5 phút
    let rows = serde_json::json!([
        {"ts": "2026-12-02T04:50:00.000Z", "avg_dc_volt": 39.46, "avg_ac_volt": 218.67, "avg_out_power": 224.48, "avg_limit_power": 31.25, "avg_temp": 37, "kwh_today": 0.79},
        {"ts": "2026-12-02T04:55:00.000Z", "avg_out_power": null, "avg_limit_power": null},
        {"ts": "2026-12-02T05:00:00.000Z", "avg_out_power": 100.0, "avg_limit_power": 5.0}
    ]);
    // inverter đang chờ: avg_out_power null nhưng vẫn online (có điện áp, lấy lưới) -> hòa lưới = 0 W
    let standby = serde_json::json!([{"ts": "2026-12-01T16:50:00.000Z", "avg_dc_volt": 38.19, "avg_ac_volt": 216.8, "avg_out_power": null, "avg_limit_power": 214.5}]);
    let g = cloud_sync::inverter_samples("GTIL1", standby.as_array().unwrap(), crate::util::parse_utc("2026-12-02T00:00:00.000Z").unwrap() as f64);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].2["inverter"]["outputPower"], 0.0);
    assert_eq!(g[0].2["inverter"]["limiterPower"], 214.5);
    let rows = rows.as_array().unwrap();
    let t0 = crate::util::parse_utc("2026-12-02T04:50:00.000Z").unwrap() as f64;
    // now = 05:03 -> khoảng 05:00-05:05 chưa kết thúc nên bị bỏ; dòng toàn null bị bỏ
    let got = cloud_sync::inverter_samples("GTIL1", rows, t0 + 13.0 * 60.0);
    assert_eq!(got.len(), 1);
    let (id, ts, data) = &got[0];
    assert_eq!(id, "GTIL1");
    assert_eq!(*ts, t0 + 150.0, "mẫu đặt ở giữa khoảng 5 phút");
    let inv = &data["inverter"];
    assert_eq!(inv["outputPower"], 224.48);
    assert_eq!(inv["limiterPower"], 31.25);
    assert_eq!(inv["acVoltage"], 218.67);
    assert_eq!(inv["dcVoltage"], 39.46);
    assert_eq!(inv["temperature"], 37.0);
    assert!(inv.get("kwh_today").is_none() && data["_source"] == "cloud" && data["hasData"] == true);
}
