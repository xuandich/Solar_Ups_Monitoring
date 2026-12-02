mod client;
mod cloud_sync;
mod config;
mod discovery;
mod drive_sync;
mod energy;
mod logger;
#[cfg(test)]
mod parity_tests;
mod poller;
mod server;
mod storage;
mod util;

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;

use poller::Poller;
use storage::Storage;

const USAGE: &str = "mqsolar [--config config.toml] [--scan]\n  --config  đường dẫn file cấu hình (mặc định ./config.toml)\n  --scan    quét mạng LAN và ghi thiết bị mới vào config.toml rồi thoát";

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("đăng ký SIGTERM");
    let mut int = signal(SignalKind::interrupt()).expect("đăng ký SIGINT");
    tokio::select! {
        _ = term.recv() => {},
        _ = int.recv() => {},
    }
}

async fn run() -> i32 {
    let mut config_path = PathBuf::from("config.toml");
    let mut scan = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => match args.next() {
                Some(p) => config_path = PathBuf::from(p),
                None => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            },
            "--scan" => scan = true,
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }

    if scan {
        let example = config_path.with_file_name("config.example.toml");
        return discovery::autoconfig(&config_path, &example).await;
    }

    let config = match config::load(&config_path) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            log::error!("{e}");
            return 1;
        }
    };

    // Bind cổng TRƯỚC khi khởi tạo storage/poller để báo lỗi sớm và gọn nếu cổng đang bận.
    let host = if config.server_host.is_empty() { "0.0.0.0" } else { config.server_host.as_str() };
    let addr: SocketAddr = match (host, config.server_port).to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => {
            log::error!("Địa chỉ lắng nghe không hợp lệ: {host}:{}", config.server_port);
            return 1;
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => {
            log::error!(
                "Cổng {0} đã có tiến trình khác sử dụng, không thể khởi động. Kiểm tra bằng: ss -ltnp | grep {0}",
                config.server_port
            );
            return 1;
        }
    };

    let storage = match Storage::connect(&config.db_path, config.db_flush_interval) {
        Ok(s) => s,
        Err(e) => {
            log::error!("Không mở được DB {}: {e}", config.db_path);
            return 1;
        }
    };
    // mqsolar_energy.json nằm cạnh config.toml (cùng chỗ với bản Python: thư mục gốc dự án).
    let energy_path = config_path.parent().map(|p| p.to_path_buf()).unwrap_or_default().join("mqsolar_energy.json");
    let poller = Poller::new(config.clone(), storage.clone(), energy_path);
    poller.start().await;

    log::info!("Listening on http://{}", listener.local_addr().map(|a| a.to_string()).unwrap_or_default());
    let app = server::router(poller.clone(), storage.clone());
    if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await {
        log::error!("Server lỗi: {e}");
    }

    log::info!("Shutting down...");
    poller.stop().await;
    storage.close().await;
    0
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    logger::init();
    std::process::exit(run().await);
}
