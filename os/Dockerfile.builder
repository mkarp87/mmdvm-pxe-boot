FROM debian:bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential bc bison flex cpio rsync unzip file wget git ca-certificates \
      libssl-dev libncurses-dev python3 perl patch gzip bzip2 xz-utils \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m builder
ENV FORCE_UNSAFE_CONFIGURE=1
