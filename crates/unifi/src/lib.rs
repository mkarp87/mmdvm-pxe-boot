//! Reads the camera list and stream addresses from a UniFi console, using
//! UniFi Protect's local integration API and an API key.
//!
//! Consoles usually have a certificate of their own making. The one seen on
//! the first connection is remembered and the key is only ever sent to it.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dmrboot_core::meshcore::{parse_fingerprint, parse_url, Url};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Site setting names.
pub const URL_SETTING: &str = "unifi_url";
pub const KEY_SETTING: &str = "unifi_api_key";
pub const CERT_SETTING: &str = "unifi_fingerprint";
/// Stored as the fingerprint when the certificate is publicly trusted.
pub const PUBLIC_CERT: &str = "public";

const API: &str = "/proxy/protect/integration/v1";
const TIMEOUT: Duration = Duration::from_secs(8);
/// For a whole load, so a slow console cannot hold the page forever.
const DEADLINE: Duration = Duration::from_secs(90);
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

pub const QUALITIES: [&str; 3] = ["low", "medium", "high"];

#[derive(Debug, PartialEq)]
pub struct Camera {
    pub name: String,
    pub url: String,
    pub fullscreen_url: Option<String>,
}

#[derive(Debug, Default)]
pub struct Loaded {
    pub cameras: Vec<Camera>,
    /// Cameras that were skipped or need attention.
    pub notes: Vec<String>,
}

/// `192.168.1.1` or `https://host[:port]` as a base address.
pub fn base_url(input: &str) -> Result<String, String> {
    let input = input.trim().trim_end_matches('/');
    let url = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let parsed = parse_url(&url)?;
    if !parsed.tls || !parsed.base.is_empty() {
        return Err("give the console's address only, like 192.168.1.1".into());
    }
    Ok(url)
}

#[derive(Debug)]
struct Pinned {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(end_entity.as_ref())[..] == self.fingerprint[..] {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the console's certificate has changed; save the UniFi settings again".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Accepts whatever certificate is shown, only to note its fingerprint. No
/// request is sent over such a connection.
#[derive(Debug)]
struct Look(Arc<CryptoProvider>);

impl ServerCertVerifier for Look {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The SHA-256 fingerprint of the certificate a console shows. The Pi has no
/// clock of its own, so it pins this rather than checking dates.
pub fn read_fingerprint(base: &str) -> Result<String, String> {
    let url = parse_url(base)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Look(provider)))
        .with_no_client_auth();
    let name = ServerName::try_from(url.host.clone()).map_err(|_| "bad host name")?;
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let mut tcp = connect(&url)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).map_err(|e| e.to_string())?;
    }
    let cert = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or("the console sent no certificate")?;
    Ok(Sha256::digest(cert.as_ref())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":"))
}

fn connect(url: &Url) -> Result<TcpStream, String> {
    let unreachable = || format!("cannot reach {}:{}", url.host, url.port);
    let tcp = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|_| unreachable())?
        .find_map(|a| TcpStream::connect_timeout(&a, TIMEOUT).ok())
        .ok_or_else(unreachable)?;
    tcp.set_read_timeout(Some(TIMEOUT)).ok();
    tcp.set_write_timeout(Some(TIMEOUT)).ok();
    Ok(tcp)
}

struct Console {
    url: Url,
    config: Arc<ClientConfig>,
    key: String,
    started: Instant,
}

