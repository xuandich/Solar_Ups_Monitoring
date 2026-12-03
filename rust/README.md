# mqsolar (bản Rust)

Bản viết lại bằng Rust của service trong `app/` (Python), để chạy trên router OpenWrt: **một file binary tĩnh
~3 MB**, không cần Python/pip. Cùng `config.toml`, cùng định dạng `mqsolar.db` và `mqsolar_energy.json`, cùng
API JSON — dashboard (`app/static/index.html`) được nhúng sẵn vào binary (sửa HTML thì phải build lại).

Ngoài dashboard chính (`/`), bản Rust có thêm trang **Thống kê năng lượng** (`/stats`, API `GET /api/stats`) —
cột Solar vs Lấy lưới theo ngày/tháng/năm/tùy chọn, so với kỳ trước. Mô tả và ảnh minh hoạ: xem
[README chính](../README.md#trang-thống-kê-năng-lượng). Mã nguồn: `src/stats.rs` + `app/static/stats.html`.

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
**Không ghi dữ liệu vào flash của router.** Cách lưu:
- **Flash** (`/opt/mqsolar`): chỉ binary (~3 MB) và `config.toml` — app chỉ đọc, không ghi.
- **RAM** (`/tmp/mqsolar`, tmpfs): DB lịch sử và `mqsolar_energy.json` (số điện năng theo từng ngày). Chỉ giữ **2 ngày**
  (`retention_days` = `chart_retention_days` = 2) vì đồ thị chỉ hiển thị tối đa 24 giờ.
- **Cloud**: mọi số liệu cũ hơn. Khi khởi động (sau ~30–60 giây) app lấy thống kê theo ngày từ cloud
  (`daily_lookback_days`, router dùng 1500 ngày) để dựng lại số điện năng hôm nay/tháng/năm/tích luỹ, và vá lịch sử giờ
  của MPPT trong 2 ngày gần nhất. **Phải có `[cloud_api] token`** trong `config.toml`, nếu không số điện năng sẽ về 0
  sau mỗi lần khởi động lại.
- Reboot/mất điện: dữ liệu trong RAM mất, nhưng **cloud có lịch sử 5 phút của cả MPPT lẫn Grid Inverter** nên sau khoảng 30 giây
  app tự nạp lại vào RAM: MPPT vá các dòng theo giờ; Grid Inverter dựng lại đồ thị từ dòng 5 phút (`avg_out_power` = hòa
  lưới, `avg_limit_power` = lấy lưới, ...) trong phạm vi `chart_retention_days`. Phần đã nạp ghi với `mode = cloud`, lần
  đồng bộ sau (mỗi 6 giờ) không nhân đôi. Độ phân giải đồ thị: 5 phút cho phần lấy từ cloud, theo `raw_persist_interval_seconds`
  (router: 60 giây) cho phần đo trực tiếp.
- Lắng nghe đúng 2 địa chỉ `192.168.2.1` (LAN) và `192.168.191.2` (ZeroTier), cổng 8000.

```
# từ máy build (đã có binary ARMv7: ./build-openwrt.sh)
ssh root@192.168.2.1 'mkdir -p /opt/mqsolar'
scp target/armv7-unknown-linux-musleabihf/release/mqsolar root@192.168.2.1:/opt/mqsolar/
scp openwrt/config.router.toml root@192.168.2.1:/opt/mqsolar/config.toml   # rồi bổ sung [cloud_api] (+ [drive_backup])
scp openwrt/mqsolar.init root@192.168.2.1:/etc/init.d/mqsolar

# trên router
chmod +x /etc/init.d/mqsolar /opt/mqsolar/mqsolar
service mqsolar enable && service mqsolar start
logread -e mqsolar        # xem log;  dashboard: http://192.168.2.1:8000/  hoặc  http://192.168.191.2:8000/
```
Chỉ chạy MỘT nơi tại một thời điểm: dừng bản Python trên máy tính trước khi bật trên router (hai nơi cùng poll
thiết bị ESP nhỏ dễ làm nó treo).

## Đẩy lịch sử nhỏ lên Google Drive (chiều ghi)
Dữ liệu trên router nằm trong RAM nên mất khi khởi động lại. Cloud của hãng đã có lịch sử 5 phút của cả hai thiết bị (app tự nạp lại,
xem trên); phần đẩy lên Google Drive này là **tuỳ chọn**, để có độ phân giải 1 phút và một bản sao lưu độc lập khi cloud thiếu dữ liệu:
router tự đẩy lịch sử nhỏ lên Google Drive qua Apps Script (`doPost`):
- Cứ `push_sample_interval_seconds` (60 giây) lấy 1 mẫu mỗi thiết bị (V/A/W, nhiệt độ); cứ `push_interval_seconds`
  (120 giây) gửi một gói dài `push_window_seconds` (180 giây) = **2 phút mẫu mới + 1 phút mẫu cũ** chồng lên gói trước.
  Gói gửi lỗi thì mẫu chưa gửi được sẽ gửi bù ở lần sau.
- Mỗi gói có **`session`** (epoch giây lúc router khởi động — mỗi lần khởi động là một phiên mới, tức một điểm bắt đầu
  mới), **`seq`** (số thứ tự gói trong phiên, gói **0 là điểm bắt đầu**; số bị nhảy cách = có gói lỗi đã được gửi bù),
  `start`/`end` (ts mẫu đầu/cuối), và cờ `o` trên từng mẫu cũ chồng lên. Ghép lại: sắp theo (session, ts) rồi loại
  trùng theo (id, t, ts).
- Apps Script lưu mỗi giờ (UTC) một file `live_YYYYMMDDHH.json` và danh sách phiên `live_sessions.json`; file cũ hơn
  **24 giờ tự bị bỏ vào thùng rác**. Đọc lại: `<URL>?action=live&key=<WEBAPP_KEY>[&since=<epoch giây>]`.
- Bật bằng cách thêm vào khối `[drive_backup]` của config: `push_enabled = true` (mặc định tắt). Các khoá còn lại tuỳ chọn.
- **Khôi phục khi khởi động** (`push_restore`, mặc định bật cùng `push_enabled`): sau ~15 giây router đọc lại từ Drive
  (`action=live`) các mẫu của **các phiên trước** (ts nhỏ hơn lúc khởi động, trong phạm vi `chart_retention_days`), nạp vào
  DB trong RAM (cột `mode = restore`) và tạo lại dòng theo giờ cho những giờ **chưa có** (không ghi đè số đo local hay số
  cloud), rồi tính lại dòng theo ngày. Nhờ đó khi bản sao lưu cloud/Drive thiếu (nhất là Grid Inverter, vốn không có trên
  cloud) vẫn còn phần này để dựng lại. Khoảng thời gian router tắt vẫn là khoảng trống (đồ thị ngắt đường, không nối khống).

**Việc bạn phải làm một lần:** dán lại `google_apps_script/mqsolar_backup.gs` (đã có `doPost`) vào dự án trên
script.google.com, rồi *Quản lý triển khai → Chỉnh sửa → Phiên bản mới* (giữ nguyên `WEBAPP_KEY` và URL). Chưa làm
bước này thì đừng bật `push_enabled` (router sẽ chỉ ghi cảnh báo "thất bại").

## Router thực tế đã kiểm tra (Linksys WRT1200AC, 02/12/2026)
- OpenWrt 25.12.6, `mvebu/cortexa9`, `armv7l`, RAM 506 MB (còn trống ~400 MB) → binary ARMv7 musl chạy được.
- Quản lý gói là **apk**. Chưa cài `block-mount`/`kmod-usb-storage`/`kmod-fs-ext4`; có sẵn 3 cổng USB controller.
- **Flash nhỏ:** overlay chỉ 22 MB (trống ~13,5 MB), nên dữ liệu đặt hoàn toàn trong RAM (`/tmp` là tmpfs 247 MB, trống ~244 MB).
  Đừng ghi vào `/tmp/syscfg` (phân vùng cấu hình của firmware Linksys). Muốn giữ DB qua reboot thì gắn USB
  (`apk add block-mount kmod-usb-storage kmod-usb3 kmod-fs-ext4`) và đặt `db_path`/`energy_path` lên đó.
- Múi giờ router là `GMT0` → script khởi động đặt `SERVICE_TZ="ICT-7"`.
- Mạng: WAN `eth0` = 192.168.1.7 (cùng mạng với MPPT 192.168.1.20 và Grid Inverter 192.168.1.21, nên poll được
  qua WAN), LAN `br-lan` = 192.168.2.1, ZeroTier = 192.168.191.2. Cổng **8000 đang trống** (đang dùng: 22, 53, 80,
  443, 8088, 9993). Tường lửa: vùng `lan` và `zt` cho phép input, `wan` chặn → dashboard xem được ở
  `http://192.168.2.1:8000/` và `http://192.168.191.2:8000/`; từ mạng 192.168.1.x (phía WAN) cần thêm luật
  firewall nếu muốn truy cập.
