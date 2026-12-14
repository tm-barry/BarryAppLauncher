#!/usr/bin/env bash
set -euo pipefail

IMAGE_NAME="barryapplauncher-builder"

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BUILD_DIR="build/AppImage-Release"

echo "Building Docker image: $IMAGE_NAME"
docker build -t "$IMAGE_NAME" "$PROJECT_ROOT"

echo "Building AppImage..."
# CARGO_HOME / CARGO_TARGET_DIR live under build/ so the crate cache and
# compiled deps persist between runs, separate from the host's target/.
docker run --rm \
    -u "$(id -u):$(id -g)" \
    -v "$PROJECT_ROOT:/project" \
    -e CARGO_HOME="/project/$BUILD_DIR/cargo-home" \
    -e CARGO_TARGET_DIR="/project/$BUILD_DIR/target" \
    -e APPIMAGE_EXTRACT_AND_RUN=1 \
    "$IMAGE_NAME" \
    bash -c "
        cargo build --release --locked &&
        ./build_appimage.sh /project /project/$BUILD_DIR/target/release/barryapplauncher
    "

echo
echo "===================================="
echo "AppImage build complete"
echo "Output:"
echo "  $PROJECT_ROOT/$BUILD_DIR"
echo "===================================="
