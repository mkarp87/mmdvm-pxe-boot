//! Enrollment rules, blocked serials, the universal SD image and router help.

use std::collections::HashMap;

use axum::extract::{Form, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use maud::html;

use super::auth::Admin;
use super::layout::{age, shell};
use super::{back, nav, Msg, PageResult};
use crate::images::Images;
use crate::{sdimage, AppState};
use dmrboot_core::DeviceRole;

async fn page_handler(state: &AppState, user: &str, flash: Option<&str>) -> PageResult {
    let db = &state.db;
    let networks = db.networks()?;
    let blocked = db.blocked()?;
    let url = state.public_url();
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', ':'])
        .next()
        .unwrap_or("")
        .to_string();
    let active = Images::new(&state.data_dir).active(db);
    let key_required = db.setting_bool("enroll_key_required", false);

    let body = html! {
        div.crumb { "enrollment" }
        div {
            h1 { "Enrollment & SD images" }
            p.sub { "New Pis add themselves as pending. You approve each one by hand." }
        }
        div.row {
            section.card.pad.half {
                h2 { "Enrollment rules" }
                form method="post" action="/enrollment" style="display:flex;flex-direction:column;gap:14px" {
                    label.check { input type="checkbox" name="enroll_enabled" checked[db.setting_bool("enroll_enabled", true)]; "Accept new devices as pending" }
                    div.fields {
                        label.field.s { span { "New pending per hour" } input type="number" min="1" name="pending_per_hour" value=(db.setting_i64("pending_per_hour", 5)); }
                        label.field.s { span { "Max pending at once" } input type="number" min="1" name="max_pending" value=(db.setting_i64("max_pending", 10)); }
                        label.field.s { span { "Pending check-in (minutes)" } input type="number" min="1" max="1440" name="pending_check_min" value=(db.setting_i64("pending_check_min", 60)); }
                    }
                    div.fields {
                        label.field.s { span { "Heartbeat (seconds)" } input type="number" min="5" max="300" name="heartbeat_secs" value=(db.setting_i64("heartbeat_secs", 20)); }
                    }
                    p.muted.small style="margin:0" { "How often a running Pi checks in. Higher means less heartbeat traffic. Updated agents watch for commands and configuration changes between heartbeats. A Pi counts as offline after four missed heartbeats." }
                    p.muted.small style="margin:0" { "A pending Pi asks this often whether you've approved it. After approving, power-cycle it to start it straight away." }
                    label.check { input type="checkbox" name="light_boot" checked[db.setting_bool("light_boot", true)]; "Light network boot: the Pi gets a small first stage over TFTP and downloads the rest over HTTP (needs the public URL set and an image built with stage 1)" }
                    label.field {
                        span { "SD card boot order (Pi 3B+, every Pi without its own)" }
                        select name="card_boot_order" {
                            @for o in dmrboot_core::sdcard::BOOT_ORDERS {
                                option value=(o) selected[crate::sdimage::site_boot_order(db) == o] { (dmrboot_core::sdcard::boot_order_label(o)) }
                            }
                        }
                    }
                    p.muted.small style="margin:0" { "U-Boot on the card tries these in order. Network boots the server's image over HTTP; slot 1 is the card's current image, slot 2 the other one. Online Pis rewrite their cards when this changes." }
                    label.check { input type="checkbox" name="uboot_boot" checked[db.setting_bool("uboot_boot", true)]; "U-Boot network boot for Pi 3B+ and Pi 4: the firmware loads only U-Boot over TFTP, U-Boot downloads the kernel and the full image over HTTP (much faster; needs an http:// public URL and an image built with U-Boot)" }
                    label.check { input type="checkbox" name="alert_new_pending" checked[db.setting_bool("alert_new_pending", true)]; "Telegram alert for each new pending device" }
                    label.check { input type="checkbox" name="pin_source_ip" checked[db.setting_bool("pin_source_ip", false)]; "Approved devices must call from their own static address" }
                    label.check { input type="checkbox" name="enroll_key_required" checked[key_required]; "Require a site-wide shared key (off by default)" }
                    label.field { span { "Shared key (written onto new SD images)" } input type="text" name="enroll_key" value=(db.setting_or("enroll_key", "")); }
                    div.actions { button.btn.primary type="submit" { "Save rules" } }
                }
            }
            section.card.pad.half {
                h2 { "Allowed site networks" }
                @if networks.is_empty() {
                    p.notice.warn { "No networks listed, so enrollment is accepted from any address. Add your site LANs to restrict it." }
                }
                @for (cidr, label) in &networks {
                    form.actions method="post" action="/enrollment/networks/remove" style="justify-content:space-between;padding:4px 12px;background:var(--bg);border:1px solid var(--line2);border-radius:6px" {
                        span.mono { (cidr) " " span.muted { (label) } }
                        input type="hidden" name="cidr" value=(cidr);
                        button.btn.danger.link type="submit" { "Remove" }
                    }
                }
                form.actions method="post" action="/enrollment/networks" {
                    input type="text" name="cidr" placeholder="198.51.100.0/24" aria-label="Network in CIDR form" style="flex:1 1 180px" required;
                    input type="text" name="label" placeholder="site name" aria-label="Label" style="flex:1 1 120px";
                    button.btn type="submit" { "Add network" }
                }
                h2 style="margin-top:8px" { "Blocked serials" }
                @if blocked.is_empty() {
                    p.muted style="margin:0" { "None. Rejecting a pending device blocks its serial." }
                }
                @for (serial, at) in &blocked {
                    form.actions method="post" action="/enrollment/unblock" style="justify-content:space-between" {
                        span.mono { (serial) " " span.muted { (age(*at)) } }
                        input type="hidden" name="serial" value=(serial);
                        button.btn.link type="submit" { "Unblock" }
                    }
                }
            }
        }
        section.card.pad {
            h2 { "Pi 4 / Pi 5 EEPROM recovery" }
            p.muted { "Build a model-specific recovery utility card with network boot and longer TFTP timeouts. This works even before a Pi enrolls." }
            a.btn href="/eeprom" { "EEPROM recovery utility" }
        }
        section.card.pad {
            h2 { "Universal SD image" }
            p.muted style="margin:0" { "One card for every Pi. It boots the same RAM image as network boot, enrolls itself and waits for your approval. It holds no passwords." }
            @if url.is_empty() {
                p.notice.warn { "Set the public URL under Site settings first. The card needs it to find this server." }
            }
            div.actions {
                span.badge.plain.mono { "image " (active.as_deref().unwrap_or("none installed")) }
                span.badge.plain.mono { "server " (if url.is_empty() { "not set" } else { url.as_str() }) }
                @if key_required { span.badge.warn.plain { "shared key included" } }
            }
            div.actions {
                a.btn.primary href="/sd/universal" { "Build and download universal SD image" }
                a.btn href="/sd/universal?role=meshcore_display" { "MeshCore display card" }
                a.btn href="/sd/universal?role=camera_wall" { "Unifi Camera Viewer card" }
            }
            p.muted.small style="margin:0" { "For a Pi on Wi-Fi, use the MeshCore display or Unifi Camera Viewer card and fill in the Wi-Fi lines in meshcore.conf or wifi.conf on it before first boot." }
            p.muted.small style="margin:0" { "Write the .img.gz with Raspberry Pi Imager or balenaEtcher. Per-device cards are on each device's page." }
        }
        section.card.pad {
            h2 { "SD cards written by the Pis" }
            p.muted style="margin:0" { "A Pi running from the network or its card can write its own SD card, so every Pi keeps an up-to-date offline fallback without you burning cards. It only ever writes a blank card or a DMRBOOT card this system made. A card with anything else on it, such as Pi-Star or the Pi 3B+ network-boot card, is never touched." }
            form method="post" action="/enrollment/sd" style="display:flex;flex-direction:column;gap:14px" {
                label.check { input type="checkbox" name="sd_write_blank" checked[db.setting_bool("sd_write_blank", true)]; "Install onto a blank card put in a Pi" }
                label.check { input type="checkbox" name="sd_auto_update" checked[db.setting_bool("sd_auto_update", true)]; "Update a DMRBOOT card when the Pi runs a newer image or newer settings" }
                label.check { input type="checkbox" name="sd_auto_trial" checked[db.setting_bool("sd_auto_trial", true)]; "Pi 4 and Pi 5 running from their card: try the new image from the spare slot, and fall back on their own if it fails" }
                label.check { input type="checkbox" name="sd_mirror" checked[db.setting_bool("sd_mirror", true)]; "Keep a copy of the running image in the spare slot as a backup" }
                div.fields {
                    label.field.s style="max-width:220px" { span { "Wait while healthy (minutes)" } input type="number" min="1" max="1440" name="sd_settle_min" value=(sd_settle_min(db)); }
                }
                p.muted.small style="margin:0" { "Each card has two image slots. A new image goes into the spare slot; the slot with the last good image is kept. A Pi writes only after it has run its current image and settings with every mode linked for this long. A Pi trying a new image from its card keeps it only after every mode has been linked for this long; otherwise, or if it hangs or loses power, it boots the old slot again. Pi 3B+ can't fall back on its own, so it only tries an image when you press Update SD card now. Each device can opt out on its own page." }
                div.actions { button.btn.primary type="submit" { "Save SD card rules" } }
            }
        }
        section.card.pad {
            h2 { "Pi 3B+ network-boot card" }
            p.muted style="margin:0" { "The Pi 3B+ always tries the SD card first. This card holds only bootcode.bin from the active image, so the Pi boots from this server every time. Leave it in the Pi. It has no offline fallback and is never overwritten by SD updates." }
            div.actions { a.btn href="/sd/pi3-netboot" { "Download Pi 3B+ network-boot card" } }
        }
        section.card.pad {
            h2 { "Site router and Pi setup" }
            p.muted style="margin:0" { "Values for each site's DHCP server. Not yet verified against RouterOS on real hardware." }
            div.row {
                pre.code style="flex:1 1 300px" {
                    "Router DHCP (per site)\n"
                    "next-server / option 66: " (if host.is_empty() { "<this server's address>" } else { host.as_str() }) "\n"
                    "option 43 (vendor):      \"Raspberry Pi Boot\"\n"
                    "TFTP:                    UDP 69 to this server\n"
                    "Keep static Pi addresses outside the pool."
                }
                pre.code style="flex:1 1 300px" {
                    "Pi 4 / Pi 5 EEPROM (one time, from an SD card)\n"
                    "sudo rpi-eeprom-config --edit\n"
                    "BOOT_ORDER=0xf12   # network, then SD\n\n"
                    "Pi 3B+: boots the SD card first when one is\n"
                    "inserted, otherwise tries the network."
                }
            }
        }
    };
    Ok(shell("Enrollment", &nav(state, user, "enrollment"), flash, body).into_response())
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    page_handler(&state, &user.username, q.get()).await
}

pub fn sd_settle_min(db: &crate::db::Db) -> i64 {
    db.setting_i64("sd_settle_min", 30).clamp(1, 1440)
}

pub async fn save_sd(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    for k in [
        "sd_write_blank",
        "sd_auto_update",
        "sd_auto_trial",
        "sd_mirror",
    ] {
        db.set_setting(k, if f.contains_key(k) { "1" } else { "0" })?;
    }
    if let Some(v) = f
        .get("sd_settle_min")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (1..=1440).contains(v))
    {
        db.set_setting("sd_settle_min", &v.to_string())?;
    }
    db.audit(&user.username, "saved SD card rules", "");
    Ok(back("/enrollment", "SD card rules saved."))
}

