//! HTTP API for a builder on another machine. It does over HTTP what the
//! local builder does with files in the shared data folder: check in, take a
//! queued build, report status and log, and upload the finished image.
//!
//! Every call carries `Authorization: Bearer <token>`; the token is created on
//! the Boot images page and only its SHA-256 is stored.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dmrboot_core::build::{BuildRequest, BuildStatus, BuilderInfo, BuilderReply, UpstreamInfo};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::builds::Builds;
use crate::images::Images;
use crate::AppState;

type ApiResult<T> = Result<T, (StatusCode, String)>;

pub const TOKEN_SETTING: &str = "builder_token_sha256";

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.trim().as_bytes()))
}

fn check(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let want = state.db.setting_or(TOKEN_SETTING, "");
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(token_hash)
        .unwrap_or_default();
    // Compare hashes in constant time.
    let same = want.len() == got.len()
        && want
            .bytes()
            .zip(got.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if want.is_empty() || !same {
        return Err((
            StatusCode::UNAUTHORIZED,
            "remote builder token missing or wrong; create one on Boot images".into(),
        ));
    }
    Ok(())
}

fn err(e: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, format!("{e:#}"))
}

fn builds(state: &AppState) -> Builds {
    Builds::new(&state.data_dir)
}

fn clean_name(name: &str) -> Result<String, (StatusCode, String)> {
    let n = name.trim();
    if n.is_empty()
        || n == "local"
        || n.len() > 40
        || !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "builder name: letters, digits, - or _, not \"local\"".into(),
        ));
    }
    Ok(n.to_string())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/builder-api/setup", get(setup))
        .route("/builder-api/source", get(source))
        .route("/builder-api/heartbeat", post(heartbeat))
        .route("/builder-api/claim", post(claim))
        .route("/builder-api/status", post(status))
        .route("/builder-api/log/{id}", post(log))
        .route("/builder-api/upstream", post(upstream))
        .route("/builder-api/recover", post(recover))
        .route(
            "/builder-api/image",
            post(image).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
}

async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut info): Json<BuilderInfo>,
) -> ApiResult<Json<BuilderReply>> {
    check(&state, &headers)?;
    info.name = clean_name(&info.name)?;
    builds(&state).remote_heartbeat(info).map(Json).map_err(err)
}

#[derive(Deserialize)]
struct Who {
    name: String,
}

async fn claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(who): Json<Who>,
) -> ApiResult<Json<Option<BuildRequest>>> {
    check(&state, &headers)?;
    let name = clean_name(&who.name)?;
    let mut req = builds(&state).claim(&name);
    if let Some(r) = req.as_mut() {
        r.endpoint_token = state.db.setting_or("endpoint_token", "");
        state.db.audit(
            "builder",
            "remote build started",
            &format!("{} on {name}", r.version),
        );
    }
    Ok(Json(req))
}

async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(st): Json<BuildStatus>,
) -> ApiResult<()> {
    check(&state, &headers)?;
    builds(&state).save_status(&st).map_err(err)
}

async fn log(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<()> {
    check(&state, &headers)?;
    builds(&state).append_log(&id, &body).map_err(err)
}

async fn upstream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(info): Json<UpstreamInfo>,
) -> ApiResult<()> {
    check(&state, &headers)?;
    builds(&state).save_upstream(&info).map_err(err)
}

async fn recover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(who): Json<Who>,
) -> ApiResult<()> {
    check(&state, &headers)?;
    builds(&state).recover(&clean_name(&who.name)?);
    Ok(())
}

async fn image(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<String> {
    check(&state, &headers)?;
    let dir = state.data_dir.clone();
    let res = tokio::task::spawn_blocking(move || Images::new(&dir).install_tar_gz(&body))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match res {
        Ok(v) => {
            state.db.audit(
                "builder",
                "installed boot image",
                &format!("{v} (remote build)"),
            );
            Ok(v)
        }
        Err(e) => Err(err(e)),
    }
}

/// Where the server image keeps a copy of its own source code.
const SOURCE_TARBALL: &str = "/usr/share/dmrboot/source.tar.gz";

/// The repository source, so a new builder machine can build its own image
/// without logging in to any registry.
async fn source(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    check(&state, &headers)?;
    let path = std::env::var("DMRBOOT_SOURCE_TARBALL").unwrap_or_else(|_| SOURCE_TARBALL.into());
    let data = tokio::fs::read(&path).await.map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "this server image has no source copy; update the server (git pull, docker compose build, up -d)".to_string(),
        )
    })?;
    Ok(([(header::CONTENT_TYPE, "application/gzip")], data).into_response())
}

/// One-step setup script for a new builder machine. The token is passed in the
/// `T` environment variable and never stored in the script.
async fn setup(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    check(&state, &headers)?;
    let mut url = state.public_url();
    if url.is_empty() {
        let host = headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("localhost");
        url = format!("http://{host}");
    }
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        setup_script(&url),
    )
        .into_response())
}

pub fn setup_script(url: &str) -> String {
    format!(
        r#"#!/bin/sh
# Sets up a remote builder on this machine. Run as root with T=<token>.
set -e
URL="{url}"
[ -n "$T" ] || {{ echo "Token missing: run it with T=<token> in front."; exit 1; }}
command -v docker >/dev/null 2>&1 || {{ echo "Docker is not installed here. Install it first:  curl -fsSL https://get.docker.com | sh"; exit 1; }}
docker compose version >/dev/null 2>&1 || {{ echo "The Docker Compose plugin is missing:  apt-get install -y docker-compose-plugin"; exit 1; }}
NAME="${{NAME:-$(printf %s "$(hostname)" | tr -c 'A-Za-z0-9_-' '-' | cut -c1-40)}}"
D=/opt/builder
mkdir -p "$D" "$D/endpoint"
cd "$D"
echo "[1/3] Downloading the builder source from the server..."
rm -rf src
mkdir src
curl -fsSL -H "Authorization: Bearer $T" "$URL/builder-api/source" | tar xz -C src
echo "[2/3] Building the builder image. This takes several minutes, once."
docker build -f src/os/Dockerfile -t mmdvm-pxe-builder:local src
echo "[3/3] Starting the builder as \"$NAME\"..."
umask 077
cat > docker-compose.yml <<COMPOSE
services:
  builder:
    image: mmdvm-pxe-builder:local
    container_name: mmdvm-pxe-builder
    restart: unless-stopped
    volumes:
      - builder-cache:/cache
      - $D/endpoint:/endpoint:ro
    environment:
      DMRBOOT_SERVER_URL: "$URL"
      DMRBOOT_BUILDER_TOKEN: "$T"
      DMRBOOT_BUILDER_NAME: "$NAME"
volumes:
  builder-cache:
COMPOSE
docker compose up -d
echo
echo "Done. \"$NAME\" should show as online under Boot images, Builders, within a minute."
echo "To update it after the server changes, run the same command again."
"#
    )
}

#[cfg(test)]
mod setup_tests {
    use super::setup_script;

    #[test]
    fn script_has_url_and_no_token() {
        let s = setup_script("http://203.0.113.10:8082");
        assert!(s.contains("URL=\"http://203.0.113.10:8082\""));
        assert!(s.contains("DMRBOOT_BUILDER_TOKEN: \"$T\""));
        assert!(s.contains("NAME=\"${NAME:-"));
    }
}
