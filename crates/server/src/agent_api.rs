//! HTTP API used by the agent on each Pi: keyless enrollment, config fetch,
//! heartbeat with command delivery, and firmware download.

use std::net::IpAddr;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dmrboot_core::boot::placeholder_hostname;
use dmrboot_core::wire::{
    ConfigReply, DeviceState, HeardRow, Heartbeat, HeartbeatReply, Hello, SdPolicy, SdState,
    StreamBatch, TimeInfo,
};
use dmrboot_core::{fingerprint, normalize_serial, PiModel};
use serde::Deserialize;

use crate::db::{now, Device};
use crate::{alerts, client_ip, AppState};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/agent/hello", post(hello))
        .route("/api/agent/heartbeat", post(heartbeat))
        .route("/api/agent/watch", post(watch))
        .route("/api/agent/firmware/{sha}", get(firmware))
        .route("/api/agent/stream", post(stream))
        .route("/api/agent/lastheard", get(last_heard))
        .route("/api/agent/dmrids", get(dmr_ids))
        .route("/api/agent/sdcard", get(sdcard))
        .route("/api/agent/sdslot", get(sdslot))
        .route("/api/agent/eeprom", get(eeprom_file))
}

/// What a Pi may do with its SD card on its own. A "Write SD card now"
/// command works whenever the device is not set to "never".
pub fn sd_policy(state: &AppState, d: &Device) -> SdPolicy {
    if !d.is_approved() || d.sd_mode == "never" {
        return SdPolicy::default();
    }
    SdPolicy {
        write_blank: state.db.setting_bool("sd_write_blank", true),
        auto_update: state.db.setting_bool("sd_auto_update", true),
        settle_secs: state.db.setting_i64("sd_settle_min", 30).clamp(1, 1440) as u64 * 60,
        auto_trial: state.db.setting_bool("sd_auto_trial", true),
        target_image: crate::images::Images::new(&state.data_dir)
            .for_device(&state.db, d)
            .unwrap_or_default(),
        include_password: d.sd_include_password,
        mirror_spare: state.db.setting_bool("sd_mirror", true),
        // A Pi 3B+ card always starts U-Boot (slot C), which runs the boot order.
        uboot: true,
        boot_order: crate::sdimage::boot_order_for(&state.db, Some(&d.config)),
    }
}

