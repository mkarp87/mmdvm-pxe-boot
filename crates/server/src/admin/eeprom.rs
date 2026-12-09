//! Admin-only recovery card generation and read-only EEPROM verification.
//! A remote update only stages the official recovery files on the Pi's own
//! SD card; the bootloader applies them on the next reboot.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use anyhow::{ensure, Context, Result};
use axum::extract::{Form, Multipart, Path as AxumPath, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use dmrboot_core::eeprom::{has_network_boot, parse_boot_order, EepromProfile};
use dmrboot_core::wire::{CommandKind, Heartbeat};
use dmrboot_core::PiModel;
use maud::{html, Markup};
use serde::{Deserialize, Serialize};

use super::auth::{random_token, Admin};
use super::layout::{local_date, shell};
use super::{back, nav, Msg, PageResult};
use crate::db::{now, Device};
use crate::{alerts, sdimage, AppState};

const TOOL: &str = "/opt/rpi-eeprom/rpi-eeprom-config";
const PREPARE: &str = "/usr/share/dmrboot/eeprom_recovery.py";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Expectation {
    serial: String,
    profile: EepromProfile,
    previous_boot: String,
    outcome: String,
    checked_at: Option<i64>,
}

fn expectation_key(d: &Device) -> String {
    format!("eeprom_expectation_{}", d.serial)
}

fn expectation(state: &AppState, d: &Device) -> Option<Expectation> {
    let value: Expectation = serde_json::from_str(&state.db.setting(&expectation_key(d))?).ok()?;
    (value.serial == d.serial).then_some(value)
}

fn supported(d: &Device) -> bool {
    matches!(PiModel::parse(&d.model), PiModel::Pi4 | PiModel::Pi5)
}

fn profile_from_fields(order: &str, timeout: &str, retries: &str) -> Result<EepromProfile> {
    let profile = EepromProfile {
        boot_order: parse_boot_order(order).context("Invalid boot order")?,
        tftp_file_timeout: timeout.parse().context("Invalid timeout")?,
        net_boot_max_retries: retries.parse().context("Invalid retry count")?,
    };
    ensure!(
        profile.valid(),
        "EEPROM profile is outside supported limits"
    );
    Ok(profile)
}

fn profile_fields(profile: EepromProfile) -> Markup {
    html! {
        label.field {
            span { "Boot order" }
            select name="boot_order" {
                option value="0xf21" selected[profile.boot_order == 0xf21] { "SD → network → repeat (0xf21)" }
                option value="0xf12" selected[profile.boot_order == 0xf12] { "Network → SD → repeat (0xf12)" }
                option value="0xf241" selected[profile.boot_order == 0xf241] { "SD → USB → network → repeat (0xf241)" }
            }
        }
        label.field { span { "TFTP file timeout (ms)" }
            input type="number" name="tftp_file_timeout" min="5000" max="600000" value=(profile.tftp_file_timeout) required;
        }
        label.field { span { "Network retries" }
            input type="number" name="net_boot_max_retries" min="0" max="10" value=(profile.net_boot_max_retries) required;
        }
    }
}

pub fn device_panel(state: &AppState, d: &Device) -> Markup {
    if !supported(d) {
        return html! {
            section.card.pad {
                h2 { "Bootloader EEPROM" }
                @if PiModel::parse(&d.model) == PiModel::Pi3BPlus {
                    p.muted { "Pi 3B+ supports native Ethernet boot; no configurable bootloader EEPROM." }
                } @else {
                    p.muted { "EEPROM management is available for recognized Pi 4 and Pi 5 devices only." }
                }
            }
        };
    }
    let current = d.status.as_ref().and_then(|s| s.eeprom.as_ref());
    let target = expectation(state, d);
    let profile = target.as_ref().map(|e| e.profile).unwrap_or_default();
    html! {
        section.card.pad {
            h2 { "Bootloader EEPROM" }
            @if !d.online() { p.notice.warn { "Offline: showing the last reported settings." } }
            @if let Some(s) = current {
                div.small.mono style="display:flex;flex-direction:column;gap:6px" {
                    @if let Some(ts) = s.build_timestamp.and_then(|t| i64::try_from(t).ok()).filter(|t| *t < 4_102_444_800) {
                        div { "Firmware build " (local_date(ts)) }
                    } @else { div { "Firmware build: unknown" } }
                    div { "BOOT_ORDER: " (s.boot_order.map(|o| format!("0x{o:x}")).unwrap_or_else(|| "unknown".into())) }
                    div { "TFTP_FILE_TIMEOUT: " (s.tftp_file_timeout.map(|v| format!("{v} ms")).unwrap_or_else(|| "unknown".into())) }
                    div { "NET_BOOT_MAX_RETRIES: " (s.net_boot_max_retries.map(|v| v.to_string()).unwrap_or_else(|| "unknown".into())) }
                    div { "Readback: " (if s.config_source.is_empty() { "unavailable" } else { s.config_source.as_str() }) }
                }
                p.muted.small { "Unset timeout/retry values are shown using documented defaults (30 seconds / 0 retries); unknown values are not guessed." }
                @match s.boot_order {
                    Some(o) if has_network_boot(o) => p.small { "Wired network boot is present in the reported order." },
                    Some(_) => p.notice.warn { "Wired network fallback is not enabled in the reported order." },
                    None => p.muted.small { "Network boot configuration could not be determined." },
                }
            } @else {
                p.muted { "No EEPROM report yet. Install an image with the updated agent." }
            }
            @if let Some(e) = &target {
                p.small { "Expected profile: " (format!("0x{:x}, {} ms, {} retries", e.profile.boot_order, e.profile.tftp_file_timeout, e.profile.net_boot_max_retries)) }
                @match e.outcome.as_str() {
                    "verified" => p.notice.ok { "Verified on a subsequent boot." },
                    "mismatch" => p.notice.warn { "The subsequent boot reported different EEPROM settings." },
                    _ => p.muted { "Waiting for readable EEPROM settings on a subsequent boot." },
                }
                @if let Some(ts) = e.checked_at { p.small { "Checked " (local_date(ts)) } }
            }
            a.btn href="/eeprom" { "Build EEPROM recovery utility card" }
            @if d.is_approved() {
                details style="margin-top:14px" {
                    summary { "Update over the network (needs this Pi's SD card)" }
                    form method="post" enctype="multipart/form-data" action={"/devices/" (d.id) "/eeprom-stage"} style="margin-top:12px" {
                        p.muted.small { "Uses the same official files as the recovery card. The files are put on the Pi's DMRBOOT SD card; after you press Reboot Pi, the bootloader applies them and restarts by itself. The Pi needs its SD card and must stay powered. Network-only Pis with no card cannot use this." }
                        div.fields {
                            (profile_fields(profile))
                            label.field { span { "Original recovery.bin" } input type="file" name="recovery" accept=".bin" required; }
                            label.field { span { "Original pieeprom.bin (or pieeprom.upd)" } input type="file" name="image" accept=".bin,.upd" required; }
                            label.field { span { "Original pieeprom.sig" } input type="file" name="signature" accept=".sig" required; }
                        }
                        p.notice.warn { "This changes persistent firmware. The files must be the official ones for this exact model (Pi 4 or Pi 5), and unsigned boot only. Not tested on hardware here: try it on a spare Pi first, with reliable power." }
                        label.check { input type="checkbox" name="confirm" value="yes" required; "I verified the files match this Pi's model and the Pi has reliable power." }
                        div.actions { button.btn.primary type="submit" disabled[!d.online() || current.is_none_or(|s| s.boot_id.is_empty())] { "Put the update on the SD card" } }
                    }
                }
            }
            @if d.is_approved() {
                form method="post" action={"/devices/" (d.id) "/eeprom-expect"} {
                    div.fields { (profile_fields(profile)) }
                    p.muted.small { "Tracking only: this does not flash firmware or reboot the Pi. Set this before applying a recovery card to verify the next boot." }
                    div.actions {
                        button.btn type="submit" name="action" value="track" disabled[current.is_none_or(|s| s.boot_id.is_empty())] { "Track settings on next boot" }
                        @if target.is_some() { button.btn type="submit" name="action" value="clear" { "Clear tracking" } }
                    }
                }
            }
        }
    }
}

pub async fn expect(
    State(state): State<AppState>,
    Admin(user): Admin,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    let path = format!("/devices/{id}");
    if !d.is_approved() || !supported(&d) {
        return Ok(back(
            &path,
            "EEPROM tracking is available on approved Pi 4/5 devices only",
        ));
    }
    let get = |key: &str| form.get(key).map(String::as_str).unwrap_or("");
    if get("action") == "clear" {
        state.db.set_setting(&expectation_key(&d), "")?;
        state
            .db
            .audit(&user.username, "EEPROM tracking cleared", &d.serial);
        return Ok(back(&path, "EEPROM tracking cleared"));
    }
    if get("action") != "track" {
        return Ok(back(&path, "Unknown tracking action"));
    }
    let Some(s) = d.status.as_ref().and_then(|h| h.eeprom.as_ref()) else {
        return Ok(back(&path, "No EEPROM baseline report yet"));
    };
    if s.boot_id.is_empty() {
        return Ok(back(&path, "No boot ID in the baseline report"));
    }
    let profile = profile_from_fields(
        get("boot_order"),
        get("tftp_file_timeout"),
        get("net_boot_max_retries"),
    )?;
    let pending = Expectation {
        serial: d.serial.clone(),
        profile,
        previous_boot: s.boot_id.clone(),
        outcome: "pending".into(),
        checked_at: None,
    };
    state
        .db
        .set_setting(&expectation_key(&d), &serde_json::to_string(&pending)?)?;
    state
        .db
        .audit(&user.username, "EEPROM verification requested", &d.serial);
    Ok(back(
        &path,
        "Tracking enabled. No firmware has been written.",
    ))
}

/// Called only after the server has checked the agent identity. No routine
/// alerts, and never treat missing/conditional readback as a failed update.
pub fn verify_heartbeat(state: &AppState, d: &Device, hb: &Heartbeat) {
    if !d.is_approved() || !supported(d) {
        return;
    }
    let key = expectation_key(d);
    let Some(before) = state.db.setting(&key) else {
        return;
    };
    let Ok(mut pending) = serde_json::from_str::<Expectation>(&before) else {
        return;
    };
    if pending.serial != d.serial || pending.outcome != "pending" {
        return;
    }
    let Some(s) = &hb.eeprom else { return };
    if s.boot_id.is_empty() || s.boot_id == pending.previous_boot {
        return;
    }
    let Some(observed) = s.observed_profile() else {
        return;
    };
    let matched = observed == pending.profile;
    pending.outcome = if matched { "verified" } else { "mismatch" }.into();
    pending.checked_at = Some(now());
    let Ok(json) = serde_json::to_string(&pending) else {
        return;
    };
    if !state
        .db
        .compare_setting(&key, &before, &json)
        .unwrap_or(false)
    {
        return;
    }
    let detail = format!(
        "{} ({}): expected 0x{:x}, {} ms, {} retries; observed 0x{:x}, {} ms, {} retries",
        d.config.hostname,
        d.serial,
        pending.profile.boot_order,
        pending.profile.tftp_file_timeout,
        pending.profile.net_boot_max_retries,
        observed.boot_order,
        observed.tftp_file_timeout,
        observed.net_boot_max_retries,
    );
    state.db.audit(
        "agent",
        if matched {
            "EEPROM verified"
        } else {
            "EEPROM mismatch"
        },
        &detail,
    );
    if !matched && state.db.setting_bool("alert_eeprom", true) {
        alerts::telegram(
            state,
            format!("DMRBOOT: EEPROM verification mismatch\n{detail}"),
        );
    }
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let ready = Path::new(TOOL).is_file() && Path::new(PREPARE).is_file();
    let body = html! {
        div.crumb { a href="/enrollment" { "enrollment" } " / EEPROM" }
        h1 { "EEPROM recovery utility" }
        p.sub { "Pi 4 and Pi 5: build a temporary EEPROM recovery SD card, including longer TFTP timeouts for WAN network boot." }
        section.card.pad {
            h2 { "Customize an official recovery card" }
            p { "Use Raspberry Pi Imager to make the official network boot utility for the exact model, then upload its recovery.bin, pieeprom.bin (or pieeprom.upd) and pieeprom.sig. Only normal unsigned recovery images are supported." }
            a href="https://github.com/raspberrypi/rpi-eeprom/releases" target="_blank" rel="noopener" { "Official Raspberry Pi EEPROM releases" }
            @if !ready {
                p.notice.warn { "The server needs the official rpi-eeprom-config tool mounted read-only at /opt/rpi-eeprom. See EEPROM-NOTES.md in the repository. No card can be generated until it is installed." }
            }
            form method="post" enctype="multipart/form-data" action="/eeprom/build" {
                div.fields {
                    label.field { span { "Target model" } select name="model" { option value="pi4" { "Raspberry Pi 4 (BCM2711)" } option value="pi5" { "Raspberry Pi 5 (BCM2712)" } } }
                    (profile_fields(EepromProfile::default()))
                    label.field { span { "Original recovery.bin" } input type="file" name="recovery" accept=".bin" required; }
                    label.field { span { "Original pieeprom.bin (or pieeprom.upd)" } input type="file" name="image" accept=".bin,.upd" required; }
                    label.field { span { "Original pieeprom.sig" } input type="file" name="signature" accept=".sig" required; }
                }
                p.notice.warn { "The EEPROM image size and checksum are checked, but the recovery executable must come from the same official model-specific release. Never use this card on a different model, a secure-boot device or with uncertain power. This changes persistent firmware, not the SD operating system." }
                label.check { input type="checkbox" name="confirm" value="yes" required; "I verified the official recovery files match the target board and understand this is an EEPROM update." }
                div.actions { button.btn.primary type="submit" disabled[!ready] { "Build and download EEPROM recovery SD image" } }
            }
            p.muted.small { "Write the downloaded .img.gz to a spare SD card. Power off, insert it, power on and wait for the green success indication. Power off and remove the utility card. Do not interrupt the update. Use a device's EEPROM panel to track the expected profile before the next normal boot." }
            p.muted.small { "To update a Pi that is already running, use the device's EEPROM panel: it puts the same files on the Pi's own SD card and the bootloader applies them on the next reboot. Nothing is flashed until you reboot the Pi." }
        }
    };
    Ok(shell(
        "EEPROM recovery",
        &nav(&state, &user.username, "enrollment"),
        q.get(),
        body,
    )
    .into_response())
}

async fn upload(mut multipart: Multipart) -> Result<HashMap<String, Vec<u8>>> {
    let mut fields = HashMap::new();
    while let Some(mut field) = multipart.next_field().await? {
        let name = field.name().context("Unnamed upload field")?.to_string();
        let limit = match name.as_str() {
            "recovery" => 4 * 1024 * 1024,
            "image" => 2 * 1024 * 1024,
            "signature" => 4096,
            "model" | "boot_order" | "tftp_file_timeout" | "net_boot_max_retries" | "confirm" => 64,
            _ => anyhow::bail!("Unknown EEPROM upload field"),
        };
        ensure!(!fields.contains_key(&name), "Duplicate upload field");
        let mut data = Vec::new();
        while let Some(chunk) = field.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= limit,
                "EEPROM upload exceeds its size limit"
            );
            data.extend_from_slice(&chunk);
        }
        fields.insert(name, data);
    }
    Ok(fields)
}

