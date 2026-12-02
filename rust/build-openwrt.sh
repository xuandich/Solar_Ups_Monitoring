#!/usr/bin/env bash
# Build binary tĩnh cho router ARMv7 (Linksys WRT1200AC, OpenWrt mvebu/cortexa9).
# Cần: rustup target add armv7-unknown-linux-musleabihf, cargo-zigbuild và zig
# (nếu chưa có zig:  python3 -m venv /tmp/zigenv && /tmp/zigenv/bin/pip install ziglang
#  rồi chạy lại với PATH=/tmp/zigenv/bin:$PATH).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
TARGET="${TARGET:-armv7-unknown-linux-musleabihf}"
cargo zigbuild --release --target "$TARGET"
ls -l "target/$TARGET/release/mqsolar"