/// Audit entries for what the Pi reports about its card, by comparing with
/// the previous heartbeat.
fn audit_sd(state: &AppState, d: &Device, hb: &Heartbeat) {
    let prev = d.status.as_ref().map(|s| &s.sd);
    let now_sd = &hb.sd;
    let host = &d.config.hostname;
    let prev_write = prev.and_then(|p| p.last_write);
    if state.db.setting_bool("alert_reliability", true) && d.is_approved() {
        let mut events = Vec::new();
        if !now_sd.reliability.is_empty()
            && prev.map(|p| p.reliability.as_str()) != Some(now_sd.reliability.as_str())
        {
            events.push(now_sd.reliability.clone());
        }
        if now_sd.state == SdState::Failed && prev.map(|p| p.state) != Some(SdState::Failed) {
            events.push(format!("SD write failed: {}", now_sd.message));
        }
        if let Some(card) = &now_sd.card {
            if !now_sd.booted_slot.is_empty()
                && now_sd.booted_slot != card.main
                && prev.map(|p| p.booted_slot.as_str()) != Some(now_sd.booted_slot.as_str())
            {
                events.push(format!(
                    "Boot fallback to slot {} (primary {})",
                    now_sd.booted_slot, card.main
                ));
            }
        }
        if let Some(old) = prev {
            if old.state == SdState::Blank && now_sd.state == SdState::Managed {
                events.push("Blank SD card provisioned".into());
            }
            if old.state == SdState::Failed
                && now_sd.state == SdState::Managed
                && now_sd.last_write != old.last_write
            {
                events.push("SD card write recovered".into());
            }
        }
        // Persist per-event cooldown across server restarts; distinct recovery
        // events are not suppressed by an earlier failure notification.
        for event in events {
            let category = if event.starts_with("SD card repair failed") {
                "repair_failed"
            } else if event.starts_with("SD corruption") {
                "integrity"
            } else if event.starts_with("SD write failed") {
                "write_failed"
            } else if event.starts_with("Boot fallback") {
                "fallback"
            } else {
                event.as_str()
            };
            let key = format!("reliability_alert_{}_{}", d.id, category);
            if now() - state.db.setting_i64(&key, 0) >= 3600
                && state.db.set_setting(&key, &now().to_string()).is_ok()
            {
                alerts::telegram(state, format!("DMRBOOT: {host} ({})\n{event}", d.serial));
            }
        }
    }
    if now_sd.last_write.is_some() && now_sd.last_write != prev_write {
        state.db.audit(
            "agent",
            "SD card written",
            &format!("{host}: {}", now_sd.message),
        );
    }
    let prev_card = prev.and_then(|p| p.card.as_ref());
    if let (Some(a), Some(b)) = (prev_card, now_sd.card.as_ref()) {
        if a.serial == b.serial && a.image_version != b.image_version && !b.image_version.is_empty()
        {
            state.db.audit(
                "agent",
                "SD card main image changed",
                &format!("{host}: {} -> {}", a.image_version, b.image_version),
            );
        }
        if a.trial.is_none() {
            if let Some(t) = &b.trial {
                state.db.audit(
                    "agent",
                    "SD card trial started",
                    &format!(
                        "{host}: trying image {} from slot {}",
                        t.image,
                        t.slot.to_uppercase()
                    ),
                );
            }
        }
        for f in b.failed.iter().filter(|f| !a.failed.contains(f)) {
            state.db.audit(
                "agent",
                "SD card trial failed",
                &format!(
                    "{host}: image {f} rolled back to {}: {}",
                    b.image_version, now_sd.message
                ),
            );
        }
    }
    if now_sd.state == SdState::Failed && prev.map(|p| p.state) != Some(SdState::Failed) {
        state.db.audit(
            "agent",
            "SD card write failed",
            &format!("{host}: {}", now_sd.message),
        );
    }
}

/// NTP servers for the Pis (site setting) and the server's clock.
pub fn time_info(state: &AppState) -> TimeInfo {
    TimeInfo {
        server_time: now() as u64,
        ntp: ntp_servers(&state.db),
    }
}

pub fn ntp_servers(db: &crate::db::Db) -> Vec<String> {
    db.setting_or("ntp_servers", "gateway pool.ntp.org")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn login_for(state: &AppState, d: &Device) -> Option<dmrboot_core::wire::SshLogin> {
    if !d.is_approved() {
        return None;
    }
    match state.db.effective_login(d.id) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("SSH login for {}: {e:#}", d.serial);
            None
        }
    }
}

