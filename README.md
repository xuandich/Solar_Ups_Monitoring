# MQ Solar Local Monitor (Standalone)

Service độc lập, poll dữ liệu từ mạch MPPT Charger / Inverter hòa lưới
Mạnh Quân Solar (qua Local HTTP hoặc Cloud WebSocket), lưu lịch sử vào SQLite và expose REST/JSON API.
Chạy trực tiếp trên Ubuntu (venv/systemd), **không cần Home Assistant hay
HAOS**. Có hai bản cùng cấu hình/API: bản Python ở thư mục này và bản Rust trong
[`rust/`](rust/README.md) (một file binary nhỏ cho router OpenWrt, có thêm trang thống kê năng lượng).

![Dashboard tổng quan: số liệu tổng hợp, sơ đồ Energy Flow và đồ thị 24 giờ](docs/images/dashboard.png)

> Nếu bạn cần dùng qua Home Assistant, xem [readme.md](readme.md) — hướng dẫn
> cài `custom_components/local_mqsolar` (integration HACS gốc), độc lập với
> service ở đây.

## Cài đặt

```bash
uv sync
cp config.example.toml config.toml
```

Sau đó khai báo thiết bị theo 1 trong 2 cách:

- **Tự động quét mạng LAN** (giống bước "Quét mạng" trong config flow của HA):
  ```bash
  ./scan.sh
  ```
  Script sẽ dò toàn bộ dải mạng `/24` hiện tại, tự thêm các thiết bị tìm được
  vào khối `[[local_devices]]` trong `config.toml` (bỏ qua thiết bị đã có sẵn,
  chạy lại nhiều lần không bị trùng).
- **Nhập tay**: sửa trực tiếp `config.toml`, khai báo host thiết bị local
  và/hoặc token cloud.

### Bảo vệ ổ đĩa/SSD: 2 tầng giảm tải, tách rời tần suất poll

Poll thiết bị vẫn mỗi `interval_seconds` (mặc định 2s) — số liệu live
(`/api/status`, trang dashboard) luôn tươi mới ở tần suất này vì lấy trực
tiếp từ bộ nhớ của Poller, không qua DB. Việc lưu xuống bảng dữ liệu thô
tách thành 2 tầng độc lập:

1. **Giảm khối lượng dữ liệu** — chỉ *lấy mẫu* để lưu 1 lần mỗi
   `raw_persist_interval_seconds` (mặc định 120s = 2 phút) cho mỗi thiết
   bị, thay vì mọi lần poll (giảm ~60 lần dung lượng tích luỹ: ≈10 MB thay
   vì ≈618 MB cho 30 ngày/thiết bị).
2. **Giảm tần suất ghi đĩa** — các mẫu ở bước 1 lại được đệm trong RAM và
   chỉ commit xuống đĩa theo lô mỗi `db_flush_interval_seconds` (mặc định
   600s = 10 phút), thay vì fsync ngay từng mẫu.

Đặt `storage_enabled = false` trong `[polling]` để **tắt hẳn** việc lưu
xuống đĩa (không ghi readings, không rollup, không cleanup) — chỉ hiển thị
số liệu live từ RAM, `/api/history`/`/api/chart` luôn trả rỗng. Phù hợp khi
đang thử nghiệm/đổi nguồn dữ liệu, chưa muốn DB tích luỹ. Bật lại bất kỳ lúc
nào bằng cách đổi về `true` rồi restart.

Kết hợp mặc định: mỗi thiết bị thực sự ghi đĩa ~1 lần/10 phút, gộp ~5 mẫu
mỗi lần. DB cũng bật sẵn `journal_mode=WAL`. Dừng êm (`./stop.sh`) luôn
flush hết phần đang đệm trước khi thoát — **không mất dữ liệu** khi
restart/deploy bình thường; chỉ mất tối đa `db_flush_interval_seconds` gần
nhất nếu tiến trình bị kill đột ngột (mất điện, `kill -9`). Không ảnh
hưởng biểu đồ giờ/ngày/tháng (đã có bảng tổng hợp riêng, tính lại mỗi 10
phút).

## Chạy

```bash
./start.sh   # chạy nền, PID lưu ở mqsolar.pid, log ở mqsolar.log
./stop.sh    # dừng êm (SIGTERM), tự kill -9 nếu sau 10s vẫn chưa thoát
```

Hoặc chạy foreground để xem log trực tiếp:

```bash
uv run python main.py
```

Mặc định server nghe ở `0.0.0.0:8000` (đổi trong `config.toml`).

## API

| Endpoint | Mô tả |
| --- | --- |
| `GET /health` | Kiểm tra service còn sống |
| `GET /api/status` | Dữ liệu mới nhất của tất cả thiết bị (`{device_id: data}`) |
| `GET /api/status/{device_id}` | Dữ liệu mới nhất của 1 thiết bị |
| `GET /api/devices` | Danh sách thiết bị đã từng ghi nhận (kèm `last_seen`) |
| `GET /api/history/{device_id}?since=&until=&limit=` | Lịch sử đọc (unix timestamp) |
| `GET /api/chart/{device_id}?range=12h\|day\|month` | Dữ liệu đồ thị đã tổng hợp theo giờ/ngày |
| `POST /api/sync` | Đồng bộ ngay từ cloud / Google Drive (`GET` trả kết quả lần gần nhất) |
| `GET /api/stats?unit=hour\|day\|month&from=YYYY-MM-DD&to=YYYY-MM-DD` | Điện năng Solar / lấy lưới (kWh) theo giờ, ngày hoặc tháng — **chỉ có ở bản Rust** |
| `GET /api/scan` | Quét mạng LAN nội bộ tìm thiết bị local (giống config flow HA) |
| `GET /docs` | Swagger UI (FastAPI) |

