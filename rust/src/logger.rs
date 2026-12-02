//! Logger tối giản, cùng định dạng với bản Python:
//! `2026-10-30 11:49:24,108 INFO mqsolar: ...`

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::util;

struct Logger;

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= log::max_level()
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let now = util::now();
        let ms = ((now.fract()) * 1000.0) as u32;
        let level = match r.level() {
            Level::Error => "ERROR",
            Level::Warn => "WARNING",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        };
        let target = r.target().replace("mqsolar::", "app.");
        eprintln!("{},{:03} {} {}: {}", util::fmt_local(now, "%Y-%m-%d %H:%M:%S"), ms, level, target, r.args());
    }

    fn flush(&self) {}
}

pub fn init() {
    let level = match std::env::var("RUST_LOG").unwrap_or_default().to_lowercase().as_str() {
        "error" => LevelFilter::Error,
        "warn" => LevelFilter::Warn,
        "debug" => LevelFilter::Debug,
        "trace" => LevelFilter::Trace,
        _ => LevelFilter::Info,
    };
    let _ = log::set_logger(&Logger).map(|()| log::set_max_level(level));
}
