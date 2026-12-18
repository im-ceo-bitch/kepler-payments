FROM rust:1.94.0-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo .cargo
COPY crates crates
COPY migrations migrations
RUN cargo build --release --locked --workspace --bins
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 kepler && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin kepler
COPY --from=builder /src/target/release/kepler-payments /usr/local/bin/kepler-payments
COPY --from=builder /src/target/release/kepler-payments-admin /usr/local/bin/kepler-payments-admin
USER 10001:10001
ENV KEPLER_BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/kepler-payments"]