## Giao diện xem trực tiếp

| URL | Nội dung |
| --- | --- |
| `GET /` | **Tổng quan hệ thống**: số liệu tổng hợp (công suất hiện tại, điện năng hôm nay/tháng/năm/tích luỹ + tiền tiết kiệm, điện lấy lưới) + sơ đồ Energy Flow (Solar → Battery → INV → Home, Grid → Home) + đồ thị 24 giờ Hòa lưới / Lấy lưới, tự refresh mỗi 2 giây |
| `GET /stats` | **Thống kê năng lượng** (chỉ bản Rust): cột Solar vs Lấy lưới theo Ngày / Tháng / Năm / Tùy chọn, luôn so sánh với kỳ liền trước |

Màu dùng thống nhất ở mọi nơi: **Solar** hổ phách, **Battery** xanh lam, **Home / Hòa lưới** xanh lá, **Lấy lưới** đỏ hồng.

### Trang thống kê năng lượng

Mở bằng nút biểu đồ cột cạnh nút đồng bộ ở trang chính; chữ "Tổng quan hệ thống" ở góc trên dẫn về trang chính.
Mỗi chế độ vẽ **2 cột cạnh nhau trong cùng một đồ thị**: kỳ hiện tại (cột đặc) và kỳ trước (cột **sọc chéo**, cùng màu
nên vẫn phân biệt được Solar / Lấy lưới). Biểu đồ tự giãn theo chiều rộng và chiều cao cửa sổ (không có thanh cuộn
dọc trên màn hình lớn hơn 700 px), di chuột / chạm vào cột để xem số liệu chi tiết, bấm vào ô Solar / Lấy lưới
bên dưới để ẩn/hiện từng loại.

| Chế độ | Trục X | So sánh với |
| --- | --- | --- |
| Ngày | 24 giờ | ngày hôm trước |
| Tháng | các ngày trong tháng | tháng trước |
| Năm | 12 tháng | năm trước |
| Tùy chọn | từng ngày trong khoảng chọn (1 ngày thì theo giờ) | khoảng liền trước có cùng độ dài |

**Theo ngày** (hôm nay vs hôm qua) — theo giờ:

![Thống kê theo ngày](docs/images/stats-day.png)

**Theo tháng** (tháng này vs tháng trước) — theo ngày:

![Thống kê theo tháng](docs/images/stats-month.png)

**Theo năm** (năm nay vs năm trước) — theo tháng:

![Thống kê theo năm](docs/images/stats-year.png)

**Tùy chọn** (một khoảng ngày bất kỳ, so với khoảng liền trước cùng độ dài):

![Thống kê tùy chọn](docs/images/stats-custom.png)

Ghi chú về số liệu:

- **Solar** là điện thực vào ắc quy (phía pin, đã nhân hệ số 0,91 so với bộ đếm của MPPT) — cùng con số với ô "Điện năng" ở trang chính.
- **Lấy lưới** chỉ tính chiều lấy điện từ lưới (`limiterPower` dương), không trừ phần bán ngược.
- Số liệu **theo giờ** lấy từ DB cục bộ nên chỉ có trong phạm vi lưu trữ (router: 2 ngày; máy thường: tuỳ `retention_days`);
  giờ cũ hơn hiển thị trống. Số liệu theo ngày/tháng/năm lấy từ bộ đếm năng lượng theo ngày nên có đủ lịch sử.
- Tỷ lệ % chênh lệch so với kỳ trước chỉ hiện khi kỳ hiện tại đã kết thúc (tránh so sánh nửa tháng với cả tháng).
- Ảnh trong README là dữ liệu mô phỏng, không phải số liệu thật.

## Chạy nền bằng systemd

```bash
cp mqsolar.service.example mqsolar.service
# sửa User= và đường dẫn WorkingDirectory/ExecStart cho đúng máy bạn
sudo cp mqsolar.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now mqsolar
```

## Cấu trúc

```
app/
  config.py          # đọc config.toml
  mqsolar_client.py   # client giao tiếp thiết bị (local HTTP + cloud WebSocket)
  discovery.py        # quét mạng LAN tìm thiết bị local
  autoconfig.py        # quét mạng + tự ghi thiết bị mới vào config.toml (dùng bởi scan.sh)
  storage.py           # lưu/đọc lịch sử SQLite
  poller.py            # vòng lặp poll + giữ dữ liệu mới nhất trong bộ nhớ
  server.py            # FastAPI app / route REST + trang HTML
  static/
    index.html          # trang chính: tổng hợp số liệu + sơ đồ Energy Flow + đồ thị 24 giờ
    stats.html          # trang thống kê năng lượng (/stats, phục vụ bởi bản Rust)
rust/                  # bản Rust (1 binary tĩnh cho router OpenWrt), xem rust/README.md
docs/images/           # ảnh minh hoạ trong README
main.py                # entrypoint, khởi động poller + uvicorn, xử lý SIGINT/SIGTERM
start.sh / stop.sh      # chạy / dừng service nền (PID + log file)
scan.sh                 # quét mạng LAN, tự thêm thiết bị mới vào config.toml
```

`app/mqsolar_client.py` không phụ thuộc `homeassistant` — logic giống hệt
`custom_components/local_mqsolar/api.py` nên hành vi giao tiếp thiết bị nhất
quán giữa hai bản triển khai.
