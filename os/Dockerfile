# Image builder service.
#
# Runs next to the boot server and shares its data folder. Builds started in
# the admin UI (Boot images page) are picked up from <data>/builds/, built with
# Buildroot and installed into <data>/images/, ready to activate.
#
#   docker compose up -d builder            (see docker-compose.yml)
#
# One-off build without the UI:
#   docker run --rm -v ./data:/data -v mmdvm-pxe-cache:/cache mmdvm-pxe-builder build 1.0.0
#
# Each image contains the agent from this repository, MMDVM-Host, DMRGateway,
# P25Gateway, mosquitto, stm32flash, dfu-util and the init scripts and settings
# files from os/external.
FROM debian:bookworm

ARG BUILDROOT_VERSION=2026.02.3

ENV DEBIAN_FRONTEND=noninteractive \
    BUILDROOT_VERSION=${BUILDROOT_VERSION} \
    FORCE_UNSAFE_CONFIGURE=1 \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH

# Buildroot host requirements.
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config bc bison flex cpio rsync unzip file wget curl git ca-certificates \
      libssl-dev libncurses-dev python3 python3-pip perl patch gzip bzip2 xz-utils locales \
    && sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen \
    && rm -rf /var/lib/apt/lists/*
ENV LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8

# Rust and zig, to cross-compile the agent as a static aarch64 binary.
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable \
    && rustup target add aarch64-unknown-linux-musl aarch64-unknown-linux-gnu \
    && pip3 install --break-system-packages ziglang \
    && cargo install --locked cargo-zigbuild \
    && rm -rf /usr/local/cargo/registry \
    && chmod -R a+rX /usr/local/rustup /usr/local/cargo

# Buildroot itself, pinned.
RUN git clone --depth 1 --branch "$BUILDROOT_VERSION" https://gitlab.com/buildroot.org/buildroot.git /opt/buildroot

# This repository (agent source, os/external) and the builder service.
COPY . /src
WORKDIR /src
RUN cargo build --release --locked -p dmrboot-builder \
    && install -m 0755 target/release/dmrboot-builder /usr/local/bin/dmrboot-builder \
    && rm -rf target /usr/local/cargo/registry

# Same user id as the boot server, so both can use the shared data folder.
RUN useradd --uid 10001 --home-dir /cache/home --no-create-home dmrboot \
    && mkdir -p /cache/home \
    && chown -R dmrboot /cache /src
USER dmrboot
ENV HOME=/cache/home DMRBOOT_DATA=/data

VOLUME ["/cache"]
ENTRYPOINT ["/usr/local/bin/dmrboot-builder"]
CMD ["serve"]
