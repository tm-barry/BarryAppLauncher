#!/usr/bin/env bash

set -euo pipefail

if [ $# -lt 2 ]; then
    echo "Usage: $0 <project_root> <binary>"
    exit 1
fi


# --------------------------------------------------
# Configuration
# --------------------------------------------------

PROJECT_ROOT="$(realpath "$1")"
BINARY="$(realpath "$2")"

BUILD_DIR="$PROJECT_ROOT/build/AppImage-Release"
APPDIR="$BUILD_DIR/AppDir"

BIN_NAME="barryapplauncher"
APP_NAME="BarryAppLauncher"


# --------------------------------------------------
# Version
# --------------------------------------------------

APP_VERSION=$(grep -m1 '^version = ' "$PROJECT_ROOT/Cargo.toml" \
    | sed -E 's/version = "([^"]+)"/\1/')


if [ -z "$APP_VERSION" ]; then
    echo "Error: Could not determine application version"
    exit 1
fi


echo "================================"
echo "Building $APP_NAME"
echo "Version: $APP_VERSION"
echo "Project: $PROJECT_ROOT"
echo "Binary:  $BINARY"
echo "AppDir:  $APPDIR"
echo "================================"


# --------------------------------------------------
# Validate files
# --------------------------------------------------

if [ ! -f "$BINARY" ]; then
    echo "Error: Binary not found:"
    echo "  $BINARY"
    exit 1
fi


if [ ! -f "$PROJECT_ROOT/AppDir/usr/share/applications/$BIN_NAME.desktop" ]; then
    echo "Error: Desktop file missing"
    exit 1
fi


# --------------------------------------------------
# Prepare AppDir
# --------------------------------------------------

echo "Preparing AppDir..."

mkdir -p "$APPDIR"

rsync -a --delete \
    "$PROJECT_ROOT/AppDir/" \
    "$APPDIR/"

mkdir -p "$APPDIR/usr/bin"
cp "$BINARY" "$APPDIR/usr/bin/$BIN_NAME"


# --------------------------------------------------
# License
# --------------------------------------------------

if [ -f "$PROJECT_ROOT/LICENSE" ]; then
    echo "Copying license..."
    cp "$PROJECT_ROOT/LICENSE" "$APPDIR/LICENSE"
fi


# --------------------------------------------------
# Update desktop version
# --------------------------------------------------

DESKTOP_FILE="$APPDIR/usr/share/applications/$BIN_NAME.desktop"

sed -i \
    "s/{APP_VERSION}/$APP_VERSION/g" \
    "$DESKTOP_FILE"


# --------------------------------------------------
# Create AppImage
# --------------------------------------------------
# No Qt plugin needed: linuxdeploy only bundles the few shared libraries the
# binary links that aren't on its excludelist (fontconfig, freetype, glibc and
# the Wayland/X11 libraries winit loads at runtime come from the host).

echo "Creating AppImage..."

cd "$BUILD_DIR"

rm -f "$BUILD_DIR"/*.AppImage

linuxdeploy \
    --appdir="$APPDIR" \
    --output appimage


# --------------------------------------------------
# Rename output
# --------------------------------------------------

GENERATED=$(find "$BUILD_DIR" \
    -maxdepth 1 \
    -name "*.AppImage" \
    | head -n1)


if [ -z "$GENERATED" ]; then
    echo "Error: AppImage was not generated"
    exit 1
fi


ARCH=$(basename "$GENERATED" \
    | sed -E 's/.*-([^-]+)\.AppImage/\1/')


FINAL_NAME="$BUILD_DIR/${APP_NAME}-v${APP_VERSION}-${ARCH}.AppImage"


mv "$GENERATED" "$FINAL_NAME"


echo
echo "================================"
echo "AppImage created:"
echo "$FINAL_NAME"
echo "================================"