type ApiError = (StatusCode, &'static str);

fn ip_allowed(state: &AppState, ip: IpAddr) -> bool {
    let nets = state.db.networks().unwrap_or_default();
    if nets.is_empty() {
        return true;
    }
    nets.iter()
        .filter_map(|(cidr, _)| cidr.parse::<ipnet::IpNet>().ok())
        .any(|n| n.contains(&ip))
}

/// Checks an existing device's identity: MAC pinned at approval and, when
/// enabled, the source address must match its static address.
fn check_identity(state: &AppState, d: &Device, hello: &Hello, ip: IpAddr) -> Result<(), ApiError> {
    if d.is_approved() {
        let mac = hello.mac.trim().to_ascii_lowercase();
        if !d.mac.is_empty() && !mac.is_empty() && d.mac != mac {
            state.db.audit(
                "agent",
                "identity mismatch",
                &format!(
                    "{} reported MAC {} (pinned {}) from {}",
                    d.serial, mac, d.mac, ip
                ),
            );
            return Err((StatusCode::FORBIDDEN, "identity mismatch"));
        }
        if state.db.setting_bool("pin_source_ip", false) && d.config.network.is_static() {
            let want = d.config.network.address.trim();
            if want != ip.to_string() {
                state.db.audit(
                    "agent",
                    "source address mismatch",
                    &format!("{} called from {} (expected {})", d.serial, ip, want),
                );
                return Err((StatusCode::FORBIDDEN, "source address mismatch"));
            }
        }
    }
    Ok(())
}

/// How often a pending Pi asks again whether it has been approved.
/// Seconds between a Pi's heartbeats (site setting, 5-300, default 20).
pub fn heartbeat_secs(db: &crate::db::Db) -> u64 {
    db.setting_i64("heartbeat_secs", 20).clamp(5, 300) as u64
}

pub fn pending_check_secs(state: &AppState) -> u64 {
    (state.db.setting_i64("pending_check_min", 60).clamp(1, 1440) as u64) * 60
}

fn reply_for(app: &AppState, d: &Device, pending_secs: u64) -> ConfigReply {
    let state = match d.state.as_str() {
        "approved" => DeviceState::Approved,
        "rejected" => DeviceState::Rejected,
        _ => DeviceState::Pending,
    };
    ConfigReply {
        state,
        fingerprint: d.fingerprint.clone(),
        config: (state == DeviceState::Approved).then(|| d.config.clone()),
        revision: d.revision,
        retry_after: if state == DeviceState::Approved {
            0
        } else {
            pending_secs
        },
        ssh: login_for(app, d),
        time: time_info(app),
    }
}

async fn hello(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(h): Json<Hello>,
) -> Result<Json<ConfigReply>, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let serial = normalize_serial(&h.serial).ok_or((StatusCode::BAD_REQUEST, "bad serial"))?;
    if state.db.is_blocked(&serial) {
        return Err((StatusCode::FORBIDDEN, "blocked"));
    }
    // Linux came up with a network, whatever started it.
    crate::ubootguard::checked_in(&state, &serial);
    let mac = h.mac.trim().to_ascii_lowercase();
    let model = PiModel::from_model_string(&h.model).as_str().to_string();

    if let Some(d) = state.db.device_by_serial(&serial).map_err(internal)? {
        check_identity(&state, &d, &h, ip)?;
        state
            .db
            .touch_device(d.id, &ip.to_string(), &mac, &model)
            .map_err(internal)?;
        let d = state
            .db
            .device(d.id)
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "gone"))?;
        return Ok(Json(reply_for(&state, &d, pending_check_secs(&state))));
    }

    // Unknown serial: keyless enrollment as pending.
    if !state.db.setting_bool("enroll_enabled", true) {
        return Err((StatusCode::FORBIDDEN, "enrollment closed"));
    }
    if !ip_allowed(&state, ip) {
        state.db.audit(
            "agent",
            "enrollment refused",
            &format!("{serial} from {ip}: network not allowed"),
        );
        return Err((StatusCode::FORBIDDEN, "network not allowed"));
    }
    if state.db.setting_bool("enroll_key_required", false) {
        let key = state.db.setting_or("enroll_key", "");
        if key.is_empty() || h.enroll_key != key {
            return Err((StatusCode::FORBIDDEN, "enrollment key required"));
        }
    }
    let (total, recent) = state.db.pending_counts(now() - 3600).map_err(internal)?;
    if total >= state.db.setting_i64("max_pending", 10)
        || recent >= state.db.setting_i64("pending_per_hour", 5)
    {
        return Err((StatusCode::TOO_MANY_REQUESTS, "too many pending devices"));
    }

    let fp = fingerprint(&serial);
    let mut cfg = state.db.template();
    cfg.hostname = placeholder_hostname(&serial);
    cfg.network.address.clear();
    state
        .db
        .insert_pending(&serial, &mac, &model, &fp, &ip.to_string(), &cfg)
        .map_err(internal)?;
    let detail = format!(
        "{serial} ({}) fingerprint {fp}, MAC {mac}, from {ip}, booted from {}",
        PiModel::parse(&model).label(),
        h.boot_source.label()
    );
    state.db.audit("agent", "new pending device", &detail);
    if state.db.setting_bool("alert_new_pending", true) {
        alerts::telegram(&state, format!("New Pi waiting for approval: {detail}"));
    }
    let d = state
        .db
        .device_by_serial(&serial)
        .map_err(internal)?
        .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "insert"))?;
    Ok(Json(reply_for(&state, &d, pending_check_secs(&state))))
}