impl Console {
    fn new(base: &str, key: &str, fingerprint: &str) -> Result<Console, String> {
        let key = key.trim().to_string();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_graphic()) {
            return Err("the API key is missing or has characters a key cannot have".into());
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?;
        let config = if fingerprint == PUBLIC_CERT {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            builder.with_root_certificates(roots).with_no_client_auth()
        } else {
            let fingerprint =
                parse_fingerprint(fingerprint).ok_or("the console's certificate was not read")?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pinned {
                    fingerprint,
                    provider,
                }))
                .with_no_client_auth()
        };
        Ok(Console {
            url: parse_url(base)?,
            config: Arc::new(config),
            key,
            started: Instant::now(),
        })
    }

    /// One request; returns the status and body. HTTP/1.0, so the answer is
    /// never chunked and ends when the console closes the connection.
    fn once(&self, method: &str, path: &str, body: &str) -> Result<(u16, Vec<u8>), String> {
        let (host, port) = (self.url.host.as_str(), self.url.port);
        let tcp = connect(&self.url)?;
        let name = ServerName::try_from(self.url.host.clone()).map_err(|_| "bad host name")?;
        let conn = ClientConnection::new(self.config.clone(), name).map_err(|e| e.to_string())?;
        let mut stream = StreamOwned::new(conn, tcp);
        let host_header = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let request = format!(
            "{method} {API}{path} HTTP/1.0\r\nHost: {host_header}\r\nX-API-KEY: {}\r\n\
             Accept: application/json\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.key,
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| e.to_string())?;
        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e.to_string()),
            }
            if data.len() > MAX_RESPONSE || self.started.elapsed() > DEADLINE {
                return Err("the console's answer was too large or too slow".into());
            }
        }
        let split = data
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("the console sent no HTTP answer")?;
        let status = String::from_utf8_lossy(&data[..split])
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or("the console sent no HTTP status")?;
        Ok((status, data[split + 4..].to_vec()))
    }

    /// A request that waits and tries again when the console says it is busy.
    fn json(&self, method: &str, path: &str, body: &str) -> Result<Value, String> {
        let mut tries = 0;
        loop {
            let (status, data) = self.once(method, path, body)?;
            match status {
                200 => {
                    return serde_json::from_slice(&data)
                        .map_err(|e| format!("unexpected answer from the console: {e}"))
                }
                429 if tries < 5 && self.started.elapsed() < DEADLINE => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(1));
                }
                401 | 403 => return Err("the console refused the API key".into()),
                404 => {
                    return Err("the console has no Protect integration API; update Protect".into())
                }
                s => return Err(format!("the console answered HTTP {s}")),
            }
        }
    }
}

/// A short name viewpie and the tile lines accept, unused so far.
fn camera_name(raw: &str, taken: &[Camera]) -> String {
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-');
    let name = if name.is_empty() { "camera" } else { name };
    let used = |n: &str| taken.iter().any(|c| c.name == n);
    if !used(name) {
        return name.to_string();
    }
    (2..)
        .map(|i| format!("{name}-{i}"))
        .find(|n| !used(n))
        .unwrap_or_default()
}

fn stream_url(streams: &Value, quality: &str) -> Option<String> {
    let url = streams.get(quality)?.as_str()?;
    // It goes into a one-line-per-camera list.
    (url.starts_with("rtsp") && !url.chars().any(|c| c.is_whitespace() || c.is_control()))
        .then(|| url.to_string())
}

