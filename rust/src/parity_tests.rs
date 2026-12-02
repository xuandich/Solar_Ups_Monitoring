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
