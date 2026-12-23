# syntax=docker/dockerfile:1
FROM rust:1.98-slim-bookworm AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential pkg-config libssl-dev ca-certificates clang libclang-dev cmake perl \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data

COPY --from=builder /app/target/release/kerna /usr/local/bin/kerna

ENV KERNA_BIND=0.0.0.0:8080
ENV KERNA_DATA_DIR=/data
ENV KERNA_ALLOWED_HOSTS=*

EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/kerna"]
CMD ["serve"]
