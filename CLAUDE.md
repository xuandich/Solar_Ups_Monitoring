# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## HARD RULES — device safety: MPPT charger & Grid Inverter (critical)

- **NEVER call any reset-type endpoint or any state-changing request on the MPPT device** (e.g. `/api/reset`, `/api/wifi/config`, `/api/wifi/scan`, OTA/update, factory/restart-like paths), not even via GET and not even "just to probe". A GET to `/api/reset` once reset the device (2026-10-02): it dropped off WiFi, lost its daily counter and part of its total counter, and needed manual intervention.
- Firmware analysis (v2.3.3, 2026-10-02) shows the ESP exposes: `/api/status`, `/api/charger/data` (safe, read-only) and `/api/reset` (ties to "[WIFI] Resetting all configs" + restart), `/api/device/reset-id` (POST, generates a NEW random device ID), `/api/mqtt/config`, `/api/wifi/config`, `/api/wifi/scan`, `/api/stm32/ota/upload`, `/update` — **all of these except the first two are forbidden.** There is no history/log endpoint in the firmware.
- The ONLY allowed requests to the MPPT's local HTTP server are the two known read-only endpoints: `GET /api/status` and `GET /api/charger/data`. Do not guess or enumerate other paths on the device; it is a small ESP that can hang or reboot under burst requests.
- **Grid Inverter** (`GTIL…` device ID, the "Grid Inverter" entry in `config.toml`'s `[[local_devices]]`, ESP v2.3.7): the only allowed requests are `GET /api/status` and `GET /api/data` (read-only; returns the `inverter` block; first read approved by the user on 2026-10-30). It answers `/api/charger/data` with 404 — `MQSolarApiClient.fetch_data()` probes that path once while detecting the endpoint, which is fine. Its firmware hasn't been analysed: assume it exposes the same forbidden endpoints as the MPPT (reset, device ID, Wi-Fi, MQTT, OTA/update) and never call them. Its `/api/status` reports `device_type: 0` just like the MPPT, so the type can't be told from it — the `inverter` key in `/api/data` is what identifies it.
- `MQSolarApiClient.fetch_data()` (both copies) skips a poll unless `/api/status` returned a `deviceId`, and never guesses `/api/data` when the `/api/charger/data` probe fails (it retries next poll). Before this, a startup timeout stored the MPPT's readings under its IP as a second "device" (polluting `mqsolar_energy.json`, the DB and the cloud/Drive sync, which then failed with 403 / "backup file not found").
- Any new device endpoint must be explicitly approved by the user first, one request at a time, never in a loop.

## Repository overview

This repo contains **two separate, independently deployable implementations** that talk to the same physical hardware (Mạnh Quân Solar MPPT charger and grid-tie inverter):

1. **`app/` + `main.py`** — a standalone FastAPI service (no Home Assistant dependency). This is the active area of development.
2. **`custom_components/local_mqsolar/`** — a Home Assistant HACS integration (config flow, coordinator, sensors) for the same devices.

`app/mqsolar_client.py` intentionally mirrors the device-communication logic in `custom_components/local_mqsolar/api.py` (local HTTP + cloud WebSocket protocol) so behavior stays consistent between the two implementations. When fixing a protocol-level bug (parsing, auth, polling behavior), check whether it applies to both.

## Rust port (`rust/`) — for the OpenWrt router

`rust/` is a Rust rewrite of `app/` + `main.py` (single static binary, same `config.toml` / `mqsolar.db` / `mqsolar_energy.json` / JSON API; the dashboard HTML is embedded with `include_str!`, so editing `app/static/index.html` needs a rebuild). Module map: `client.rs` ↔ `mqsolar_client.py` (device safety rules live here), `poller.rs`, `storage.rs`, `energy.rs`, `cloud_sync.rs`, `drive_sync.rs`, `server.rs`, `discovery.rs`. When changing protocol/energy/rollup logic in `app/`, mirror it in `rust/src/` and regenerate `rust/tests/fixtures/parity.json` (generator snippet: see git history of that file's commit) — `TZ=UTC cargo test --release` must pass. The write direction (`rust/src/push.rs`, enabled by `[drive_backup] push_enabled`) POSTs 3-minute sample packets (2 new + 1 overlapping minute, with `session`/`seq` so each router boot is a distinct start point) to the Apps Script `doPost` in `google_apps_script/mqsolar_backup.gs`; Drive keeps 24 h; at startup `push::restore` reads them back (`action=live`) into the RAM DB (`mode='restore'`, only samples older than this boot, hourly rows only where missing). Build for the router with `rust/build-openwrt.sh` (needs `zig`; `pip install ziglang` into a scratch venv works). Deployment: `rust/README.md` (router config template `rust/openwrt/config.router.toml`: binds only the LAN + ZeroTier IPs via `host = [..]`, NO data on flash: DB + `mqsolar_energy.json` in RAM `/tmp` via `db_path`/`energy_path`, 2-day retention; totals are rebuilt from the cloud (`[cloud_api] daily_lookback_days`) after each boot, so a fresh/empty energy state flags today's entry to take max(live, cloud); the Grid Inverter 24h chart is also rebuilt from the cloud's 5-minute stats `type=Grid-Tie Inverter` → raw rows with `mode='cloud'`, idempotent). Never kill processes by name pattern when testing (`pkill -f`/`ps | grep`): the user's real service runs the same binary name — find test PIDs by their test port with `ss -ltnp`.

### Statistics page (`/stats`, `app/static/stats.html`)

Separate page (embedded like index.html; Rust only — the Python app has no grid tracker, so `/stats` and `/api/stats` exist only in `rust/`), opened from the stats button next to the sync button on the dashboard; the "Tổng quan hệ thống" link goes back. `GET /api/stats?unit=hour|day|month&from=YYYY-MM-DD&to=YYYY-MM-DD` (`rust/src/stats.rs`) returns kWh buckets for Solar (battery side, same per-day numbers as the KPI) and Lấy lưới (grid import). The page calls it twice (period + previous period) and draws grouped bars, Solar amber / Lấy lưới rose (same colours as the flow diagram). Hourly values: Solar = hourly avg `chargingPower` × 0.91, grid = positive part of raw `limiterPower` integrated; both only exist within the DB retention (router: 2 days), older hourly slots come back `null`.

### Deploying to the router — always over SSH

Always deploy the router binary over SSH (user's standing instruction). Deploy only when the user asks. Steps (run from `rust/`):

```bash
PATH=<zig venv>/bin:$PATH ./build-openwrt.sh        # then TZ=UTC cargo test --release
R=root@192.168.2.1                                   # LAN IP; if this machine is on 192.168.1.x (no route), use the ZeroTier IP root@192.168.191.2
B=target/armv7-unknown-linux-musleabihf/release/mqsolar
ssh $R 'cat > /opt/mqsolar/mqsolar.new' < $B         # NOT scp: the router has no sftp-server
ssh $R 'cd /opt/mqsolar && cp mqsolar mqsolar.old && mv mqsolar.new mqsolar && chmod +x mqsolar && /etc/init.d/mqsolar restart'
```

`mqsolar.old` stays on the router for rollback. The restart wipes the RAM data; month/year/total energy and the grid totals are rebuilt from the cloud within about a minute, so check `/api/status` after a minute rather than right away.

## Commands

```bash
uv sync                              # install deps (uses uv + pyproject.toml/uv.lock)
cp config.example.toml config.toml   # required before first run

./start.sh                           # run in background, PID in mqsolar.pid, logs to mqsolar.log
./stop.sh                            # graceful stop (SIGTERM, waits 10s, then SIGKILL)
uv run python main.py                # run in foreground

./scan.sh                            # scan local /24 subnet, auto-append found devices to config.toml
```

There is no test suite, linter, or formatter configured in this repo — don't assume `pytest`/`ruff`/etc. are available.

## Architecture (standalone service in `app/`)

Everything is asyncio/FastAPI. Data flows one direction: **Poller (in-memory) → Storage (SQLite, optional) → REST API → static HTML dashboards**.

- **`config.py`** — parses `config.toml` (tomllib) into `AppConfig`. Two independent device sources can be configured simultaneously: `[[local_devices]]` (LAN HTTP) and `[cloud]` (single WebSocket connection, multiple `device_ids`).
- **`poller.py`** (`Poller`) — one asyncio task per device (or one shared task for all cloud devices). Keeps the latest reading per `device_id` in `self.latest` (a plain dict), which is what `/api/status` serves directly — **live data never goes through the DB**, so `/api/status` stays fast/fresh even if storage is disabled or slow.
- **`storage.py`** (`Storage`) — SQLite via `aiosqlite`, WAL mode. Two independent throttling layers, both configurable in `[polling]`:
  1. `raw_persist_interval_seconds` (default 120s) — the Poller only calls `insert_reading()` once per device per interval, regardless of `poll_interval` (default 2s). Controls *how much* raw data accumulates.
  2. `db_flush_interval_seconds` (default 600s) — inserted rows are buffered in RAM (`self._buffer`) and committed to disk in batches by `_flush_loop`, not per-insert. Controls *how often* disk writes happen. `close()` (called on graceful shutdown) flushes the buffer first, so `./stop.sh` never loses buffered data — only a hard kill can lose up to one flush interval.
  - Separately, background rollup tasks (`_run_rollup` every 600s, `_run_cleanup` every 3600s in `poller.py`) aggregate raw `readings` into `hourly_readings` and `daily_readings` for chart queries (`/api/chart`), and enforce `retention_days` / `chart_retention_days`. Rollups recompute the current *and* previous bucket each run, making them self-healing after a downtime gap.
  - Setting `storage_enabled = false` in `[polling]` disables all of the above (no inserts, no rollups, no cleanup) — `/api/history` and `/api/chart` then always return empty, but `/api/status` and the dashboards keep working from RAM only. This is the current state of the checked-in `config.toml` (used while iterating on data sources).
- **`server.py`** (`create_app`) — thin FastAPI layer over `poller.latest` and `storage`; see the README's API table for the endpoint list. `/api/devices` merges DB history (`storage.known_devices()`) with in-memory-only devices, since the DB is empty when `storage_enabled = false`.
- **`discovery.py` / `autoconfig.py`** — LAN scanning; `autoconfig.py` (used by `scan.sh`) additionally rewrites `config.toml` in place to append newly found devices under a `# --- Tự động thêm bởi app/autoconfig.py ---` marker, skipping hosts already present.
- **`app/static/index.html`** — the only page (2s auto-refresh): aggregated KPI column (MPPT only) plus the Energy Flow card (Solar → Battery → INV → Home, Grid → Home). `server.py` only serves `/`, there is no per-device route. See "Dashboard Energy Flow" below before editing it.

### Dashboard Energy Flow (`app/static/index.html`)

Rendered by `renderFlow()`, pure HTML/SVG (no images). The diagram lives in a 70 × 34 "em" design box: `.flow-inner` sets `font-size: 1.4286cqw` (container query on `.flow`) so everything scales with the card, and nodes/columns are positioned in em (`left`/`top` = centre), lines are SVG paths in the same units (`viewBox="0 0 70 34"`). Keep the two in sync when moving anything.

- **Data.** Solar = MPPT `chargingPower` (= pvV × pvI) + `pvVoltage`/`pvCurrent`; Battery = `batVoltage × batCurrent` (positive = charging); INV = inverter `outputPower`, temperature chip = inverter `temperature`; Grid = `limiterPower` (positive = importing, negative = exporting → dashes run backwards); Home = `outputPower + limiterPower` (the two trade off, their sum is the real load); Grid/Home voltage = inverter `acVoltage`.
- **Flow animation.** Solar (left of Battery, its W/V/A column to the left of the Solar node; Grid's column sits left of the Grid node and Home's right of the Home node) → Battery runs when `chargingPower > 0.5`, Battery → INV when inverter `outputPower > 0.5`, Grid ↔ INV by the sign of `limiterPower`, INV → Home when the load > 0.5. Missing device → node/column dimmed (`.off`) and values `--`.
- **24h chart** (below the flow card, `renderChart()`): two smooth area lines from raw `/api/history` of the Grid Inverter — Hòa lưới = `outputPower`, Lấy lưới = `limiterPower` — plus a live point for "now" (rows are flushed to disk in batches). Reloaded every 60 s; hidden when there is no inverter. Empty when `storage_enabled = false`.
- Inverter power/energy is excluded from the KPI totals (`extractMetrics` only reads the charger). Leftover `UPS` rows in the DB (`device_type = "UPS"`) are filtered out client-side.
- **Verify visually** before reporting a diagram change. `chromium-cli` isn't installed; use Playwright via `uv run --with playwright==1.64.1 python -I script.py` (run `playwright install chromium` once if `~/.cache/ms-playwright` is empty), serve `app/static` with `python3 -m http.server`, fake the data with `page.route("**/api/status", …)` and `page.route("**/api/devices", …)` (route handlers get `(route, request)`), screenshot at ~1300 px and ~420 px. Never test by touching the devices.

### MPPT energy: PV side vs battery side

The MPPT's own kWh counters (`powerToday`/`powerTotal`, and cloud `kwh_today`/`kwh_total`) measure the **PV side**. Measured (2026-10-02, 1 Hz integration): real energy into the battery = **0.91 ×** the counter (≈9% MPPT conversion loss). The dashboard's kWh/savings use `batToday/batMonth/batYear/batTotal`, which `poller.py` integrates from `batVoltage × batCurrent` (persisted in gitignored `mqsolar_energy.json`). Any kWh imported from the cloud or the device counter (history backfill, seeding) must be multiplied by 0.91 to stay on the same basis; hourly/daily DB rows imported that way carry `"_scaled": 0.91`.

Gaps while the machine is off are patched in two ways (`app/energy.py`, `app/cloud_sync.py`): a pause within one day is filled from the device counter's increase × 0.91 (the MPPT keeps counting); multi-day pauses/days with no local data are filled from the cloud REST stats. The cloud sync runs at startup and `sync_per_day` times a day (default 4, every 6 h) when `config.toml` has `[cloud_api] token` (a login JWT, not the WebSocket token); it also fills missing hourly rows in the DB. `[drive_backup] url/key` additionally reads the Google Drive JSON backup written by `google_apps_script/mqsolar_backup.gs` (an Apps Script web app, `doGet`, guarded by a shared secret key) in the same sync loop: it cross-checks hourly rows against local data (warns on large mismatches), fills missing hours and refreshes per-day cloud values. Per-day energy is `live + gap`, or `max(live + gap, cloud)` for flagged days, so a fully-measured day is never overwritten by the cloud.

## Config notes

`config.toml` is gitignored (contains a cloud API token and local network topology) — always edit it directly rather than assuming `config.example.toml` reflects the live setup. `mqsolar.db*`, `mqsolar.log`, `mqsolar.pid`, and `mqsolar.service` are also gitignored/host-local.

## Commit messages

Keep commit messages to a short title line only (a handful of words, imperative mood, e.g. `Add estimated battery discharge current`) — no body, no bullet points, no trailing blank lines.
