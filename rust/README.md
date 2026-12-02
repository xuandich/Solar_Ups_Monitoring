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
opkg update && opkg install block-mount kmod-usb-storage kmod-usb3 kmod-fs-ext4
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
