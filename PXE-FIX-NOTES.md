# PXE boot repair notes

Base: user-provided archive of commit 26b9323. All original archive entries are retained.

Changes: early firmware watchdog disabled for U-Boot paths only; HTTP retries, opt-in full-image TFTP fallback (`setenv dmr_allow_tftp yes`), size/hash verification, version-specific payload paths, diagnostic TFTP responses, startup bind validation, independent HTTP MSS (1200 default), image completeness checks, stage-one DHCP dependencies, and configuration-fragment cache invalidation. Network-only U-Boot stops at its console after exhausted attempts. SD fallback retains its existing restart behavior.

Deploy: preserve local Compose overrides, rebuild server and OS image, select the new image. Existing server addresses are not hardcoded. For an isolated watchdog test rebuild just the server with the watchdog change before deploying the full set.

Validation: shell syntax checks and original ZIP inventory comparison only. Rust compiler/Cargo and Docker are unavailable in this environment; Rust tests, Buildroot compilation, U-Boot command compatibility and hardware boot are not verified. DHCP next-server, actual MSS, memory placement, and watchdog behavior need hardware/network testing. Version pinning covers the two large payloads, not the entire firmware boot session. No guarantee of a successful boot.

Modified files:
- crates/core/src/boot.rs
- crates/core/src/sdcard.rs
- crates/server/src/images.rs
- crates/server/src/main.rs
- crates/server/src/tftp.rs
- crates/server/src/vfs.rs
- docker-compose.yml
- os/builder-entrypoint.sh
- os/external/board/dmrboot/busybox.fragment
- os/external/board/dmrboot/post-image.sh
- os/external/board/dmrboot/stage1/init
- os/external/board/dmrboot/uboot.fragment
