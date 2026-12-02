# mqsolar (bản Rust)

Bản viết lại bằng Rust của service trong `app/` (Python), để chạy trên router OpenWrt: **một file binary tĩnh
~3 MB**, không cần Python/pip. Cùng `config.toml`, cùng định dạng `mqsolar.db` và `mqsolar_energy.json`, cùng
API JSON — dashboard (`app/static/index.html`) được nhúng sẵn vào binary (sửa HTML thì phải build lại).

## Quy tắc an toàn thiết bị
Giống bản Python (xem CLAUDE.md): chỉ gọi `GET /api/status` + `GET /api/charger/data` (MPPT) và
`GET /api/status` + `GET /api/data` (Grid Inverter). Logic dò endpoint nằm ở `src/client.rs`; đừng thêm đường dẫn mới.

## Dùng
```
mqsolar                      # đọc ./config.toml
mqsolar --config /đường/dẫn/config.toml
mqsolar --scan               # quét LAN, ghi thiết bị mới vào config.toml rồi thoát
```
`db_path` trong config và `mqsolar_energy.json` được hiểu theo thư mục chạy / thư mục chứa config.toml.

## Build
```
cd rust
cargo build --release                 # cho máy hiện tại
./build-openwrt.sh                    # cho router ARMv7 (WRT1200AC): target/armv7-unknown-linux-musleabihf/release/mqsolar
TZ=UTC cargo test --release           # kiểm thử đối chiếu với bản Python (tests/fixtures/parity.json)
```
Fixture sinh bằng chính `app/*.py` (storage._average_payloads, cloud_sync.*, EnergyTracker).

## Cài lên OpenWrt (WRT1200AC)
DB và file điện năng **nên đặt trên USB** (flash NAND mòn khi ghi liên tục, và `sysupgrade` xoá overlay).
```
# trên router
# OpenWrt 25.x dùng apk (bản cũ hơn dùng: opkg update && opkg install ...)
apk update && apk add block-mount kmod-usb-storage kmod-usb3 kmod-fs-ext4
# gắn USB (ext4) vào /mnt/usb (LuCI: System > Mount Points), rồi:
mkdir -p /mnt/usb/solar

# từ máy build
scp target/armv7-unknown-linux-musleabihf/release/mqsolar root@<router>:/mnt/usb/solar/
scp ../config.toml  root@<router>:/mnt/usb/solar/            # chứa token, đừng mở cổng ra WAN
scp ../mqsolar.db ../mqsolar_energy.json root@<router>:/mnt/usb/solar/   # (tuỳ chọn) giữ lịch sử
scp openwrt/mqsolar.init root@<router>:/etc/init.d/mqsolar

# trên router
chmod +x /etc/init.d/mqsolar /mnt/usb/solar/mqsolar
service mqsolar enable && service mqsolar start
logread -e mqsolar            # xem log;  dashboard: http://<router>:8000/
```
Chỉ chạy MỘT nơi tại một thời điểm: dừng bản Python trên máy tính trước khi bật trên router (hai nơi cùng poll
thiết bị ESP nhỏ dễ làm nó treo).

## Router thực tế đã kiểm tra (Linksys WRT1200AC, 02/12/2026)
- OpenWrt 25.12.6, `mvebu/cortexa9`, `armv7l`, RAM 506 MB (còn trống ~400 MB) → binary ARMv7 musl chạy được.
- Quản lý gói là **apk**. Chưa cài `block-mount`/`kmod-usb-storage`/`kmod-fs-ext4`; có sẵn 3 cổng USB controller.
- **Flash nhỏ:** overlay chỉ 22 MB (trống ~13,5 MB) — vừa binary (~3 MB) nhưng KHÔNG đủ chỗ cho `mqsolar.db` hiện có
  (~11 MB) cộng thêm dữ liệu mới → cần USB, hoặc giảm `retention_days`/`chart_retention_days`. Đừng ghi vào
  `/tmp/syscfg` (phân vùng cấu hình của firmware Linksys).
- Múi giờ router là `GMT0` → script khởi động đặt `SERVICE_TZ="ICT-7"`.
- Mạng: WAN `eth0` = 192.168.1.7 (cùng mạng với MPPT 192.168.1.20 và Grid Inverter 192.168.1.21, nên poll được
  qua WAN), LAN `br-lan` = 192.168.2.1, ZeroTier = 192.168.191.2. Cổng **8000 đang trống** (đang dùng: 22, 53, 80,
  443, 8088, 9993). Tường lửa: vùng `lan` và `zt` cho phép input, `wan` chặn → dashboard xem được ở
  `http://192.168.2.1:8000/` và `http://192.168.191.2:8000/`; từ mạng 192.168.1.x (phía WAN) cần thêm luật
  firewall nếu muốn truy cập.
