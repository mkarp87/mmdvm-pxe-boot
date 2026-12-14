//! DMR endpoint boot server: one container with the admin UI, the agent API,
//! the TFTP server and HTTP access to the boot files.

mod access;
mod admin;
mod agent_api;
mod alerts;
mod bootlog;
mod builder_api;
mod builds;
mod db;
mod fwfetch;
mod heard;
mod images;
mod radioid;
mod remote_cert;
mod sdimage;
mod tftp;
mod ubootguard;
mod vfs;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;

#[derive(Clone)]
pub struct AppState {
    pub db: db::Db,
    pub data_dir: PathBuf,
    pub env_public_url: String,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
    pub tftp_bind: Option<SocketAddr>,
    pub http_bind: SocketAddr,
    pub login_failures: Arc<Mutex<HashMap<IpAddr, (u32, i64)>>>,
}

impl AppState {
    /// Base URL the Pis use to reach this server (no trailing slash).
    pub fn public_url(&self) -> String {
        let v = self
            .db
            .setting("public_url")
            .unwrap_or_else(|| self.env_public_url.clone());
        v.trim().trim_end_matches('/').to_string()
    }
}

/// Client address. `X-Forwarded-For` is honoured only when the server is told
/// it sits behind a trusted reverse proxy.
pub fn client_ip(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    if state.trust_proxy {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
    }
    peer.ip()
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

async fn boot_file(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    let st = state.clone();
    let name = path.clone();
    let data = tokio::task::spawn_blocking(move || vfs::read(&st, &path))
        .await
        .ok()
        .flatten();
    let ip = client_ip(&state, &headers, peer).to_string();
    let serial = vfs::split_serial(&name).0.unwrap_or_default();
    match data {
        Some(b) => {
            let total = b.len();
            let row = state.db.log_boot(
                &ip,
                &serial,
                "http",
                &name,
                0,
                total,
                "sending",
                "in progress",
            );
            let body = axum::body::Body::from_stream(progress_stream(state.clone(), row, b));
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream"),
                    (header::CONTENT_LENGTH, total.to_string().as_str()),
                ],
                body,
            )
                .into_response()
        }
        None => {
            state
                .db
                .log_boot(&ip, &serial, "http", &name, 0, 0, "not found", "");
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
    }
}

/// Records how far an HTTP boot download got: progress every two seconds,
/// "sent" when the last piece goes out, "aborted" if the Pi hangs up first.
struct HttpProgress {
    state: AppState,
    row: i64,
    sent: usize,
    total: usize,
    reported: std::time::Instant,
    done: bool,
}

impl HttpProgress {
    fn advance(&mut self, n: usize) {
        self.sent += n;
        if self.sent >= self.total {
            self.done = true;
            self.state.db.update_boot(self.row, self.total, "sent", "");
        } else if self.reported.elapsed().as_secs() >= 2 {
            self.state.db.boot_progress_bytes(self.row, self.sent);
            self.reported = std::time::Instant::now();
        }
    }
}

impl Drop for HttpProgress {
    fn drop(&mut self) {
        if !self.done {
            let note = format!(
                "the Pi closed the connection after {} of {} bytes",
                self.sent, self.total
            );
            self.state
                .db
                .update_boot(self.row, self.sent, "aborted", &note);
        }
    }
}

fn progress_stream(
    state: AppState,
    row: i64,
    data: Vec<u8>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::convert::Infallible>> {
    let data = axum::body::Bytes::from(data);
    let total = data.len();
    let mut p = HttpProgress {
        state,
        row,
        sent: 0,
        total,
        reported: std::time::Instant::now(),
        done: total == 0,
    };
    if total == 0 {
        p.state.db.update_boot(row, 0, "sent", "");
    }
    const CHUNK: usize = 64 * 1024;
    let pieces: Vec<axum::body::Bytes> = (0..total)
        .step_by(CHUNK)
        .map(|i| data.slice(i..(i + CHUNK).min(total)))
        .collect();
    futures_util::stream::iter(pieces).map(move |piece| {
        p.advance(piece.len());
        Ok(piece)
    })
}

async fn healthz() -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let data_dir = PathBuf::from(env("DMRBOOT_DATA", "/data"));
    for sub in ["images", "firmware", "tmp", "builds/queue"] {
        std::fs::create_dir_all(data_dir.join(sub))
            .with_context(|| format!("creating {}", data_dir.display()))?;
    }
    let db = db::Db::open(&data_dir.join("dmrboot.db"))?;

    let http_bind: SocketAddr = env("DMRBOOT_HTTP", "0.0.0.0:8082")
        .parse()
        .context("DMRBOOT_HTTP")?;
    let tftp = env("DMRBOOT_TFTP", "0.0.0.0:69");
    let tftp_bind = if tftp == "off" {
        None
    } else {
        Some(tftp.parse().context("DMRBOOT_TFTP")?)
    };

    let state = AppState {
        db,
        data_dir: data_dir.clone(),
        env_public_url: env("DMRBOOT_PUBLIC_URL", ""),
        cookie_secure: env("DMRBOOT_COOKIE_SECURE", "0") == "1",
        trust_proxy: env("DMRBOOT_TRUST_PROXY", "0") == "1",
        tftp_bind,
        http_bind,
        login_failures: Arc::new(Mutex::new(HashMap::new())),
    };

    tracing::info!(public_url = %state.public_url(), "Effective boot public URL");
    admin::auth::bootstrap_admin(&state)?;
    heard::spawn_pruner(state.db.clone());
    radioid::spawn_updater(state.db.clone());
    fwfetch::spawn_updater(state.db.clone(), state.data_dir.clone());
    builds::spawn_notifier(state.clone());
    db::set_heartbeat_secs(agent_api::heartbeat_secs(&state.db));

    if let Some(bind) = tftp_bind {
        let sock = tokio::net::UdpSocket::bind(bind)
            .await
            .context("binding TFTP")?;
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = tftp::run(st, bind, sock).await {
                tracing::error!("TFTP server stopped: {e:#}");
                std::process::exit(1);
            }
        });
    } else {
        tracing::warn!("TFTP disabled (DMRBOOT_TFTP=off)");
    }

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/boot/{*path}", get(boot_file))
        .merge(agent_api::routes())
        .merge(builder_api::routes())
        .merge(admin::routes(state.clone()))
        .with_state(state.clone());

    // Independent TCP MSS cap for U-Boot HTTP over routed tunnels.
    let mss: u32 = env("DMRBOOT_HTTP_MSS", "1200")
        .parse()
        .context("DMRBOOT_HTTP_MSS")?;
    anyhow::ensure!(
        (536..=1460).contains(&mss),
        "DMRBOOT_HTTP_MSS must be 536..=1460"
    );
    let socket = if http_bind.is_ipv6() {
        tokio::net::TcpSocket::new_v6()?
    } else {
        tokio::net::TcpSocket::new_v4()?
    };
    socket.set_reuseaddr(true)?;
    socket2::SockRef::from(&socket)
        .set_tcp_mss(mss)
        .context("setting HTTP TCP MSS")?;
    socket.bind(http_bind)?;
    let listener = socket.listen(1024)?;
    tracing::info!(mss, "HTTP TCP MSS configured");
    tracing::info!(%http_bind, data = %data_dir.display(), "HTTP listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