pub async fn save(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    for k in [
        "enroll_enabled",
        "alert_new_pending",
        "pin_source_ip",
        "enroll_key_required",
        "light_boot",
        "uboot_boot",
    ] {
        db.set_setting(k, if f.contains_key(k) { "1" } else { "0" })?;
    }
    if let Some(o) = f.get("card_boot_order") {
        db.set_setting(
            crate::sdimage::BOOT_ORDER_SETTING,
            &dmrboot_core::sdcard::normalize_boot_order(o),
        )?;
    }
    if let Some(v) = f
        .get("pending_check_min")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (1..=1440).contains(v))
    {
        db.set_setting("pending_check_min", &v.to_string())?;
    }
    if let Some(v) = f
        .get("heartbeat_secs")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (5..=300).contains(v))
    {
        db.set_setting("heartbeat_secs", &v.to_string())?;
        crate::db::set_heartbeat_secs(v as u64);
    }
    for k in ["pending_per_hour", "max_pending"] {
        if let Some(v) = f
            .get(k)
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v > 0)
        {
            db.set_setting(k, &v.to_string())?;
        }
    }
    let key = f
        .get("enroll_key")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if f.contains_key("enroll_key_required") && key.len() < 8 {
        return Ok(back(
            "/enrollment",
            "The shared key must be at least 8 characters when required.",
        ));
    }
    db.set_setting("enroll_key", &key)?;
    db.audit(&user.username, "saved enrollment rules", "");
    Ok(back("/enrollment", "Saved."))
}