// Hold an outbound request open so changes wake the agent without an inbound
// listener. Do not consume commands here; only the heartbeat delivers them.
#[derive(Deserialize)]
struct WatchRequest {
    hello: Hello,
    revision: i64,
    wait_secs: u64,
    sd: SdPolicy,
    ssh: Option<dmrboot_core::wire::SshLogin>,
}

async fn watch(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(w): Json<WatchRequest>,
) -> Result<Json<bool>, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let serial =
        normalize_serial(&w.hello.serial).ok_or((StatusCode::BAD_REQUEST, "bad serial"))?;
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(w.wait_secs.clamp(1, 25));
    loop {
        if state.db.is_blocked(&serial) {
            return Err((StatusCode::FORBIDDEN, "blocked"));
        }
        let d = state
            .db
            .device_by_serial(&serial)
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "unknown device"))?;
        check_identity(&state, &d, &w.hello, ip)?;
        if !d.is_approved() {
            return Err((StatusCode::FORBIDDEN, "not approved"));
        }
        if d.revision != w.revision
            || state.db.has_pending_commands(d.id).map_err(internal)?
            || sd_policy(&state, &d) != w.sd
            || serde_json::to_value(login_for(&state, &d)).map_err(internal)?
                != serde_json::to_value(&w.ssh).map_err(internal)?
        {
            return Ok(Json(true));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Json(false));
        }
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    }
}

async fn heartbeat(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(hb): Json<Heartbeat>,
) -> Result<Json<HeartbeatReply>, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let serial =
        normalize_serial(&hb.hello.serial).ok_or((StatusCode::BAD_REQUEST, "bad serial"))?;
    if state.db.is_blocked(&serial) {
        return Err((StatusCode::FORBIDDEN, "blocked"));
    }
    let d = state
        .db
        .device_by_serial(&serial)
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "unknown device; call hello first"))?;
    check_identity(&state, &d, &hb.hello, ip)?;
    let mac = hb.hello.mac.trim().to_ascii_lowercase();
    let model = PiModel::from_model_string(&hb.hello.model)
        .as_str()
        .to_string();
    state
        .db
        .touch_device(d.id, &ip.to_string(), &mac, &model)
        .map_err(internal)?;

    for r in &hb.results {
        state
            .db
            .finish_command(d.id, r.id, r.ok, &r.output)
            .map_err(internal)?;
        if !r.ok {
            state.db.audit(
                "agent",
                "command failed",
                &format!(
                    "{} command {}: {}",
                    d.config.hostname,
                    r.id,
                    first_line(&r.output)
                ),
            );
        }
    }

    audit_sd(&state, &d, &hb);
    crate::admin::eeprom::verify_heartbeat(&state, &d, &hb);
    keep_feeder_id(&state, &d, &hb);

    // Keep the log tail bounded in the database.
    let mut stored = hb.clone();
    stored.results.clear();
    stored.log_tail.truncate(200);
    state.db.set_status(d.id, &stored).map_err(internal)?;

    if let Some(until) = d.maint_until {
        if until <= now() {
            let _ = state.db.set_maintenance(d.id, None, None);
        }
    }

    let commands = if d.is_approved() {
        state.db.take_commands(d.id).map_err(internal)?
    } else {
        Vec::new()
    };
    Ok(Json(HeartbeatReply {
        commands,
        config_revision: d.revision,
        ssh: login_for(&state, &d),
        time: time_info(&state),
        sd: sd_policy(&state, &d),
        interval_secs: heartbeat_secs(&state.db),
    }))
}

