# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

WORKDIR /workspace

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY db ./db
COPY apps ./apps
COPY sdk ./sdk
COPY evidence ./evidence

RUN cargo build --release --locked --bins

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --shell /usr/sbin/nologin encore

COPY --from=builder /workspace/target/release/encore-proxy /usr/local/bin/encore-proxy
COPY --from=builder /workspace/target/release/encore-seller /usr/local/bin/encore-seller
COPY --from=builder /workspace/target/release/encore-worker /usr/local/bin/encore-worker
COPY --from=builder /workspace/target/release/encore-buyer /usr/local/bin/encore-buyer
COPY --from=builder /workspace/target/release/encore_verify /usr/local/bin/encore_verify
COPY --from=builder --chown=encore:encore /workspace/evidence /home/encore/evidence

USER encore
WORKDIR /home/encore

CMD ["encore-seller"]