pub async fn add_network(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let cidr = f.get("cidr").map(|s| s.trim()).unwrap_or("");
    let Ok(net) = cidr.parse::<ipnet::IpNet>() else {
        return Ok(back("/enrollment", "Enter a network like 198.51.100.0/24."));
    };
    let label = f.get("label").map(|s| s.trim()).unwrap_or("");
    state.db.add_network(&net.trunc().to_string(), label)?;
    state
        .db
        .audit(&user.username, "added site network", &net.to_string());
    Ok(back("/enrollment", "Network added."))
}

pub async fn remove_network(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let cidr = f.get("cidr").cloned().unwrap_or_default();
    state.db.remove_network(&cidr)?;
    state
        .db
        .audit(&user.username, "removed site network", &cidr);
    Ok(back("/enrollment", "Network removed."))
}

pub async fn unblock(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let serial = f.get("serial").cloned().unwrap_or_default();
    state.db.unblock(&serial)?;
    if let Some(d) = state.db.device_by_serial(&serial)? {
        if d.state == "rejected" {
            state.db.delete_device(d.id)?;
        }
    }
    state.db.audit(&user.username, "unblocked serial", &serial);
    Ok(back("/enrollment", "Unblocked. The Pi can enroll again."))
}

pub async fn universal_sd(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> PageResult {
    let st = state.clone();
    // A Pi on Wi-Fi only must start from a card that already has the display
    // image: the default image has no Wi-Fi.
    let version = match query.get("role").and_then(|r| DeviceRole::parse(r)) {
        Some(role) => {
            let images = Images::new(&state.data_dir);
            let found = images.active_for(&state.db, role).filter(|v| {
                images
                    .list()
                    .iter()
                    .any(|i| &i.version == v && i.manifest.runs(role.as_str()))
            });
            if found.is_none() {
                return Ok(back(
                    "/enrollment",
                    &format!("No {} boot image is installed yet.", role.label()),
                ));
            }
            found
        }
        None => None,
    };
    let built =
        match tokio::task::spawn_blocking(move || sdimage::build(&st, None, version.as_deref()))
            .await?
        {
            Ok(b) => b,
            Err(e) => {
                return Ok(back(
                    "/enrollment",
                    &format!("Could not build the SD image: {e:#}"),
                ))
            }
        };
    state.db.audit(
        &user.username,
        "built universal SD image",
        &built.image_version,
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", built.filename),
            ),
        ],
        built.gz,
    )
        .into_response())
}

pub async fn pi3_netboot_card(State(state): State<AppState>, Admin(user): Admin) -> PageResult {
    let st = state.clone();
    let built =
        match tokio::task::spawn_blocking(move || sdimage::build_pi3_netboot_card(&st)).await? {
            Ok(b) => b,
            Err(e) => {
                return Ok(back(
                    "/enrollment",
                    &format!("Could not build the network-boot card: {e:#}"),
                ))
            }
        };
    state.db.audit(
        &user.username,
        "built Pi 3B+ network-boot card",
        &built.image_version,
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", built.filename),
            ),
        ],
        built.gz,
    )
        .into_response())
}