/// Saves the FlightAware feeder ID PiAware was given, so the next boot (RAM
/// only) logs in as the same feeder instead of a new one.
fn keep_feeder_id(state: &AppState, d: &Device, hb: &Heartbeat) {
    let Some(id) = hb.feeder_id.as_deref().map(str::trim) else {
        return;
    };
    if d.config.role != dmrboot_core::DeviceRole::FlightAware
        || !d.config.flightaware.feeder_id.trim().is_empty()
        || !dmrboot_core::roles::is_uuid(id)
    {
        return;
    }
    let mut cfg = d.config.clone();
    cfg.flightaware.feeder_id = id.to_string();
    if state.db.store_reported_config(d.id, &cfg).is_ok() {
        state.db.audit(
            "agent",
            "feeder id saved",
            &format!("{}: FlightAware feeder ID {id}", d.config.hostname),
        );
    }
}

fn first_line(s: &str) -> &str {
    s.lines().last().unwrap_or("")
}

#[derive(Deserialize)]
struct FwQuery {
    serial: String,
}

async fn firmware(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Path(sha): Path<String>,
    Query(q): Query<FwQuery>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err((StatusCode::BAD_REQUEST, "bad hash"));
    }
    let serial = normalize_serial(&q.serial).ok_or((StatusCode::BAD_REQUEST, "bad serial"))?;
    let d = state
        .db
        .device_by_serial(&serial)
        .map_err(internal)?
        .filter(|d| d.is_approved())
        .ok_or((StatusCode::FORBIDDEN, "not approved"))?;
    if state.db.setting_bool("pin_source_ip", false)
        && d.config.network.is_static()
        && d.config.network.address.trim() != ip.to_string()
    {
        return Err((StatusCode::FORBIDDEN, "source address mismatch"));
    }
    let path = state
        .data_dir
        .join("firmware")
        .join(sha.to_ascii_lowercase());
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "no such firmware"))?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

#[derive(Deserialize)]
struct SdQuery {
    serial: String,
    #[serde(default)]
    mac: String,
    image: String,
}

/// The Pi's own SD image (gzip), built with the image version it runs.
/// `X-Image-Size` and `X-Image-Sha256` describe the uncompressed image.
async fn sdcard(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<SdQuery>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let d = approved_device(&state, &q.serial, &q.mac, ip)?;
    if d.sd_mode == "never" {
        return Err((StatusCode::FORBIDDEN, "SD card writing is off for this Pi"));
    }
    let version = q.image.trim().to_string();
    if version.is_empty()
        || crate::images::Images::new(&state.data_dir)
            .dir(&version)
            .is_none()
    {
        return Err((
            StatusCode::CONFLICT,
            "the image this Pi runs is no longer on the server",
        ));
    }
    let st = state.clone();
    let dev = d.clone();
    let built =
        tokio::task::spawn_blocking(move || crate::sdimage::build(&st, Some(&dev), Some(&version)))
            .await
            .map_err(internal)?
            .map_err(|e| {
                tracing::warn!("SD image for {}: {e:#}", d.serial);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "could not build the SD image",
                )
            })?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::HeaderName::from_static("x-image-size"),
                built.raw_size.to_string(),
            ),
            (
                header::HeaderName::from_static("x-image-sha256"),
                built.raw_sha256,
            ),
        ],
        built.gz,
    )
        .into_response())
}

/// One image's slot files (tar.gz), for a Pi filling the spare slot on its
/// card. `X-Slot-Size` is the total size of the files.
async fn sdslot(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<SdQuery>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let d = approved_device(&state, &q.serial, &q.mac, ip)?;
    if d.sd_mode == "never" {
        return Err((StatusCode::FORBIDDEN, "SD card writing is off for this Pi"));
    }
    let version = q.image.trim().to_string();
    if crate::images::Images::new(&state.data_dir)
        .dir(&version)
        .is_none()
    {
        return Err((
            StatusCode::CONFLICT,
            "that image is no longer on the server",
        ));
    }
    let st = state.clone();
    let (gz, total) =
        tokio::task::spawn_blocking(move || crate::sdimage::slot_files(&st, &version))
            .await
            .map_err(internal)?
            .map_err(|e| {
                tracing::warn!("slot files for {}: {e:#}", d.serial);
                (StatusCode::SERVICE_UNAVAILABLE, "could not pack the image")
            })?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::HeaderName::from_static("x-slot-size"),
                total.to_string(),
            ),
        ],
        gz,
    )
        .into_response())
}

