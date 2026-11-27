#!/usr/bin/env bash
# 本地交叉编译 Windows exe(无需 GitHub CI)
#   ./build-win.sh   → 产物: hcflasher-dist/hcflasher.exe
set -e
TB=/home/daylong/docker/tauri-build/tb
$TB -p "$(pwd)/app" npm run build
$TB -p "$(pwd)" cargo xwin build --release --target x86_64-pc-windows-msvc -p hcflasher --features custom-protocol
mkdir -p hcflasher-dist
cp target/x86_64-pc-windows-msvc/release/hcflasher.exe hcflasher-dist/hcflasher.exe
echo "✅ hcflasher-dist/hcflasher.exe"