/// Runs the official-tool helper on the uploaded files and returns the work
/// folder (the caller removes it) and the folder with the three outputs.
fn run_prepare(
    state: &AppState,
    fields: &HashMap<String, Vec<u8>>,
    model: &str,
    profile: EepromProfile,
) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    ensure!(
        Path::new(TOOL).is_file(),
        "Install the official read-only EEPROM config tool first"
    );
    ensure!(
        Path::new(PREPARE).is_file(),
        "EEPROM recovery helper is not installed in the server image"
    );
    let tmp = state
        .data_dir
        .join("tmp")
        .join(format!("eeprom-{}", random_token(16)));
    std::fs::create_dir_all(state.data_dir.join("tmp"))?;
    std::fs::create_dir(&tmp)?;
    let result = (|| -> Result<std::path::PathBuf> {
        let source = tmp.join("source");
        let output = tmp.join("output");
        std::fs::create_dir(&source)?;
        for (key, filename) in [
            ("recovery", "recovery.bin"),
            ("image", "pieeprom.bin"),
            ("signature", "pieeprom.sig"),
        ] {
            let data = fields
                .get(key)
                .with_context(|| format!("Missing {filename}"))?;
            ensure!(!data.is_empty(), "Empty {filename}");
            std::fs::write(source.join(filename), data)?;
        }
        let proc = Command::new("python3")
            .arg(PREPARE)
            .args(["--tool", TOOL, "--source"])
            .arg(&source)
            .arg("--output")
            .arg(&output)
            .args([
                "--model",
                model,
                "--order",
                &format!("0x{:x}", profile.boot_order),
                "--timeout",
                &profile.tftp_file_timeout.to_string(),
                "--retries",
                &profile.net_boot_max_retries.to_string(),
            ])
            .output()?;
        ensure!(
            proc.status.success(),
            "{}",
            String::from_utf8_lossy(&proc.stderr)
        );
        Ok(output)
    })();
    match result {
        Ok(output) => Ok((tmp, output)),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            Err(e)
        }
    }
}

