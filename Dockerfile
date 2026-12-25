# Build stage
FROM rust:trixie AS builder

WORKDIR /usr/src/app

COPY build.rs Cargo.toml Cargo.lock ./
COPY pages ./pages
COPY src ./src

RUN cargo build --release --locked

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
    && rm -rf /var/lib/apt/lists/*

# Copy the binary from builder stage
COPY --from=builder /usr/src/app/target/release/divvun-worker-proofing /usr/local/bin/divvun-worker-proofing
RUN divvun-worker-proofing --version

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
