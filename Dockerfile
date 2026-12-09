# Boot server: admin UI, agent API, TFTP and HTTP boot files in one container.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
# Remote builders download this from the server and build their own image.
RUN tar czf /source.tar.gz --exclude=./target --exclude=./.git --exclude=./data --exclude=./os/output --exclude=./os/buildroot .
RUN cargo build --release -p dmrboot-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libcap2-bin python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home /data dmrboot
COPY --from=build /src/target/release/dmrboot-server /usr/local/bin/dmrboot-server
COPY --from=build /source.tar.gz /usr/share/dmrboot/source.tar.gz
COPY tools/eeprom_recovery.py /usr/share/dmrboot/eeprom_recovery.py
# TFTP needs UDP 69; allow binding it without running as root.
RUN setcap cap_net_bind_service=+ep /usr/local/bin/dmrboot-server
USER dmrboot
ENV DMRBOOT_DATA=/data DMRBOOT_HTTP=0.0.0.0:8082 DMRBOOT_TFTP=0.0.0.0:69
VOLUME /data
EXPOSE 8082/tcp 69/udp
ENTRYPOINT ["/usr/local/bin/dmrboot-server"]
