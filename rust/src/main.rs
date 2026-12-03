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
mod push;
mod server;
mod stats;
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

fn serve(listener: tokio::net::TcpListener, app: axum::Router, mut stop: tokio::sync::watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        log::info!("Listening on http://{}", listener.local_addr().map(|a| a.to_string()).unwrap_or_default());
        let shutdown = async move {
            let _ = stop.wait_for(|v| *v).await;
        };
        if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
            log::error!("Server lỗi: {e}");
        }
    })
}

/// Địa chỉ chưa bind được lúc khởi động (vd giao diện ZeroTier chưa lên): thử lại mỗi 10 giây cho tới khi được.
fn serve_when_bindable(addr: SocketAddr, app: axum::Router, mut stop: tokio::sync::watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if *stop.borrow() {
                return;
            }
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                let _ = serve(l, app, stop).await;
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
                _ = stop.changed() => {}
            }
        }
    })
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

    // Địa chỉ lắng nghe: một hoặc nhiều IP (vd router: IP LAN + IP ZeroTier).
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for h in &config.server_hosts {
        match (h.as_str(), config.server_port).to_socket_addrs().ok().and_then(|mut a| a.next()) {
            Some(a) => addrs.push(a),
            None => {
                log::error!("Địa chỉ lắng nghe không hợp lệ: {h}:{}", config.server_port);
                return 1;
            }
        }
    }

    // Bind TRƯỚC khi khởi tạo storage/poller để báo lỗi sớm nếu cổng đang bận. Địa chỉ chưa bind được vì
    // lý do khác (vd giao diện ZeroTier chưa lên lúc khởi động) sẽ được thử lại ngầm mỗi 10 giây.
    let mut ready = Vec::new();
    let mut pending = Vec::new();
    let mut in_use = 0;
    for a in addrs {
        match tokio::net::TcpListener::bind(a).await {
            Ok(l) => ready.push(l),
            Err(e) => {
                if e.kind() == std::io::ErrorKind::AddrInUse {
                    in_use += 1;
                }
                log::warn!("Chưa bind được {a}: {e}");
                pending.push(a);
            }
        }
    }
    if ready.is_empty() && in_use == pending.len() && !pending.is_empty() {
        log::error!(
            "Cổng {0} đã có tiến trình khác sử dụng, không thể khởi động. Kiểm tra bằng: ss -ltnp | grep {0}",
            config.server_port
        );
        return 1;
    }

    let storage = match Storage::connect(&config.db_path, config.db_flush_interval) {
        Ok(s) => s,
        Err(e) => {
            log::error!("Không mở được DB {}: {e}", config.db_path);
            return 1;
        }
    };
    // Mặc định mqsolar_energy.json nằm cạnh config.toml (như bản Python); đặt `energy_path` để đổi (vd router: RAM).
    let energy_path = match &config.energy_path {
        Some(p) => PathBuf::from(p),
        None => config_path.parent().map(|p| p.to_path_buf()).unwrap_or_default().join("mqsolar_energy.json"),
    };
    let poller = Poller::new(config.clone(), storage.clone(), energy_path);
    poller.start().await;

    let app = server::router(poller.clone(), storage.clone());
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut servers = Vec::new();
    for l in ready {
        servers.push(serve(l, app.clone(), stop_rx.clone()));
    }
    for a in pending {
        servers.push(serve_when_bindable(a, app.clone(), stop_rx.clone()));
    }

    shutdown_signal().await;
    let _ = stop_tx.send(true);
    for s in servers {
        let _ = s.await;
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
