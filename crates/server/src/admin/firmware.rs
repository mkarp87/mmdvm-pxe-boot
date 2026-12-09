//! Modem firmware: uploads, board profiles, flashing and the Pi maintenance page.

use std::collections::HashMap;

use axum::extract::{Form, Multipart, Query, State};
use axum::response::IntoResponse;
use dmrboot_core::profiles::{BoardProfile, FlashMethod};
use dmrboot_core::wire::CommandKind;
use dmrboot_core::ModemConnection;
use maud::html;
use sha2::{Digest, Sha256};

use super::auth::{random_code, Admin};
use super::devices::command_label;
use super::layout::{age, badge, bytes, shell, until};
use super::{back, nav, Msg, PageResult};
use crate::db::now;
use crate::AppState;

pub const DEFAULT_MAINT_PORT: i64 = 8099;

fn method_label(m: &FlashMethod) -> String {
    match m {
        FlashMethod::SerialGpio {
            boot0_gpio,
            reset_gpio,
            baud,
        } => {
            format!(
                "Serial bootloader, BOOT0 GPIO{boot0_gpio}, RESET GPIO{reset_gpio}, {baud} baud"
            )
        }
        FlashMethod::Dfu { vid_pid, alt } => format!("USB DFU {vid_pid} alt {alt}"),
        FlashMethod::Manual => "By hand".into(),
    }
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let devices: Vec<_> = state
        .db
        .devices()?
        .into_iter()
        .filter(|d| d.is_approved())
        .collect();
    let profiles = state.db.all_profiles();
    let firmware = state.db.firmware()?;
    let history: Vec<_> = state
        .db
        .commands(None, 40)?
        .into_iter()
        .filter(|c| {
            matches!(
                c.payload,
                CommandKind::Flash { .. }
                    | CommandKind::DetectModem
                    | CommandKind::OpenMaintenance { .. }
            )
        })
        .take(10)
        .collect();
    let in_use = |id: &str| {
        devices
            .iter()
            .filter(|d| d.config.modem.profile == id)
            .count()
    };
    let maint_port = state.db.setting_i64("maint_port", DEFAULT_MAINT_PORT);

    let body = html! {
        div.crumb { "modem-firmware" }
        div {
            h1 { "Modem firmware" }
            p.sub { "Flash modem boards remotely, or open a maintenance page on the Pi for a short window." }
        }
        div.row {
            section.card.pad.half {
                h2 { "Flash a device" }
                @if firmware.is_empty() { p.notice.info { "Upload a firmware file below first." } }
                form method="post" action="/firmware/flash" style="display:flex;flex-direction:column;gap:14px" {
                    div.fields {
                        label.field {
                            span { "Device" }
                            select name="device" required {
                                @for d in &devices { option value=(d.id) { (d.config.hostname) " (" (d.config.modem.profile) ")" } }
                            }
                        }
                        label.field {
                            span { "Board profile" }
                            select name="profile" required {
                                @for p in profiles.iter().filter(|p| p.method != FlashMethod::Manual) { option value=(p.id) { (p.name) } }
                            }
                        }
                        label.field {
                            span { "Firmware file" }
                            select name="firmware" required {
                                @for f in &firmware { option value=(f.sha256) { (f.name) " · " (&f.sha256[..10]) } }
                            }
                        }
                    }
                    p.notice.warn { "Some boards need a BOOT0 jumper set or a pad closed before the bootloader answers. That cannot be done remotely. A wrong profile or firmware can leave a board unusable." }
                    label.check { input type="checkbox" name="confirm" required; "I confirmed the profile and firmware match this hardware" }
                    div.actions { button.btn.primary type="submit" { "Flash firmware" } }
                }
                @if !history.is_empty() {
                    div.lbl { "Recent runs" }
                    @for c in &history {
                        div.small {
                            span.mono { (c.hostname) } " · " (command_label(&c.payload)) " · " span.muted { (age(c.created_at)) } " "
                            @match (c.done_at, c.ok) {
                                (Some(_), Some(true)) => (badge("ok plain", "ok")),
                                (Some(_), _) => (badge("err plain", "failed")),
                                (None, _) if c.delivered_at.is_some() => (badge("warn plain", "running")),
                                _ => (badge("plain", "queued")),
                            }
                            @if let Some(o) = &c.output { @if !o.is_empty() { details { summary { "output" } pre.code { (o) } } } }
                        }
                    }
                }
            }
            section.card.pad.half {
                h2 { "Maintenance page on the Pi" }
                p.muted style="margin:0" { "Off by default. Open it for a short window to flash or detect the modem from the site network. It never edits configuration." }
                @for d in &devices {
                    @let open = d.maint_until.is_some_and(|u| u > now());
                    div.box style="padding:12px" {
                        div.head style="align-items:center" {
                            span.mono style="font-weight:600" { (d.config.hostname) }
                            @if open { (badge("ok", &format!("Open, closes in {}", until(d.maint_until.unwrap_or(0))))) } @else { (badge("", "Closed")) }
                        }
                        @if open {
                            div.small.mono {
                                span.muted { "address " } "http://" (if d.config.network.is_static() { d.config.network.address.as_str() } else { d.last_ip.as_str() }) ":" (maint_port)
                                "   " span.muted { "one-time password " } (d.maint_otp.as_deref().unwrap_or(""))
                            }
                        }
                        form.actions method="post" action="/firmware/maintenance" {
                            input type="hidden" name="device" value=(d.id);
                            @if open {
                                button.btn type="submit" name="op" value="extend" { "Extend 15 min" }
                                button.btn.danger type="submit" name="op" value="close" { "Close now" }
                            } @else {
                                select name="minutes" aria-label="Window" style="max-width:120px" {
                                    option value="15" { "15 min" } option value="30" { "30 min" } option value="60" { "60 min" }
                                }
                                button.btn.primary type="submit" name="op" value="open" { "Open" }
                            }
                        }
                    }
                }
                @if devices.is_empty() { p.muted { "No approved devices." } }
                p.muted.small style="margin:0" { "Opens on the Pi's next heartbeat. Site LAN only. Flashing there stops and restarts the enabled modes, the same as a remote flash." }
            }
        }

        section.card {
            div.bar { h2 { "Firmware files" } }
            form.pad method="post" action="/firmware/fetch" {
                div.actions {
                    button.btn type="submit" { "Download latest MMDVM_HS firmware" }
                    label.check { input type="checkbox" name="firmware_auto" checked[state.db.setting_bool("firmware_auto", true)]; "Check weekly for a new release" }
                }
                p.muted.small style="margin:0" {
                    "Hotspot boards (ZUMspot, MMDVM_HS hats, Nano, Skybridge and similar) from github.com/juribeparada/MMDVM_HS. "
                    @let tag = state.db.setting_or("firmware_fetched_tag", "");
                    @if !tag.is_empty() { "Last downloaded: " (tag) ". " }
                    @let err = state.db.setting_or("firmware_fetch_error", "");
                    @if !err.is_empty() { span style="color:var(--err)" { "Last attempt failed: " (err) } }
                }
            }
            div.scroll { table.t {
                tr { th { "Name" } th { "SHA-256" } th { "Size" } th { "Uploaded" } th {} }
                @for f in &firmware {
                    tr {
                        td.mono { (f.name) } td.mono.small { (f.sha256) } td { (bytes(f.size as u64)) }
                        td.muted { (age(f.uploaded_at)) " by " (f.uploaded_by) }
                        td style="text-align:right" {
                            form.inline method="post" action="/firmware/delete" { input type="hidden" name="sha256" value=(f.sha256); button.btn.danger type="submit" { "Delete" } }
                        }
                    }
                }
            } }
            form.pad method="post" action="/firmware/upload" enctype="multipart/form-data" {
                div.actions {
                    input type="file" name="file" required aria-label="Firmware file (.bin or .hex)";
                    button.btn type="submit" { "Upload firmware file" }
                }
                p.muted.small style="margin:0" { "Use the firmware Pi-Star would flash for the board (MMDVM_HS releases for hotspot hats, MMDVM for repeater boards)." }
            }
        }

        section.card {
            div.bar { h2 { "Board profiles" } span.muted.small { "Starts from the boards Pi-Star can flash. None are verified on hardware yet." } }
            div.scroll { table.t {
                tr { th { "Profile" } th { "Connection" } th { "Flash method" } th { "Replaces" } th { "Notes" } th { "Devices" } th {} }
                @for p in &profiles {
                    tr {
                        td.mono style="font-weight:600" { (p.name) br; span.muted.small { (p.id) } }
                        td { (match p.connection { ModemConnection::Gpio => "GPIO", ModemConnection::Usb => "USB" }) }
                        td.wrap { (method_label(&p.method)) }
                        td.mono.small { (p.pistar) }
                        td.wrap.muted.small { (p.notes) }
                        td.mono { (in_use(&p.id)) }
                        td { @if !p.builtin {
                            form.inline method="post" action="/firmware/profiles/delete" { input type="hidden" name="id" value=(p.id); button.btn.danger.link type="submit" { "Delete" } }
                        } }
                    }
                }
            } }
            form.pad method="post" action="/firmware/profiles" {
                h2 { "Add or override a profile" }
                div.fields {
                    label.field.s { span { "Id" } input type="text" name="id" required pattern="[a-z0-9_]+" placeholder="my_repeater_board"; }
                    label.field { span { "Name" } input type="text" name="name" required; }
                    label.field.s { span { "Connection" } select name="connection" { option value="gpio" { "GPIO" } option value="usb" { "USB" } } }
                    label.field.s { span { "Method" } select name="method" { option value="serial_gpio" { "Serial + GPIO" } option value="dfu" { "USB DFU" } option value="manual" { "By hand" } } }
                }
                div.fields {
                    label.field.s { span { "BOOT0 GPIO" } input type="number" name="boot0" value="20"; }
                    label.field.s { span { "RESET GPIO" } input type="number" name="reset" value="21"; }
                    label.field.s { span { "Baud" } input type="number" name="baud" value="57600"; }
                    label.field.s { span { "DFU VID:PID" } input type="text" name="vid_pid" value="1eaf:0003"; }
                    label.field.s { span { "DFU alt" } input type="number" name="alt" value="2"; }
                }
                label.field { span { "Notes" } input type="text" name="notes"; }
                div.actions { button.btn type="submit" { "Save profile" } }
            }
        }
    };
    Ok(shell(
        "Modem firmware",
        &nav(&state, &user.username, "firmware"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn upload(
    State(state): State<AppState>,
    Admin(user): Admin,
    mut mp: Multipart,
) -> PageResult {
    while let Some(field) = mp.next_field().await? {
        if field.name() != Some("file") {
            continue;
        }
        let name: String = field
            .file_name()
            .unwrap_or("firmware.bin")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .take(80)
            .collect();
        let data = field.bytes().await?;
        if data.is_empty() || data.len() > 2 * 1024 * 1024 {
            return Ok(back(
                "/firmware",
                "Firmware files must be between 1 byte and 2 MB.",
            ));
        }
        let sha = hex::encode(Sha256::digest(&data));
        tokio::fs::write(state.data_dir.join("firmware").join(&sha), &data).await?;
        state
            .db
            .add_firmware(&sha, &name, data.len() as i64, &user.username)?;
        state.db.audit(
            &user.username,
            "uploaded firmware",
            &format!("{name} {sha}"),
        );
        return Ok(back("/firmware", "Uploaded."));
    }
    Ok(back("/firmware", "No file received."))
}

pub async fn fetch(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    state.db.set_setting(
        "firmware_auto",
        if f.contains_key("firmware_auto") {
            "1"
        } else {
            "0"
        },
    )?;
    let (db, dir, by) = (
        state.db.clone(),
        state.data_dir.clone(),
        user.username.clone(),
    );
    let res = tokio::task::spawn_blocking(move || crate::fwfetch::fetch_latest(&db, &dir, &by))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(match res {
        Ok((tag, n)) => {
            state.db.audit(
                &user.username,
                "downloaded firmware",
                &format!("{tag}: {n} new"),
            );
            back(
                "/firmware",
                &format!("Downloaded release {tag}: {n} new file(s)."),
            )
        }
        Err(e) => back("/firmware", &format!("Download failed: {e:#}")),
    })
}

pub async fn delete(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let sha = f.get("sha256").cloned().unwrap_or_default();
    if sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
        state.db.delete_firmware(&sha)?;
        let _ = tokio::fs::remove_file(state.data_dir.join("firmware").join(&sha)).await;
        state.db.audit(&user.username, "deleted firmware", &sha);
    }
    Ok(back("/firmware", "Deleted."))
}

pub async fn flash(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    if !f.contains_key("confirm") {
        return Ok(back(
            "/firmware",
            "Confirm the profile matches the hardware first.",
        ));
    }
    let Some(d) = f
        .get("device")
        .and_then(|v| v.parse().ok())
        .and_then(|id| state.db.device(id).ok().flatten())
    else {
        return Ok(back("/firmware", "Pick a device."));
    };
    let profiles = state.db.all_profiles();
    let Some(p) = f
        .get("profile")
        .and_then(|id| profiles.iter().find(|p| &p.id == id))
    else {
        return Ok(back("/firmware", "Pick a board profile."));
    };
    let Some(fw) = f.get("firmware").and_then(|s| {
        state
            .db
            .firmware()
            .ok()?
            .into_iter()
            .find(|x| &x.sha256 == s)
    }) else {
        return Ok(back("/firmware", "Pick a firmware file."));
    };
    if !d.is_approved() || p.method == FlashMethod::Manual {
        return Ok(back(
            "/firmware",
            "That device or profile cannot be flashed remotely.",
        ));
    }
    let kind = CommandKind::Flash {
        profile: p.id.clone(),
        method: p.method.clone(),
        port: d.config.modem.port.clone(),
        firmware_sha256: fw.sha256.clone(),
        firmware_name: fw.name.clone(),
    };
    state.db.queue_command(d.id, &kind, &user.username)?;
    state.db.audit(
        &user.username,
        "queued flash",
        &format!("{}: {} with {}", d.config.hostname, p.id, fw.name),
    );
    Ok(back(
        "/firmware",
        "Flash queued. It starts on the Pi's next heartbeat; the result shows under Recent runs.",
    ))
}

pub async fn maintenance(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(d) = f
        .get("device")
        .and_then(|v| v.parse().ok())
        .and_then(|id| state.db.device(id).ok().flatten())
    else {
        return Ok(back("/firmware", "Pick a device."));
    };
    let port = state.db.setting_i64("maint_port", DEFAULT_MAINT_PORT) as u16;
    match f.get("op").map(String::as_str) {
        Some("close") => {
            state.db.set_maintenance(d.id, None, None)?;
            state
                .db
                .queue_command(d.id, &CommandKind::CloseMaintenance, &user.username)?;
            state.db.audit(
                &user.username,
                "closed maintenance page",
                &d.config.hostname,
            );
            Ok(back("/firmware", "Closing on the next heartbeat."))
        }
        Some(op @ ("open" | "extend")) => {
            let minutes: i64 = if op == "extend" {
                15
            } else {
                f.get("minutes")
                    .and_then(|m| m.parse().ok())
                    .unwrap_or(15)
                    .clamp(5, 120)
            };
            let otp = if op == "extend" {
                d.maint_otp
                    .clone()
                    .unwrap_or_else(|| format!("{}-{}", random_code(4), random_code(4)))
            } else {
                format!("{}-{}", random_code(4), random_code(4))
            };
            let base = if op == "extend" {
                d.maint_until.unwrap_or(now()).max(now())
            } else {
                now()
            };
            let until = base + minutes * 60;
            state.db.set_maintenance(d.id, Some(&otp), Some(until))?;
            let otp_sha256 = hex::encode(Sha256::digest(otp.as_bytes()));
            let method = state
                .db
                .all_profiles()
                .into_iter()
                .find(|p| p.id == d.config.modem.profile)
                .map(|p| p.method)
                .unwrap_or(FlashMethod::Manual);
            let cmd = CommandKind::OpenMaintenance {
                port,
                otp_sha256,
                until: until as u64,
                profile: d.config.modem.profile.clone(),
                method,
            };
            state.db.queue_command(d.id, &cmd, &user.username)?;
            state.db.audit(
                &user.username,
                "opened maintenance page",
                &format!("{} for {minutes} min", d.config.hostname),
            );
            Ok(back("/firmware", "Opening on the Pi's next heartbeat."))
        }
        _ => Ok(back("/firmware", "Unknown action.")),
    }
}

pub async fn save_profile(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let s = |k: &str| f.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let n = |k: &str, d: u32| f.get(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d);
    let id = s("id");
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Ok(back(
            "/firmware",
            "Profile id: lowercase letters, digits and underscores.",
        ));
    }
    let method = match s("method").as_str() {
        "serial_gpio" => FlashMethod::SerialGpio {
            boot0_gpio: n("boot0", 20),
            reset_gpio: n("reset", 21),
            baud: n("baud", 57600),
        },
        "dfu" => FlashMethod::Dfu {
            vid_pid: s("vid_pid"),
            alt: n("alt", 2) as u8,
        },
        _ => FlashMethod::Manual,
    };
    let p = BoardProfile {
        id: id.clone(),
        name: if s("name").is_empty() {
            id.clone()
        } else {
            s("name")
        },
        connection: if s("connection") == "usb" {
            ModemConnection::Usb
        } else {
            ModemConnection::Gpio
        },
        method,
        pistar: String::new(),
        notes: s("notes"),
        verified: false,
        builtin: false,
    };
    state.db.save_profile(&p)?;
    state.db.audit(&user.username, "saved board profile", &id);
    Ok(back("/firmware", "Profile saved."))
}

pub async fn delete_profile(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let id = f.get("id").cloned().unwrap_or_default();
    state.db.delete_profile(&id)?;
    state.db.audit(&user.username, "deleted board profile", &id);
    Ok(back("/firmware", "Profile deleted."))
}
