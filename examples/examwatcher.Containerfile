# Build and test image for the ExamWatcher repos under desmonika (examwatcher.nix):
# Rust 1.100.1 (api pins 1.100) plus the desktop app's native libraries.
# Taken from ~/ewmut/img/Containerfile, the image the hand-run queue used.
# desmonika tags the image with this file's store hash, so editing it rebuilds.
FROM docker.io/library/rust:1.100.1-slim-trixie
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config libssl-dev cmake clang git ca-certificates mold \
      python3 python-is-python3 libclang-dev libxcb1-dev libxrandr-dev libdbus-1-dev libpipewire-0.3-dev \
      libwayland-dev libegl-dev libgbm-dev libxkbcommon-dev libxkbcommon-x11-dev libwebkit2gtk-4.1-dev \
      libsoup-3.0-dev \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt
RUN cargo install --locked cargo-mutants
# Link with mold: flags after rustc's own, since cc honours the last -fuse-ld.
RUN printf '#!/bin/sh\nexec cc "$@" -fuse-ld=mold\n' > /usr/local/bin/mold-cc && chmod +x /usr/local/bin/mold-cc
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/mold-cc \
    CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TERM_COLOR=never