#[derive(Deserialize)]
struct EepromQuery {
    serial: String,
    #[serde(default)]
    mac: String,
    file: String,
}

/// One file of the EEPROM update an administrator staged for this Pi.
async fn eeprom_file(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<EepromQuery>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let d = approved_device(&state, &q.serial, &q.mac, ip)?;
    let data = crate::admin::eeprom::staged_file(&state, &d.serial, &q.file)
        .ok_or((StatusCode::NOT_FOUND, "no EEPROM update staged for this Pi"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        data,
    )
        .into_response())
}

fn internal<E: std::fmt::Display>(e: E) -> ApiError {
    tracing::error!("agent api: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// Finds an approved device for a streaming call and checks its identity.
fn approved_device(
    state: &AppState,
    serial: &str,
    mac: &str,
    ip: IpAddr,
) -> Result<Device, ApiError> {
    let serial = normalize_serial(serial).ok_or((StatusCode::BAD_REQUEST, "bad serial"))?;
    if state.db.is_blocked(&serial) {
        return Err((StatusCode::FORBIDDEN, "blocked"));
    }
    let d = state
        .db
        .device_by_serial(&serial)
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "unknown device"))?;
    if !d.is_approved() {
        return Err((StatusCode::FORBIDDEN, "not approved"));
    }
    let hello = Hello {
        serial,
        mac: mac.to_string(),
        ..Default::default()
    };
    check_identity(state, &d, &hello, ip)?;
    Ok(d)
}

const MAX_BATCH_CALLS: usize = 500;
const MAX_BATCH_LOGS: usize = 2000;

/// RF calls and log lines from the agent.
async fn stream(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(mut b): Json<StreamBatch>,
) -> Result<StatusCode, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let d = approved_device(&state, &b.serial, &b.mac, ip)?;
    b.calls.truncate(MAX_BATCH_CALLS);
    b.logs.truncate(MAX_BATCH_LOGS);
    if b.dropped_logs > 0 {
        b.logs.push(dmrboot_core::wire::LogLine {
            at: now() as u64,
            program: "agent".into(),
            line: format!(
                "{} log lines were dropped on the Pi while the server was unreachable",
                b.dropped_logs
            ),
        });
    }
    let st = state.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        st.db.record_calls(d.id, &b.calls)?;
        st.db.record_logs(d.id, &b.logs)?;
        Ok(())
    })
    .await
    .map_err(|_| internal("join"))?
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct HeardQuery {
    serial: String,
    #[serde(default)]
    mac: String,
    #[serde(default)]
    limit: Option<i64>,
}

/// The RadioID list in the `id callsign name` form MMDVM-Host and the
/// gateways read, for a Pi to keep in RAM. The ETag changes when the server
/// imports a new list, so an unchanged list costs one small reply.
async fn dmr_ids(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HeardQuery>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    approved_device(&state, &q.serial, &q.mac, ip)?;
    let etag = format!(
        "\"{}\"",
        state.db.setting_or("radioid_updated_at", "0").trim()
    );
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == etag)
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let db = state.db.clone();
    let body = tokio::task::spawn_blocking(move || crate::radioid::dmr_ids_text(&db))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if body.is_empty() {
        return Err((StatusCode::NOT_FOUND, "the server has no RadioID list yet"));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain".to_string()),
            (header::ETAG, etag),
        ],
        body,
    )
        .into_response())
}

/// The Pi's own last heard list, for its local status page.
async fn last_heard(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HeardQuery>,
) -> Result<Json<Vec<HeardRow>>, ApiError> {
    let ip = client_ip(&state, &headers, peer);
    let d = approved_device(&state, &q.serial, &q.mac, ip)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let rows = state
        .db
        .last_heard(Some(d.id), limit)
        .map_err(internal)?
        .into_iter()
        .map(|e| e.row)
        .collect();
    Ok(Json(rows))
}
