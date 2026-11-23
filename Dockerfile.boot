FROM rust:1.83-bookworm AS builder
WORKDIR /app
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
ENV DEBIAN_FRONTEND=noninteractive
ENV PATH="/root/.cargo/bin:/usr/local/cargo/bin:${PATH}"
ENV CYANGRID_CONFIG_PATH="/etc/cyangrid/cyangrid-config.json"

# Install drivers, Mesa/Vulkan, networking, Rust bootstrap tools, and whiptail settings GUI
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    build-essential \
    pkg-config \
    libvulkan1 \
    libvulkan-dev \
    mesa-vulkan-drivers \
    libudev-dev \
    iproute2 \
    iputils-ping \
    whiptail \
    python3 \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal

COPY --from=builder /app/target/release/cyangrid /usr/local/bin/cyangrid
COPY boot/launch-settings.sh /usr/local/bin/cyangrid-settings
COPY boot/cyangrid-hotkey.service /etc/systemd/system/cyangrid-hotkey.service
RUN chmod +x /usr/local/bin/cyangrid-settings

EXPOSE 7421 7422 7423/udp
ENTRYPOINT ["cyangrid", "--no-status"]
