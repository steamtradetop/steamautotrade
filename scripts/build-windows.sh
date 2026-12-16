#!/usr/bin/env bash
# Build the double-click Windows client: a single .exe with embedded Web UI.
# Requires: rustup target x86_64-pc-windows-gnu + mingw-w64 (x86_64-w64-mingw32-gcc).
# Output: dist/openscan-client.exe  -- copy this one file to any Windows machine and double-click.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== Ensure target =="
rustup target add x86_64-pc-windows-gnu

echo "== Build release EXE =="
cargo build --release -p openscan-client --target x86_64-pc-windows-gnu

echo "== Stage dist =="
mkdir -p dist
cp target/x86_64-pc-windows-gnu/release/openscan-client.exe dist/openscan-client.exe

echo "Done: dist/openscan-client.exe"
echo "Copy it to a Windows machine and double-click. It opens http://127.0.0.1:8080 in the browser."
echo "openscan.db is created next to the exe on first run; no setup, no env vars, no command line."
