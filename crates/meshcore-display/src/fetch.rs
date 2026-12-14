//! A small HTTP(S) GET for the RemoteTerm feed.
//!
//! RemoteTerm usually has a certificate made on the machine itself, which no
//! public authority vouches for. The Pi can instead be told that one
//! certificate's SHA-256 fingerprint and accept exactly it.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dmrboot_core::model::MeshcoreConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};

const TIMEOUT: Duration = Duration::from_secs(8);
/// The whole request, so a server that trickles bytes cannot stall the screen.
const DEADLINE: Duration = Duration::from_secs(20);
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// Path prefix without a trailing slash, for a reverse proxy.
    pub base: String,
}

pub fn parse_url(url: &str) -> Result<Url, String> {
    let url = url.trim();
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("the address must start with http:// or https://".into());
    };
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("the address has a space in it".into());
    }
    let (authority, base) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let default = if tls { 443 } else { 80 };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or("bad IPv6 address")?;
        (h, after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() || host.contains('@') {
        return Err("bad host name in the address".into());
    }
    let port = match port {
        Some(p) => p.parse().map_err(|_| "bad port in the address")?,
        None => default,
    };
    Ok(Url {
        tls,
        host: host.to_string(),
        port,
        base: base.trim_end_matches('/').to_string(),
    })
}

/// Accepts one pinned certificate, or (only if asked to) any certificate.
#[derive(Debug)]
struct Pinned {
    fingerprint: Option<[u8; 32]>,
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
        // Name and dates are not checked: the Pi has no clock of its own, and
        // the fingerprint names exactly one certificate.
        match self.fingerprint {
            Some(want) if Sha256::digest(end_entity.as_ref())[..] != want[..] => Err(
                rustls::Error::General("certificate fingerprint does not match".into()),
            ),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    // The handshake signature proves the server holds the certificate's key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn tls_config(m: &MeshcoreConfig) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let fingerprint = match m.fingerprint.trim() {
        "" => None,
        s => Some(
            dmrboot_core::meshcore::parse_fingerprint(s)
                .ok_or("the certificate fingerprint is not 64 hex digits")?,
        ),
    };
    let config = if fingerprint.is_some() || m.insecure {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                fingerprint,
                provider,
            }))
            .with_no_client_auth()
    } else {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn connect(url: &Url) -> Result<TcpStream, String> {
    let addrs = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot find {}: {e}", url.host))?;
    let mut last = format!("no address for {}", url.host);
    for a in addrs {
        match TcpStream::connect_timeout(&a, TIMEOUT) {
            Ok(s) => {
                s.set_read_timeout(Some(TIMEOUT)).ok();
                s.set_write_timeout(Some(TIMEOUT)).ok();
                return Ok(s);
            }
            Err(e) => last = format!("cannot reach {}:{}: {e}", url.host, url.port),
        }
    }
    Err(last)
}

/// HTTP/1.0, so the answer is never chunked and ends when the server closes.
fn exchange(stream: &mut (impl Read + Write), request: &str) -> Result<Vec<u8>, String> {
    let started = Instant::now();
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
            // Closed without a TLS goodbye; the length check below decides.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
        if data.len() > MAX_RESPONSE || started.elapsed() > DEADLINE {
            return Err("the answer was too large or too slow".into());
        }
    }
    Ok(data)
}

fn parse_response(data: &[u8]) -> Result<Vec<u8>, String> {
    let split = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the server sent no HTTP answer")?;
    let head = String::from_utf8_lossy(&data[..split]);
    let body = &data[split + 4..];
    let status = head.split_whitespace().nth(1).unwrap_or("");
    match status {
        "200" => {}
        "401" => return Err("RemoteTerm refused the user name or password".into()),
        "404" => return Err("RemoteTerm has no display feed; update it".into()),
        s => return Err(format!("RemoteTerm answered HTTP {s}")),
    }
    let length = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())?
    });
    if length.is_some_and(|n| body.len() < n) {
        return Err("the answer was cut off".into());
    }
    Ok(body[..length.unwrap_or(body.len())].to_vec())
}

/// GETs `path` (which starts with `/`) from the configured RemoteTerm.
pub fn get(m: &MeshcoreConfig, path: &str) -> Result<Vec<u8>, String> {
    let url = parse_url(&m.url)?;
    let host = if url.host.contains(':') {
        format!("[{}]", url.host)
    } else {
        url.host.clone()
    };
    let mut request = format!(
        "GET {}{path} HTTP/1.0\r\nHost: {host}:{}\r\nAccept: application/json\r\nConnection: close\r\n",
        url.base, url.port
    );
    if !m.username.is_empty() {
        let token = base64(format!("{}:{}", m.username, m.password).as_bytes());
        request.push_str(&format!("Authorization: Basic {token}\r\n"));
    }
    request.push_str("\r\n");

    let mut tcp = connect(&url)?;
    let data = if url.tls {
        let name = ServerName::try_from(url.host.clone()).map_err(|_| "bad host name")?;
        let conn = ClientConnection::new(tls_config(m)?, name).map_err(|e| e.to_string())?;
        exchange(&mut StreamOwned::new(conn, tcp), &request)?
    } else {
        exchange(&mut tcp, &request)?
    };
    parse_response(&data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn urls() {
        let u = parse_url("https://192.0.2.10:8000/").unwrap();
        assert_eq!((u.tls, u.port, u.base.as_str()), (true, 8000, ""));
        let u = parse_url("http://[2001:db8::1]/rt/").unwrap();
        assert_eq!(
            (u.host.as_str(), u.port, u.base.as_str()),
            ("2001:db8::1", 80, "/rt")
        );
        assert!(parse_url("192.0.2.10").is_err());
        assert!(parse_url("https://a b/").is_err());
    }

    #[test]
    fn basic_auth_encoding() {
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64(b"a:bc"), "YTpiYw==");
        assert_eq!(base64(b"a:bcd"), "YTpiY2Q=");
    }

    #[test]
    fn responses() {
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(parse_response(ok).unwrap(), b"{}");
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}").is_err());
        assert!(parse_response(b"HTTP/1.1 401 Unauthorized\r\n\r\n")
            .unwrap_err()
            .contains("password"));
    }

    /// A TLS server with a self-made certificate, answering one request.
    fn serve(cert: CertificateDer<'static>, key: Vec<u8>) -> u16 {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.into()),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            let mut s = StreamOwned::new(conn, tcp);
            let mut buf = [0u8; 2048];
            if s.read(&mut buf).is_ok() {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        port
    }

    #[test]
    fn self_signed_certificate_needs_its_fingerprint() {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = made.cert.der().clone();
        let key = made.signing_key.serialize_der();
        let right: String = Sha256::digest(cert.as_ref())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        let try_with = |fingerprint: &str, insecure: bool| {
            let port = serve(cert.clone(), key.clone());
            let m = MeshcoreConfig {
                url: format!("https://127.0.0.1:{port}"),
                fingerprint: fingerprint.into(),
                insecure,
                ..Default::default()
            };
            get(&m, "/x")
        };
        assert_eq!(try_with(&right, false).unwrap(), b"ok");
        assert!(try_with(&"00".repeat(32), false).is_err());
        // A wrong fingerprint is not overridden by "skip checking".
        assert!(try_with(&"00".repeat(32), true).is_err());
        assert!(try_with("", false).is_err());
        assert_eq!(try_with("", true).unwrap(), b"ok");
    }
}