fn build_card(
    state: &AppState,
    fields: HashMap<String, Vec<u8>>,
    model: &str,
    profile: EepromProfile,
) -> Result<Vec<u8>> {
    let (tmp, output) = run_prepare(state, &fields, model, profile)?;
    let result = (|| -> Result<Vec<u8>> {
        let files = [
            "recovery.bin",
            "pieeprom.bin",
            "pieeprom.sig",
            "BOOTCONF.TXT",
            "ORIGCONF.TXT",
            "README.TXT",
        ]
        .iter()
        .map(|name| (name.to_string(), output.join(name)))
        .collect::<Vec<_>>();
        let (gz, _, _) =
            sdimage::make_image(state, &files, &[], *b"DMREEPROM  ", 64 * 1024 * 1024)?;
        Ok(gz)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

pub async fn build(
    State(state): State<AppState>,
    Admin(user): Admin,
    multipart: Multipart,
) -> PageResult {
    let fields = upload(multipart).await?;
    let get =
        |key: &str| std::str::from_utf8(fields.get(key).map(Vec::as_slice).unwrap_or_default());
    if get("confirm").ok() != Some("yes") {
        return Ok(back(
            "/eeprom",
            "Confirm the source firmware and target model first",
        ));
    }
    let model = match get("model").ok() {
        Some("pi4") => "pi4",
        Some("pi5") => "pi5",
        _ => return Ok(back("/eeprom", "Select a supported model")),
    };
    let profile = profile_from_fields(
        get("boot_order")?,
        get("tftp_file_timeout")?,
        get("net_boot_max_retries")?,
    )?;
    let st = state.clone();
    let gz = tokio::task::spawn_blocking(move || build_card(&st, fields, model, profile)).await??;
    state.db.audit(
        &user.username,
        "EEPROM utility generated",
        &format!(
            "{model}: 0x{:x}, {} ms, {} retries",
            profile.boot_order, profile.tftp_file_timeout, profile.net_boot_max_retries
        ),
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"dmrboot-{model}-eeprom-recovery.img.gz\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        gz,
    )
        .into_response())
}

// ---------------- staging an update for a Pi's SD card ----------------

/// Names of the staged files. The Pi gets them under these names.
const STAGED: [&str; 3] = ["recovery.bin", "pieeprom.upd", "pieeprom.sig"];

fn staged_dir(state: &AppState, serial: &str) -> std::path::PathBuf {
    state.data_dir.join("eeprom-staged").join(serial)
}

/// A staged file for `serial`, for the agent download.
pub fn staged_file(state: &AppState, serial: &str, name: &str) -> Option<Vec<u8>> {
    if !STAGED.contains(&name) {
        return None;
    }
    std::fs::read(staged_dir(state, serial).join(name)).ok()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(data))
}

/// Builds the update from the uploaded official files and keeps the three
/// files the card needs. Returns their SHA-256 sums (recovery, image, sig).
fn stage_files(
    state: &AppState,
    d: &Device,
    fields: &HashMap<String, Vec<u8>>,
    model: &str,
    profile: EepromProfile,
) -> Result<[String; 3]> {
    let (tmp, output) = run_prepare(state, fields, model, profile)?;
    let result = (|| -> Result<[String; 3]> {
        let dest = staged_dir(state, &d.serial);
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest)?;
        let mut sums = [String::new(), String::new(), String::new()];
        // The bootloader applies pieeprom.upd and restarts by itself.
        for (i, (from, to)) in [
            ("recovery.bin", "recovery.bin"),
            ("pieeprom.bin", "pieeprom.upd"),
            ("pieeprom.sig", "pieeprom.sig"),
        ]
        .iter()
        .enumerate()
        {
            let data = std::fs::read(output.join(from))?;
            sums[i] = sha256_hex(&data);
            std::fs::write(dest.join(to), data)?;
        }
        Ok(sums)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

pub async fn stage(
    State(state): State<AppState>,
    Admin(user): Admin,
    AxumPath(id): AxumPath<i64>,
    multipart: Multipart,
) -> PageResult {
    let path = format!("/devices/{id}");
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    if !d.is_approved() || !supported(&d) {
        return Ok(back(
            &path,
            "Remote EEPROM update is for approved Pi 4 and Pi 5 devices only",
        ));
    }
    let fields = upload(multipart).await?;
    let get =
        |key: &str| std::str::from_utf8(fields.get(key).map(Vec::as_slice).unwrap_or_default());
    if get("confirm").ok() != Some("yes") {
        return Ok(back(
            &path,
            "Confirm the source firmware and the power first",
        ));
    }
    if !d.online() {
        return Ok(back(&path, "The Pi must be online to stage an update"));
    }
    if d.sd_mode == "never" {
        return Ok(back(&path, "SD card writing is off for this Pi"));
    }
    let Some(baseline) = d.status.as_ref().and_then(|h| h.eeprom.as_ref()) else {
        return Ok(back(
            &path,
            "No EEPROM baseline report yet: boot an image with the updated agent first",
        ));
    };
    if baseline.boot_id.is_empty() || baseline.boot_order.is_none() {
        return Ok(back(
            &path,
            "The Pi has not reported readable EEPROM settings yet, so the update could not be verified",
        ));
    }
    let model = if PiModel::parse(&d.model) == PiModel::Pi5 {
        "pi5"
    } else {
        "pi4"
    };
    let profile = profile_from_fields(
        get("boot_order")?,
        get("tftp_file_timeout")?,
        get("net_boot_max_retries")?,
    )?;
    let previous_boot = baseline.boot_id.clone();
    let st = state.clone();
    let dev = d.clone();
    let sums = tokio::task::spawn_blocking(move || stage_files(&st, &dev, &fields, model, profile))
        .await??;
    state.db.queue_command(
        id,
        &CommandKind::StageEeprom {
            recovery_sha256: sums[0].clone(),
            image_sha256: sums[1].clone(),
            sig_sha256: sums[2].clone(),
        },
        &user.username,
    )?;
    // Verify the settings on the first boot after the update.
    let pending = Expectation {
        serial: d.serial.clone(),
        profile,
        previous_boot,
        outcome: "pending".into(),
        checked_at: None,
    };
    state
        .db
        .set_setting(&expectation_key(&d), &serde_json::to_string(&pending)?)?;
    state.db.audit(
        &user.username,
        "EEPROM update staged",
        &format!(
            "{} ({}): 0x{:x}, {} ms, {} retries",
            d.config.hostname,
            d.serial,
            profile.boot_order,
            profile.tftp_file_timeout,
            profile.net_boot_max_retries
        ),
    );
    Ok(back(
        &path,
        "Queued. When the Pi reports the files are on its SD card, use Reboot Pi to apply the update. Do not cut the power while it runs.",
    ))
}
