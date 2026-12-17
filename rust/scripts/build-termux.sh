#!/usr/bin/env bash
# Build muse for Termux on Android (aarch64, bionic) using the Android NDK.
# Usage: ANDROID_NDK_HOME=/path/to/android-ndk-r27c bash scripts/build-termux.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "$NDK" ]; then
  for cand in "$HOME/workspace/tmp-ndk/android-ndk-r27c" "$HOME/Android/Sdk/ndk"/*; do
    [ -d "$cand/toolchains" ] && NDK="$cand" && break
  done
fi
[ -n "$NDK" ] && [ -d "$NDK/toolchains" ] || { echo "NDK not found; set ANDROID_NDK_HOME"; exit 1; }

API=24
BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$BIN/aarch64-linux-android${API}-clang"
export CXX_aarch64_linux_android="$BIN/aarch64-linux-android${API}-clang++"
export AR_aarch64_linux_android="$BIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$BIN/aarch64-linux-android${API}-clang"

rustup target add aarch64-linux-android >/dev/null 2>&1 || true
cargo build --release --target aarch64-linux-android

OUT="target/aarch64-linux-android/release/muse"
echo "built: $OUT"
file "$OUT" || true
