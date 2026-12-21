# Build stage
FROM rust:trixie AS builder

# Deno runs the ./x build orchestrator (sets up the static-lib sysroot)
COPY --from=denoland/deno:bin /deno /usr/local/bin/deno

WORKDIR /usr/src/app

# clang/clang++ are required: cg3-rs hardcodes them (with ThinLTO) for its cmake
# and cc builds. lld is the matching LLVM linker (see linker wrapper below).
RUN apt-get update && apt-get install -y \
    cmake \
    build-essential \
    clang \
    lld \
    bison \
    flex \
    pkg-config \
    libboost-dev \
    libsqlite3-dev \
    && rm -rf /var/lib/apt/lists/*

# cg3's static libs contain clang ThinLTO bitcode. rustc would otherwise link
# with its bundled rust-lld (LLVM version mismatch); force clang + system lld.
# CARGO_TARGET_*_LINKER is honoured even though ./x sets its own RUSTFLAGS.
RUN printf '#!/bin/sh\nexec clang -fuse-ld=lld "$@"\n' > /usr/local/bin/clang-lld \
    && chmod +x /usr/local/bin/clang-lld
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/clang-lld

# Copy the build orchestrator and sources
COPY build ./build
COPY x build.rs Cargo.toml Cargo.lock index.html ./
COPY src ./src

# Build release binary via ./x: downloads the static-lib sysroot (provides static
# ICU via CG3_SYSROOT), then builds and strips the binary. An explicit --target
# also avoids ./x's target-cpu=native (only set for native/no-target builds).
RUN ./x build --target x86_64-unknown-linux-gnu

# The pahkat CLI the chart's init container runs to install the proofing
# bundle: the newest main/pahkat on the dev channel, checked as CI checks it
# before it is kept (see docker/fetch-pahkat.sh). Only the binary leaves
# this stage.
FROM rust:trixie AS pahkat

RUN apt-get update && apt-get install -y \
    b3sum \
    minisign \
    openssl \
    && rm -rf /var/lib/apt/lists/*

RUN cargo install box-cli --git https://github.com/bbqsrc/box \
    --rev bfdb748010e313595d03d013b4db057788538d73 --locked

COPY docker/fetch-pahkat.sh /usr/local/bin/fetch-pahkat
RUN fetch-pahkat /opt/pahkat

# Runtime stage
FROM debian:trixie-slim

# Install required packages
RUN dpkg --add-architecture amd64 && \
    apt-get update && apt-get install -y \
    wget \
    gnupg2 \
    ca-certificates \
    lsb-release \
    libicu76 \
    && rm -rf /var/lib/apt/lists/*

# Copy the binary from builder stage
COPY --from=builder /usr/src/app/target/x86_64-unknown-linux-gnu/release/divvun-worker-proofing /usr/local/bin/divvun-worker-proofing

COPY --from=pahkat /opt/pahkat/bin/pahkat /usr/local/bin/pahkat
RUN pahkat --version

# Create non-root user
RUN useradd -r -u 1000 proofing

# Create data directory and set permissions
RUN mkdir -p /data && chown proofing:proofing /data

USER proofing

EXPOSE 4000

# Health check for Kubernetes and Docker
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:4000/health || exit 1

ENTRYPOINT ["/usr/local/bin/divvun-worker-proofing"]
