//! Keeps the DMR ID list in RAM current. The boot server imports the RadioID
//! list; this thread fetches it a few seconds after start (retrying until the
//! server answers) and then once a day. MMDVM-Host and the gateways reread the
//! file themselves (`Time=` in their lookup sections), so nothing restarts.

use std::thread;
use std::time::Duration;

use dmrboot_core::ini::RUN_DIR;

use crate::client::{ApiError, Client};
use crate::state::Shared;

const REFRESH: Duration = Duration::from_secs(24 * 3600);
const RETRY: Duration = Duration::from_secs(300);

pub fn run(shared: Shared) {
    let server = shared.lock().server_url.clone();
    if server.is_empty() {
        return;
    }
    let client = Client::with_timeout(&server, Duration::from_secs(300));
    let path = format!("{RUN_DIR}/DMRIds.dat");
    let mut etag: Option<String> = None;
    thread::sleep(Duration::from_secs(20));
    loop {
        let (serial, mac) = {
            let g = shared.lock();
            (g.id.serial.clone(), g.id.mac.clone())
        };
        let wait = match client.dmr_ids(&serial, &mac, etag.as_deref()) {
            Ok(None) => REFRESH,
            Ok(Some((tag, body))) => match write_atomic(&path, &body) {
                Ok(()) => {
                    shared.agent_log(format!(
                        "DMR ID list updated: {} entries",
                        body.lines().count()
                    ));
                    etag = Some(tag).filter(|t| !t.is_empty());
                    REFRESH
                }
                Err(e) => {
                    shared.agent_log(format!("cannot write the DMR ID list: {e}"));
                    RETRY
                }
            },
            // Not approved yet, or no list on the server yet: try again soon.
            Err(ApiError::Refused(..)) | Err(ApiError::Unreachable(_)) => RETRY,
        };
        thread::sleep(wait);
    }
}

fn write_atomic(path: &str, body: &str) -> std::io::Result<()> {
    let tmp = format!("{path}.new");
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, path)
}
