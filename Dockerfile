FROM rust:1.83-bookworm AS builder
WORKDIR /app
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/quilter /usr/local/bin/quilter
EXPOSE 7421 7422 7423/udp
ENTRYPOINT ["quilter", "--no-status"]
