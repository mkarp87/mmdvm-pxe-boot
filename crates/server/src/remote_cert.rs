//! Reads the certificate of a RemoteTerm server, so that nobody has to copy its
//! fingerprint by hand. The first certificate seen is the one trusted.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use dmrboot_core::meshcore::parse_url;
use dmrboot_core::model::MeshcoreConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Whether saving these settings should read the certificate. A new address
/// gets a new fingerprint unless one was typed in along with it.
pub fn wanted(new: &MeshcoreConfig, old: &MeshcoreConfig) -> bool {
    let stale = new.url != old.url && new.fingerprint == old.fingerprint;
    new.url.starts_with("https://") && !new.insecure && (new.fingerprint.trim().is_empty() || stale)
}

/// Looks at any certificate, noting only whether it is publicly trusted.
#[derive(Debug)]
struct Look {
    public: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for Look {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // The handshake fails for a publicly trusted certificate, which needs
        // no fingerprint; a local one is let through to be read.
        match self
            .public
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Ok(_) => Err(rustls::Error::General(PUBLIC.into())),
            Err(_) => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.public.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.public.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.public.supported_verify_schemes()
    }
}

const PUBLIC: &str = "publicly trusted certificate";

/// `Ok(None)` for a publicly trusted certificate, else its SHA-256
/// fingerprint as colon separated hex.
pub fn read(url: &str) -> Result<Option<String>, String> {
    let url = parse_url(url)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = Arc::new(rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    });
    let public = WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
        .build()
        .map_err(|e| e.to_string())?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Look { public }))
        .with_no_client_auth();
    let name = ServerName::try_from(url.host.clone()).map_err(|_| "bad host name")?;
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;

    let unreachable = || format!("cannot reach {}:{}", url.host, url.port);
    let mut tcp = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|_| unreachable())?
        .find_map(|a| TcpStream::connect_timeout(&a, TIMEOUT).ok())
        .ok_or_else(unreachable)?;
    tcp.set_read_timeout(Some(TIMEOUT)).ok();
    tcp.set_write_timeout(Some(TIMEOUT)).ok();
    while conn.is_handshaking() {
        if let Err(e) = conn.complete_io(&mut tcp) {
            if e.to_string().contains(PUBLIC) {
                return Ok(None);
            }
            return Err(e.to_string());
        }
    }
    let cert = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or("the server sent no certificate")?;
    let hex: Vec<String> = Sha256::digest(cert.as_ref())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    Ok(Some(hex.join(":")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn reads_a_self_signed_certificate() {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = made.cert.der().clone();
        let key = made.signing_key.serialize_der();
        let want = Sha256::digest(cert.as_ref());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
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
            let (mut tcp, _) = listener.accept().unwrap();
            let mut conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            while conn.is_handshaking() {
                if conn.complete_io(&mut tcp).is_err() {
                    break;
                }
            }
        });
        let got = read(&format!("https://127.0.0.1:{port}")).unwrap().unwrap();
        assert_eq!(
            dmrboot_core::meshcore::parse_fingerprint(&got).unwrap()[..],
            want[..]
        );
    }

    #[test]
    fn when_to_read() {
        let old = MeshcoreConfig {
            url: "https://a".into(),
            fingerprint: "x".into(),
            ..Default::default()
        };
        let mut new = old.clone();
        assert!(!wanted(&new, &old));
        new.url = "https://b".into();
        assert!(wanted(&new, &old));
        new.fingerprint = "y".into();
        assert!(!wanted(&new, &old));
        new.fingerprint.clear();
        assert!(wanted(&new, &old));
        new.url = "http://b".into();
        assert!(!wanted(&new, &old));
    }
}
