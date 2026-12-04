#!/usr/bin/env bash
# Compila la biblioteca nativa Rust 1.100.1 (`nova_portable_core`) para 32 bits (armeabi-v7a)
# y 64 bits (arm64-v8a) usando cargo-ndk y la coloca en android/app/src/main/jniLibs.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUST_DIR="$ROOT_DIR/rust-core"
JNI_OUT_DIR="$ROOT_DIR/android/app/src/main/jniLibs"
BUILD_MODE="${1:-debug}"

mkdir -p "$JNI_OUT_DIR"

echo "Compilando núcleo Rust ($BUILD_MODE) para armeabi-v7a y arm64-v8a..."
if [ "$BUILD_MODE" = "release" ]; then
  cargo ndk \
    --manifest-path "$RUST_DIR/Cargo.toml" \
    -t armeabi-v7a \
    -t arm64-v8a \
    -p 26 \
    -o "$JNI_OUT_DIR" \
    build --release
else
  cargo ndk \
    --manifest-path "$RUST_DIR/Cargo.toml" \
    -t armeabi-v7a \
    -t arm64-v8a \
    -p 26 \
    -o "$JNI_OUT_DIR" \
    build
fi
