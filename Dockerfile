FROM rust:1.94.0-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo .cargo
COPY crates crates
COPY migrations migrations
RUN cargo build --release --locked --workspace --bins
FROM debian:bookworm-slim AS common
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 kepler && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin kepler
USER 10001:10001
FROM common AS admin
COPY --from=builder /src/target/release/kepler-payments-admin /usr/local/bin/kepler-payments-admin
ENTRYPOINT ["/usr/local/bin/kepler-payments-admin"]
FROM common AS runtime
COPY --from=builder /src/target/release/kepler-payments /usr/local/bin/kepler-payments
COPY --from=builder /src/target/release/kepler-payments-health /usr/local/bin/kepler-payments-health
ENV KEPLER_BIND=0.0.0.0:8080
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=6s --start-period=15s --retries=3 CMD ["/usr/local/bin/kepler-payments-health"]
ENTRYPOINT ["/usr/local/bin/kepler-payments"]
