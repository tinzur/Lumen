FROM rust:1-slim-bookworm AS builder
WORKDIR /src
COPY lumen-rs/Cargo.toml lumen-rs/Cargo.lock* ./lumen-rs/
COPY lumen-rs/src ./lumen-rs/src
RUN cargo build --release --manifest-path lumen-rs/Cargo.toml

FROM debian:bookworm-slim
RUN mkdir -p /data && chmod 700 /data
COPY --from=builder /src/lumen-rs/target/release/lumen /usr/local/bin/lumen
ENV LUMEN_HOME=/data
ENV LUMEN_BIND=0.0.0.0
ENV LUMEN_PORT=8795
VOLUME ["/data"]
EXPOSE 8795
ENTRYPOINT ["/usr/local/bin/lumen"]
CMD ["serve", "--bind", "0.0.0.0", "--port", "8795"]
