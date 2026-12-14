FROM ubuntu:22.04

# --------------------------------------------------
# Build arguments
# --------------------------------------------------
ARG RUST_VERSION=stable
ARG LINUXDEPLOY_VERSION=continuous

# Ubuntu 22.04 keeps the AppImage's glibc requirement low (2.35).
ARG PACKAGES="ca-certificates build-essential curl wget pkg-config file rsync patchelf libfuse2 \
    libfontconfig1-dev libfreetype-dev \
    libxkbcommon-dev libwayland-dev libx11-dev"

# --------------------------------------------------
# Environment
# --------------------------------------------------
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH

# --------------------------------------------------
# System packages
# --------------------------------------------------
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ${PACKAGES}; \
    apt-get clean; \
    rm -rf /var/lib/apt/lists/*

# --------------------------------------------------
# Rust
# --------------------------------------------------
RUN set -eux; \
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal --default-toolchain "${RUST_VERSION}"; \
    chmod -R a+rX "${RUSTUP_HOME}" "${CARGO_HOME}"; \
    rustc --version; \
    cargo --version

# --------------------------------------------------
# linuxdeploy
# --------------------------------------------------
RUN set -eux; \
    mkdir -p /opt/linuxdeploy; \
    cd /opt/linuxdeploy; \
    wget -q \
      https://github.com/linuxdeploy/linuxdeploy/releases/download/${LINUXDEPLOY_VERSION}/linuxdeploy-x86_64.AppImage \
      -O linuxdeploy.AppImage; \
    chmod +x linuxdeploy.AppImage; \
    ./linuxdeploy.AppImage --appimage-extract; \
    mv squashfs-root linuxdeploy; \
    ln -s /opt/linuxdeploy/linuxdeploy/AppRun /usr/local/bin/linuxdeploy; \
    rm -f linuxdeploy.AppImage; \
    chmod -R a+rX /opt/linuxdeploy

WORKDIR /project
