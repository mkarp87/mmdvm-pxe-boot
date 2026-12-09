//! Calls to the boot server's agent API.

use std::time::Duration;

use dmrboot_core::wire::{ConfigReply, HeardRow, Heartbeat, HeartbeatReply, Hello, StreamBatch};
use sha2::{Digest, Sha256};

pub struct Client {
    agent: ureq::Agent,
    base: String,
}

#[derive(Debug)]
pub enum ApiError {
    /// Could not reach the server at all.
    Unreachable(String),
    /// The server answered with an error status.
    Refused(u16, String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Unreachable(e) => write!(f, "unreachable: {e}"),
            ApiError::Refused(code, body) => write!(f, "refused ({code}): {body}"),
        }
    }
}

impl Client {
    pub fn new(base: &str) -> Self {
        Self::with_timeout(base, Duration::from_secs(15))
    }

    /// For calls that must never hold anything up (the status page).
    pub fn with_timeout(base: &str, timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build();
        Client {
            agent: ureq::Agent::new_with_config(config),
            base: base.trim_end_matches('/').to_string(),
        }
    }

    fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T, ApiError> {
        let mut resp = self
            .agent
            .post(&format!("{}{}", self.base, path))
            .send_json(body)
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(ApiError::Refused(status, text));
        }
        resp.body_mut()
            .read_json::<T>()
            .map_err(|e| ApiError::Unreachable(format!("bad reply: {e}")))
    }

    pub fn hello(&self, h: &Hello) -> Result<ConfigReply, ApiError> {
        self.post("/api/agent/hello", h)
    }

    pub fn heartbeat(&self, hb: &Heartbeat) -> Result<HeartbeatReply, ApiError> {
        self.post("/api/agent/heartbeat", hb)
    }

    /// Long-poll notification. Commands and configuration still use the usual API.
    pub fn watch(
        &self,
        hello: &Hello,
        revision: i64,
        wait_secs: u64,
        sd: &dmrboot_core::wire::SdPolicy,
        ssh: &Option<dmrboot_core::wire::SshLogin>,
    ) -> Result<bool, ApiError> {
        self.post(
            "/api/agent/watch",
            &serde_json::json!({
                "hello": hello, "revision": revision, "wait_secs": wait_secs,
                "sd": sd, "ssh": ssh,
            }),
        )
    }

    /// Uploads RF calls and log lines.
    pub fn stream(&self, b: &StreamBatch) -> Result<(), ApiError> {
        let mut resp = self
            .agent
            .post(&format!("{}/api/agent/stream", self.base))
            .send_json(b)
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(ApiError::Refused(status, text));
        }
        Ok(())
    }

    /// This Pi's last heard list, with callsigns, from the server.
    pub fn last_heard(
        &self,
        serial: &str,
        mac: &str,
        limit: u32,
    ) -> Result<Vec<HeardRow>, ApiError> {
        let url = format!(
            "{}/api/agent/lastheard?serial={serial}&mac={}&limit={limit}",
            self.base,
            mac.replace(':', "%3A")
        );
        let mut resp = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            return Err(ApiError::Refused(status, String::new()));
        }
        resp.body_mut()
            .read_json()
            .map_err(|e| ApiError::Unreachable(format!("bad reply: {e}")))
    }

    /// The DMR ID list. `None` means it has not changed since `etag`.
    pub fn dmr_ids(
        &self,
        serial: &str,
        mac: &str,
        etag: Option<&str>,
    ) -> Result<Option<(String, String)>, ApiError> {
        let url = format!(
            "{}/api/agent/dmrids?serial={serial}&mac={}",
            self.base,
            mac.replace(':', "%3A")
        );
        let mut req = self.agent.get(&url);
        if let Some(e) = etag {
            req = req.header("If-None-Match", e);
        }
        let mut resp = req
            .call()
            .map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 304 {
            return Ok(None);
        }
        if status >= 400 {
            return Err(ApiError::Refused(status, String::new()));
        }
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = resp
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| ApiError::Unreachable(format!("bad reply: {e}")))?;
        Ok(Some((etag, body)))
    }

    /// Starts the download of this Pi's SD image. Returns the uncompressed
    /// size, its SHA-256 and the gzip stream.
    pub fn sd_image(
        &self,
        serial: &str,
        mac: &str,
        image: &str,
    ) -> Result<(u64, String, impl std::io::Read), String> {
        let url = format!(
            "{}/api/agent/sdcard?serial={serial}&mac={}&image={}",
            self.base,
            mac.replace(':', "%3A"),
            image.replace(
                |c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_',
                ""
            )
        );
        let mut resp = self.agent.get(&url).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(format!("server answered {status}: {}", text.trim()));
        }
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let size = header("x-image-size")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or("no image size from the server")?;
        let sha = header("x-image-sha256")
            .filter(|v| v.len() == 64)
            .ok_or("no image checksum from the server")?;
        let reader = resp
            .into_body()
            .into_with_config()
            .limit(4 * 1024 * 1024 * 1024)
            .reader();
        Ok((size, sha, reader))
    }

    /// One file of the EEPROM update staged for this Pi.
    pub fn eeprom_file(&self, serial: &str, mac: &str, file: &str) -> Result<Vec<u8>, String> {
        let url = format!(
            "{}/api/agent/eeprom?serial={serial}&mac={}&file={file}",
            self.base,
            mac.replace(':', "%3A"),
        );
        let mut resp = self.agent.get(&url).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(format!("server answered {status}: {}", text.trim()));
        }
        resp.body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| e.to_string())
    }

    /// Starts the download of one image's slot files (tar.gz). Returns the
    /// total size of the files and the stream.
    pub fn sd_slot(
        &self,
        serial: &str,
        mac: &str,
        image: &str,
    ) -> Result<(u64, impl std::io::Read), String> {
        let url = format!(
            "{}/api/agent/sdslot?serial={serial}&mac={}&image={}",
            self.base,
            mac.replace(':', "%3A"),
            image.replace(
                |c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_',
                ""
            )
        );
        let mut resp = self.agent.get(&url).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(format!("server answered {status}: {}", text.trim()));
        }
        let size = resp
            .headers()
            .get("x-slot-size")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or("no slot size from the server")?;
        let reader = resp
            .into_body()
            .into_with_config()
            .limit(4 * 1024 * 1024 * 1024)
            .reader();
        Ok((size, reader))
    }

    /// Downloads firmware and checks its SHA-256.
    pub fn firmware(&self, sha: &str, serial: &str) -> Result<Vec<u8>, String> {
        let url = format!("{}/api/agent/firmware/{sha}?serial={serial}", self.base);
        let mut resp = self.agent.get(&url).call().map_err(|e| e.to_string())?;
        if resp.status().as_u16() != 200 {
            return Err(format!("server answered {}", resp.status()));
        }
        let data = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        let got = hex::encode(Sha256::digest(&data));
        if !got.eq_ignore_ascii_case(sha) {
            return Err(format!("checksum mismatch: got {got}"));
        }
        Ok(data)
    }
}