/// Every camera with a stream of `quality` for its tile and, if different,
/// the high one for fullscreen. A missing stream is switched on.
pub fn load(base: &str, key: &str, fingerprint: &str, quality: &str) -> Result<Loaded, String> {
    let quality = QUALITIES
        .into_iter()
        .find(|q| *q == quality)
        .unwrap_or("medium");
    let console = Console::new(base, key, fingerprint)?;
    let list = console.json("GET", "/cameras", "")?;
    let list = list.as_array().ok_or("the console sent no camera list")?;
    let mut out = Loaded::default();
    for camera in list {
        let Some(id) = camera["id"]
            .as_str()
            .filter(|i| i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        else {
            continue;
        };
        let name = camera_name(camera["name"].as_str().unwrap_or(id), &out.cameras);
        let path = format!("/cameras/{id}/rtsps-stream");
        let mut streams = match console.json("GET", &path, "") {
            Ok(s) => s,
            Err(e) => {
                out.notes.push(format!("{name}: {e}"));
                continue;
            }
        };
        let missing: Vec<String> = [quality, "high"]
            .iter()
            .enumerate()
            .filter(|(i, q)| (*i == 0 || quality != "high") && stream_url(&streams, q).is_none())
            .map(|(_, q)| format!("\"{q}\""))
            .collect();
        if !missing.is_empty() {
            let body = format!("{{\"qualities\":[{}]}}", missing.join(","));
            // Some Protect versions refuse this; what exists is still used.
            if let Ok(made) = console.json("POST", &path, &body) {
                for q in QUALITIES {
                    if let Some(url) = stream_url(&made, q) {
                        streams[q] = Value::String(url);
                    }
                }
            }
        }
        let tile = [quality, "medium", "low", "high"]
            .into_iter()
            .find_map(|q| stream_url(&streams, q));
        let Some(url) = tile else {
            out.notes.push(format!(
                "{name}: no stream; turn on RTSPS for it in UniFi Protect"
            ));
            continue;
        };
        let fullscreen_url = stream_url(&streams, "high").filter(|h| *h != url);
        out.cameras.push(Camera {
            name,
            url,
            fullscreen_url,
        });
    }
    Ok(out)
}

/// Puts the loaded cameras into the list on the device page: a line with the
/// same name gets the new addresses, other lines stay, new cameras are added.
pub fn merge(existing: &str, loaded: &[Camera]) -> String {
    let line = |c: &Camera| match &c.fullscreen_url {
        Some(full) => format!("{} {} {full}", c.name, c.url),
        None => format!("{} {}", c.name, c.url),
    };
    let mut used = vec![false; loaded.len()];
    let mut out: Vec<String> = existing
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|old| {
            let name = old.split_whitespace().next().unwrap_or_default();
            match loaded.iter().position(|c| c.name == name) {
                Some(i) => {
                    used[i] = true;
                    line(&loaded[i])
                }
                None => old.to_string(),
            }
        })
        .collect();
    out.extend(
        loaded
            .iter()
            .zip(used)
            .filter(|(_, used)| !used)
            .map(|(c, _)| line(c)),
    );
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A pretend console; returns its address, fingerprint and request log.
    fn console() -> (String, String, Arc<std::sync::Mutex<Vec<String>>>) {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = made.cert.der().clone();
        let fingerprint = hex::encode(Sha256::digest(cert.as_ref()));
        let key = made.signing_key.serialize_der();
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.into()),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut s = StreamOwned::new(conn, tcp.unwrap());
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                // Read the headers and as much body as they announce.
                while let Ok(n) = s.read(&mut buf) {
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data);
                    let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let want = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        body.len() >= want
                    });
                    if done || n == 0 {
                        break;
                    }
                }
                if data.is_empty() {
                    continue;
                }
                let request = String::from_utf8_lossy(&data).into_owned();
                let first = request.lines().next().unwrap_or_default().to_string();
                seen.lock().unwrap().push(first.clone());
                let answer = if !request.contains("X-API-KEY: goodkey") {
                    ("401 Unauthorized", "")
                } else if first.contains("/v1/cameras ") {
                    (
                        "200 OK",
                        r#"[{"id":"aa1","name":"Front Door"},{"id":"bb2","name":"Front Door"}]"#,
                    )
                } else if first.starts_with("GET") {
                    ("200 OK", r#"{"high":null,"medium":null,"low":null}"#)
                } else if first.contains("aa1") {
                    (
                        "200 OK",
                        r#"{"high":"rtsps://c:7441/h?enableSrtp","medium":"rtsps://c:7441/m?enableSrtp"}"#,
                    )
                } else {
                    ("400 Bad Request", "")
                };
                let _ = write!(s, "HTTP/1.1 {}\r\n\r\n{}", answer.0, answer.1);
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        (base, fingerprint, log)
    }

    #[test]
    fn loads_cameras_and_switches_streams_on() {
        let (base, fingerprint, log) = console();
        let got = load(&base, "goodkey", &fingerprint, "medium").unwrap();
        assert_eq!(
            got.cameras,
            [Camera {
                name: "Front-Door".into(),
                url: "rtsps://c:7441/m?enableSrtp".into(),
                fullscreen_url: Some("rtsps://c:7441/h?enableSrtp".into()),
            }]
        );
        assert!(
            got.notes[0].starts_with("Front-Door-2: no stream"),
            "{:?}",
            got.notes
        );
        assert!(log.lock().unwrap().iter().any(|l| l.starts_with("POST")));
    }

    #[test]
    fn reads_the_fingerprint() {
        let (base, fingerprint, _) = console();
        let got = read_fingerprint(&base).unwrap();
        assert_eq!(parse_fingerprint(&got), parse_fingerprint(&fingerprint));
    }

    #[test]
    fn wrong_key_or_certificate() {
        let (base, fingerprint, log) = console();
        let e = load(&base, "badkey", &fingerprint, "low").unwrap_err();
        assert!(e.contains("refused the API key"), "{e}");
        log.lock().unwrap().clear();
        let e = load(&base, "goodkey", &"ab".repeat(32), "low").unwrap_err();
        assert!(e.contains("certificate has changed"), "{e}");
        // The key was never sent to the unknown certificate.
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn merging_keeps_other_lines() {
        let loaded = [
            Camera {
                name: "porch".into(),
                url: "rtsps://n/1".into(),
                fullscreen_url: None,
            },
            Camera {
                name: "yard".into(),
                url: "rtsps://n/2".into(),
                fullscreen_url: Some("rtsps://n/3".into()),
            },
        ];
        assert_eq!(
            merge("porch rtsps://old\nother rtsp://x\n", &loaded),
            "porch rtsps://n/1\nother rtsp://x\nyard rtsps://n/2 rtsps://n/3"
        );
    }

    #[test]
    fn addresses() {
        assert_eq!(base_url("192.168.1.1/").unwrap(), "https://192.168.1.1");
        assert!(base_url("http://192.168.1.1").is_err());
        assert!(base_url("https://host/protect").is_err());
    }
}
