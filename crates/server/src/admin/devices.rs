//! Devices list and the device editor (approve, edit, commands, SD image).

use std::collections::HashMap;

use axum::extract::{Form, Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use dmrboot_core::boot::{cmdline_txt, config_txt, BootParams};
use dmrboot_core::ini::{
    dmr_gateway_ini, dstar_gateway_ini, mmdvm_ini, nxdn_gateway_ini, p25_gateway_ini,
};
use dmrboot_core::validate::{check, has_errors, Level};
use dmrboot_core::wire::{BootSource, CommandKind, ConfigSource, LinkState, SdState};
use dmrboot_core::{DeviceRole, Mode, PiModel};
use maud::{html, Markup};

use super::auth::Admin;
use super::form::{self, FormMap};
use super::layout::{age, badge, link_badge, local_date, shell};
use super::{back, nav, Msg, PageResult};
use crate::db::Device;
use crate::images::Images;
use crate::remote_cert;
use crate::{sdimage, AppState};

fn mode_link(d: &Device, mode: Mode) -> LinkState {
    if !d.config.mode_enabled(mode) {
        return LinkState::Disabled;
    }
    if !d.online() {
        return LinkState::Down;
    }
    d.status
        .as_ref()
        .and_then(|s| s.modes.iter().find(|m| m.mode == mode))
        .map(|m| m.link)
        .unwrap_or(LinkState::Starting)
}

fn boot_badge(d: &Device) -> Markup {
    match d.status.as_ref().map(|s| s.hello.boot_source) {
        Some(BootSource::Sd) => badge("info plain", "SD fallback"),
        Some(BootSource::Network) => html! { span { "Network" } },
        _ => html! { span.muted { "unknown" } },
    }
}

/// What is in the Pi's SD slot, for the device list.
fn sd_badge(d: &Device) -> Markup {
    let Some(sd) = d.status.as_ref().map(|s| &s.sd) else {
        return html! { span.muted { "?" } };
    };
    let running = d
        .status
        .as_ref()
        .map(|s| s.hello.image_version.as_str())
        .unwrap_or("");
    match sd.state {
        SdState::None => html! { span.muted { "none" } },
        SdState::Blank => badge("warn plain", "Blank"),
        SdState::Other => html! { span.muted { "Other" } },
        SdState::Writing => badge(
            "info plain",
            &format!("Writing {}%", sd.progress_pct.unwrap_or(0)),
        ),
        SdState::Failed => badge("err plain", "Write failed"),
        SdState::Trying => badge("info plain", "Trying new image"),
        SdState::Managed => match &sd.card {
            Some(c) if c.layout < dmrboot_core::sdcard::LAYOUT_SLOTS => {
                badge("warn plain", "Old layout")
            }
            Some(c) if c.trial.is_some() => badge("info plain", "Trying new image"),
            Some(c)
                if c.serial == d.serial
                    && c.revision == d.revision
                    && c.image_version == running =>
            {
                badge("ok plain", "Current")
            }
            Some(_) | None => badge("warn plain", "Older"),
        },
    }
}

/// `want` is the image the device should run (its pin or its type's active image).
fn image_cell(d: &Device, want: Option<&str>) -> Markup {
    let v = d
        .status
        .as_ref()
        .map(|s| s.hello.image_version.clone())
        .unwrap_or_default();
    let want = want.unwrap_or("");
    html! {
        span.mono { (if v.is_empty() { "?" } else { &v }) }
        @if !v.is_empty() && !want.is_empty() && v != want {
            " " span style="color:var(--warn)" { "reboot to " (want) }
        }
    }
}

/// The order and headings of the device list.
const ROLE_SECTIONS: [(DeviceRole, &str); 6] = [
    (DeviceRole::Mmdvm, "MMDVM hotspots and repeaters"),
    (DeviceRole::AnalogEndpoint, "Analog repeater endpoints"),
    (DeviceRole::MeshcoreDisplay, "MeshCore message displays"),
    (DeviceRole::CameraWall, "Unifi Camera Viewers"),
    (DeviceRole::Adsb, "ADS-B receivers"),
    (DeviceRole::FlightAware, "FlightAware PiAware"),
];

/// What a camera viewer shows, as far as the server knows.
fn camera_summary(c: &dmrboot_core::camwall::CameraWallConfig) -> String {
    if !c.custom_yaml.trim().is_empty() {
        return "own viewpie.yaml".into();
    }
    let listed = c
        .cameras
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .count();
    match listed {
        0 if !c.page_password.is_empty() => "picked on the Pi".into(),
        0 => "none set".into(),
        n => format!("{n} listed"),
    }
}

/// One role's approved devices, with only the columns that mean something for it.
fn role_section(
    state: &AppState,
    images: &Images,
    role: DeviceRole,
    title: &str,
    members: &[&&Device],
) -> Markup {
    let active = images.active_for(&state.db, role);
    let radio = role == DeviceRole::Mmdvm;
    html! {
        section.card {
            div.bar {
                h2 { (title) " " span.muted.small { (members.len()) } }
                span.muted.small.mono { "image " (active.as_deref().unwrap_or("none")) " active" }
            }
            div.scroll { table.t {
                tr {
                    th { "Hostname" }
                    @if radio { th { "Callsign" } }
                    th { "Model" } th { "Address" }
                    @if radio {
                        th { "DMR" } th { "P25" } th { "D-STAR" } th { "NXDN" }
                    } @else {
                        th { "Status" }
                        @if role == DeviceRole::MeshcoreDisplay { th { "RemoteTerm" } }
                        @if role == DeviceRole::CameraWall { th { "Cameras" } }
                    }
                    th { "Booted from" } th { "SD card" } th { "Image" } th { "Last seen" }
                }
                @for d in members {
                    tr {
                        td { a.mono href={"/devices/" (d.id)} style="font-weight:600;text-decoration:none" { (d.config.hostname) } }
                        @if radio { td.mono { (d.config.general.callsign) } }
                        td { (PiModel::parse(&d.model).label()) }
                        td.mono { (local_link(&device_host(d))) }
                        @if radio {
                            @for mode in [Mode::Dmr, Mode::P25, Mode::DStar, Mode::Nxdn] {
                                td { (link_badge(mode_link(d, mode))) }
                            }
                        } @else {
                            td { @if d.online() { (badge("ok", "Online")) } @else { (badge("err", "Offline")) } }
                            @if role == DeviceRole::MeshcoreDisplay {
                                td.mono { @if d.config.meshcore.url.is_empty() { span.muted { "not set" } } @else { (d.config.meshcore.url) } }
                            }
                            @if role == DeviceRole::CameraWall { td { (camera_summary(&d.config.camwall)) } }
                        }
                        td { @match crate::bootlog::stage(state, d) { Some(s) => (badge(s.class(), &s.label())), None => (boot_badge(d)) } }
                        td { (sd_badge(d)) }
                        td { (image_cell(d, images.for_device(&state.db, d).as_deref())) }
                        td style={"color:" (if d.online() { "var(--muted)" } else { "var(--err)" })} { (age(d.last_seen)) }
                    }
                }
            } }
        }
    }
}

pub async fn list(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let devices = state.db.devices()?;
    let images = Images::new(&state.data_dir);
    let pending: Vec<_> = devices.iter().filter(|d| d.is_pending()).collect();
    let approved: Vec<_> = devices.iter().filter(|d| d.is_approved()).collect();
    let rejected: Vec<_> = devices.iter().filter(|d| d.state == "rejected").collect();
    let from_sd = approved
        .iter()
        .filter(|d| {
            d.online()
                && d.status
                    .as_ref()
                    .is_some_and(|s| s.hello.boot_source == BootSource::Sd)
        })
        .count();
    let offline = approved.iter().filter(|d| !d.online()).count();

    let body = html! {
        div.head {
            div {
                h1 { "Devices" }
                p.sub { (approved.len()) " approved · " (pending.len()) " waiting for approval" }
            }
            div.actions {
                a.btn href="/sd/universal" { "Download universal SD image" }
            }
        }
        div.tiles {
            div.tile { div.k { "APPROVED" } div.v { (approved.len()) } }
            div.tile { div.k { "PENDING" } div.v style="color:var(--warn)" { (pending.len()) } }
            div.tile { div.k { "RUNNING FROM SD" } div.v style="color:var(--info)" { (from_sd) } }
            div.tile { div.k { "OFFLINE" } div.v style="color:var(--err)" { (offline) } }
        }

        section.card {
            div.bar {
                h2 { "Waiting for approval" }
                span.muted.small { "Match the fingerprint to the code shown on the Pi's status page before approving." }
            }
            @if pending.is_empty() {
                p.pad.muted style="margin:0" { "No devices waiting. Boot a Pi from the network or the universal SD card and it appears here." }
            } @else {
                div.scroll { table.t {
                    tr { th { "Fingerprint" } th { "Model" } th { "Serial" } th { "MAC" } th { "Seen from" } th { "First seen" } th { "Last seen" } th {} }
                    @for d in &pending {
                        tr {
                            td.fp { (d.fingerprint) }
                            td { (PiModel::parse(&d.model).label()) }
                            td.mono { (d.serial) }
                            td.mono { (d.mac) }
                            td.mono { (d.last_ip) }
                            td.muted { (age(d.first_seen)) }
                            td.muted { (age(d.last_seen)) }
                            td style="text-align:right" { a.btn.primary href={"/devices/" (d.id)} { "Review & approve" } }
                        }
                    }
                } }
            }
        }

        @if approved.is_empty() {
            section.card {
                div.bar { h2 { "Approved devices" } }
                p.pad.muted style="margin:0" { "None yet." }
            }
        }
        @for (role, title) in ROLE_SECTIONS {
            @let members: Vec<&&Device> = approved.iter().filter(|d| d.config.role == role).collect();
            @if !members.is_empty() {
                (role_section(&state, &images, role, title, &members))
            }
        }

        @if !rejected.is_empty() {
            section.card {
                div.bar { h2 { "Rejected" } span.muted.small { "Rejected serials are blocked from enrolling again." } }
                div.scroll { table.t {
                    tr { th { "Serial" } th { "Fingerprint" } th { "Last seen" } th {} }
                    @for d in &rejected {
                        tr {
                            td.mono { (d.serial) } td.mono { (d.fingerprint) } td.muted { (age(d.last_seen)) }
                            td style="text-align:right" {
                                form.inline method="post" action={"/devices/" (d.id) "/delete"} { button.btn.danger type="submit" { "Delete" } }
                            }
                        }
                    }
                } }
            }
        }
        script { (maud::PreEscaped("setTimeout(()=>{if(!document.querySelector('input:focus,select:focus'))location.reload()},15000)")) }
    };
    Ok(shell(
        "Devices",
        &nav(&state, &user.username, "devices"),
        q.get(),
        body,
    )
    .into_response())
}

fn other_hostnames(state: &AppState, id: i64) -> Vec<String> {
    state
        .db
        .devices()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.id != id && d.state != "rejected")
        .map(|d| d.config.hostname)
        .collect()
}

pub async fn show(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Query(q): Query<Msg>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    Ok(render_device(&state, &user.username, &d, &d.config, &[], q.get()).into_response())
}

fn render_device(
    state: &AppState,
    user: &str,
    d: &Device,
    cfg: &dmrboot_core::DeviceConfig,
    form_errors: &[String],
    flash: Option<&str>,
) -> Markup {
    let profiles = state.db.all_profiles();
    let checks = check(cfg, &other_hostnames(state, d.id));
    let images = Images::new(&state.data_dir);
    let image_list = images.list();
    let groups = state.db.groups().unwrap_or_default();
    let group = d
        .group_id
        .and_then(|g| groups.iter().find(|x| x.id == g))
        .cloned();
    let group_image = images.group_image(&state.db, d);
    // Without its own pin the device boots its group's image, else the
    // active image for its role.
    let active = group_image
        .clone()
        .or_else(|| images.active_for(&state.db, cfg.role));
    // The image this device would boot, and whether it can run the role.
    let boots = d.image_pin.clone().or_else(|| active.clone());
    let wrong_image = boots
        .as_ref()
        .and_then(|v| image_list.iter().find(|i| &i.version == v))
        .is_some_and(|i| !i.manifest.runs(cfg.role.as_str()));
    let server_url = state.public_url();
    // The same boot files the Pi is served (light stage, U-Boot).
    crate::vfs::apply_panic_delay(state);
    let (light, uboot_http) =
        crate::vfs::netboot_flags(state, boots.as_deref(), &server_url, &d.serial);
    let params = BootParams {
        serial: &d.serial,
        server_url: &server_url,
        source: BootSource::Network,
        light,
        uboot: uboot_http.is_some(),
    };
    let pending = d.is_pending();
    let approved_others: Vec<Device> = if pending {
        state
            .db
            .devices()
            .unwrap_or_default()
            .into_iter()
            .filter(|x| x.is_approved())
            .collect()
    } else {
        Vec::new()
    };
    let title = if pending {
        "Approve new device".to_string()
    } else {
        cfg.hostname.clone()
    };
    let mut masked = cfg.clone();
    if !masked.dmr.master_password.is_empty() {
        masked.dmr.master_password = "********".into();
    }
    if !masked.meshcore.password.is_empty() {
        masked.meshcore.password = "********".into();
    }
    if !masked.network.wifi_psk.is_empty() {
        masked.network.wifi_psk = "********".into();
    }
    let sd_stale = d.sd_built_revision.is_some_and(|r| r != d.revision);

    let body = html! {
        div.crumb { a href="/devices" style="text-decoration:none" { "devices" } " / " (d.fingerprint) @if pending { " (pending)" } }
        div.head {
            div {
                h1 { (title) }
                p.sub {
                    (PiModel::parse(&d.model).label()) " · serial " span.mono { (d.serial) } " · MAC " span.mono { (d.mac) }
                    " · last seen " (age(d.last_seen)) " from " span.mono { (d.last_ip) }
                }
                @if let Some(s) = crate::bootlog::stage(state, d) {
                    p style="margin:4px 0 0" { (badge(s.class(), &s.label())) " " a.small href={"/bootlog?q=" (d.serial)} { "boot log" } }
                }
            }
            @match d.state.as_str() {
                "pending" => (badge("warn plain", "Pending approval")),
                "approved" => (badge(if d.online() { "ok" } else { "err" }, if d.online() { "Online" } else { "Offline" })),
                _ => (badge("err plain", "Rejected")),
            }
        }
        @for e in form_errors { p.notice.err { (e) } }
        @if wrong_image {
            p.notice.warn { "The boot image " span.mono { (boots.as_deref().unwrap_or("")) } " has no " (cfg.role.label()) " programs. Build an image of that type, or pin this device to one, under Boot image below." }
        }

        details.card.pad data-roles="mmdvm" hidden[cfg.role != DeviceRole::Mmdvm] {
            summary { strong { "Import a Pi-Star backup" } }
            form method="post" enctype="multipart/form-data" action={"/devices/" (d.id) "/import-pistar"} style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;margin-top:10px" {
                input type="file" name="file" accept=".zip" required;
                button.btn type="submit" { "Read backup" }
            }
            p.muted.small style="margin:8px 0 0" { "The zip from Pi-Star's Configuration → Backup/Restore. Callsign, IDs, frequencies, modem, DMR, P25 and screen settings fill the form below; nothing is saved until you press Save. Wi-Fi and other files in the zip are not read or kept." }
        }
        div.row {
            div.grow {
                form #devform method="post" action={"/devices/" (d.id)} style="display:flex;flex-direction:column;gap:18px" {
                    section.card.pad {
                        h2.step { "Confirm it is the right Pi" }
                        div.row style="align-items:center" {
                            div.fp.big { (d.fingerprint) }
                            p.muted style="margin:0;flex:1 1 280px" { "The Pi's status page shows a fingerprint code made from its serial number. It must match this one." }
                        }
                        @if pending {
                            label.check { input type="checkbox" name="fingerprint_ok"; "I matched the fingerprint to the code on the Pi" }
                        }
                    }
                    (form::render(cfg, &profiles, false, true))
                    // A master password read from a Pi-Star backup rides along until Save.
                    @if !cfg.dmr.master_password.is_empty() && cfg.dmr.master_password != d.config.dmr.master_password {
                        input type="hidden" name="dmr_password_import" value=(cfg.dmr.master_password);
                    }
                    section.card.pad {
                        h2.step { "Boot image and SD fallback" }
                        div.fields {
                            label.field {
                                span { "Group" }
                                select name="group_id" {
                                    option value="" selected[d.group_id.is_none()] { "No group" }
                                    @for g in &groups {
                                        option value=(g.id) selected[d.group_id == Some(g.id)] { (g.name) @if let Some(v) = &g.image { " (" (v) ")" } }
                                    }
                                }
                            }
                            label.field {
                                span { "Boot image" }
                                select name="image_pin" {
                                    option value="" selected[d.image_pin.is_none()] {
                                        @if let (Some(g), Some(v)) = (&group, &group_image) { "Group " (g.name) " (" (v) ")" }
                                        @else { "Active for its role (" (active.as_deref().unwrap_or("none")) ")" }
                                    }
                                    @for i in &image_list {
                                        option value=(i.version) selected[d.image_pin.as_deref() == Some(i.version.as_str())] { "Pin to " (i.version) }
                                    }
                                }
                            }
                        }
                        p.muted.small style="margin:0" { "A pin here overrides the group. Groups are set up on the Groups page." }
                        div data-roles="mmdvm analog_endpoint meshcore_display camera_wall" hidden[cfg.role.has_map()] {
                            label.check { input type="checkbox" name="sd_password" checked[d.sd_include_password]; "Include this device's passwords on its SD image" }
                            p.muted.small style="margin:0" { "Off by default. With it on, the Pi can log in to its server during a cold boot even if this boot server is down. A lost card exposes the passwords." }
                        }
                    }
                    div.actions {
                        @if pending {
                            button.btn.primary type="submit" name="action" value="approve" { "Approve and release config" }
                            button.btn type="submit" name="action" value="save" { "Save, keep pending" }
                        } @else {
                            button.btn.primary type="submit" name="action" value="save" { "Save" }
                        }
                        a.btn.link href="/devices" { "Cancel" }
                    }
                }
                @if d.is_approved() {
                    section.card data-roles="mmdvm" hidden[cfg.role != DeviceRole::Mmdvm] {
                        div.bar {
                            h2 { "Last heard (RF)" }
                            div.actions {
                                a.btn.link href={"/heard?device=" (d.id)} { "All calls" }
                                a.btn.link href={"/devices/" (d.id) "/logs"} { "Open log" }
                            }
                        }
                        (super::heard::table(&state.db.last_heard(Some(d.id), 15).unwrap_or_default(), false, &format!("/devices/{}/heard", d.id)))
                    }
                }
                @if pending {
                    section.card.pad {
                        h2 { "Replace a failed Pi" }
                        p.muted style="margin:0" { "Moves an approved device's settings and hostname onto this new Pi, approves it and removes the old entry." }
                        form.actions method="post" action={"/devices/" (d.id) "/replace"} {
                            select name="old_id" style="max-width:320px" {
                                @for o in &approved_others { option value=(o.id) { (o.config.hostname) " (" (o.serial) ")" } }
                            }
                            label.check { input type="checkbox" name="fingerprint_ok" required; "Fingerprint matched" }
                            button.btn type="submit" disabled[approved_others.is_empty()] { "Replace" }
                        }
                    }
                }
                section.card.pad {
                    h2 { "Remove" }
                    div.actions {
                        @if d.state != "rejected" {
                            form.inline method="post" action={"/devices/" (d.id) "/reject"} {
                                button.btn.danger type="submit" { "Reject and block this serial" }
                            }
                        }
                        form.inline method="post" action={"/devices/" (d.id) "/delete"} {
                            button.btn.danger type="submit" { "Delete entry" }
                        }
                    }
                    p.muted.small style="margin:0" { "Deleting a device that still boots makes it enroll again as pending." }
                }
            }

            aside.aside {
                section.card.pad {
                    h2 { "Checks" }
                    // The checks are for the role on this page as loaded.
                    p.muted.small style="margin:0" data-roles=(other_roles(cfg.role)) hidden { "Save to run the checks for this role." }
                    div.checks data-roles=(cfg.role.as_str()) style="display:flex;flex-direction:column;gap:10px" {
                        @for c in &checks {
                            div {
                                @match c.level {
                                    Level::Ok => span.badge.ok.plain { "OK" },
                                    Level::Warn => span.badge.warn.plain { "CHECK" },
                                    Level::Error => span.badge.err.plain { "FIX" },
                                }
                                span { (c.message) }
                            }
                        }
                    }
                }
                @if d.is_approved() { (status_panel(d)) (commands_panel(state, d)) (super::access_ui::device_panel(state, d)) }
                (super::eeprom::device_panel(state, d))
                section.card.pad {
                    h2 { "SD card for this Pi" }
                    @if d.is_approved() {
                        (sd_card_panel(d))
                        form.actions method="post" action={"/devices/" (d.id) "/sd-mode"} {
                            select name="sd_mode" aria-label="SD card writing" style="max-width:260px" {
                                option value="auto" selected[d.sd_mode != "never"] { "Pi keeps its card up to date" }
                                option value="never" selected[d.sd_mode == "never"] { "Never write this Pi's card" }
                            }
                            button.btn type="submit" { "Save" }
                        }
                        form.actions method="post" action={"/devices/" (d.id) "/command"} {
                            button.btn type="submit" name="kind" value="scan_sd" { "Scan for SD card" }
                            button.btn type="submit" name="kind" value="write_sd" disabled[d.sd_mode == "never"] { "Update SD card now" }
                            button.btn type="submit" name="kind" value="write_sd_full" disabled[d.sd_mode == "never"] { "Rewrite whole card" }
                        }
                        div.lbl style="margin-top:6px" { "Choose a slot for the image this Pi is running" }
                        form.actions method="post" action={"/devices/" (d.id) "/command"} {
                            button.btn type="submit" name="kind" value="write_slot_a" disabled[d.sd_mode == "never"] { "Write to slot A" }
                            button.btn type="submit" name="kind" value="write_slot_b" disabled[d.sd_mode == "never"] { "Write to slot B" }
                            button.btn type="submit" name="kind" value="main_slot_a" disabled[d.sd_mode == "never"] { "Write to A and make it main" }
                            button.btn type="submit" name="kind" value="main_slot_b" disabled[d.sd_mode == "never"] { "Write to B and make it main" }
                        }
                        p.muted.small style="margin:0" { "Copies the image this Pi is running now into the slot you pick, so the card holds a backup. The slot the Pi booted from is never overwritten." }
                        p.muted.small style="margin:0" { "Update skips the waits. On a Pi running from its card it tries this Pi's image from the spare slot and falls back if it fails. Rewrite whole card also refreshes the boot firmware and initializes both local slots. Only a blank or DMRBOOT card is ever written." }
                        div.lbl style="margin-top:6px" { "Or burn one yourself" }
                        @if let Some(at) = d.sd_built_at {
                            p.small style="margin:0" {
                                "Last downloaded " (local_date(at)) " with image " span.mono { (d.sd_built_image.as_deref().unwrap_or("?")) } " "
                                @if sd_stale { (badge("warn plain", "Stale: config changed")) } @else { (badge("ok plain", "Current")) }
                            }
                        }
                        a.btn href={"/devices/" (d.id) "/sd"} { "Build and download SD image" }
                    } @else {
                        p.muted style="margin:0" { "Available after approval. Until then use the universal card." }
                    }
                }
                section.card.pad {
                    h2 { "Generated for this Pi" }
                    div.lbl { "cmdline.txt" }
                    pre.code { (cmdline_txt(Some(cfg), &params)) }
                    div.lbl { "config.txt" }
                    pre.code { (config_txt(Some(cfg), &params)) }
                    div data-roles="mmdvm" hidden[cfg.role != DeviceRole::Mmdvm] {
                    details {
                        summary { "MMDVM-Host.ini" }
                        pre.code { (mmdvm_ini(&masked)) }
                    }
                    @if cfg.dmr.enabled {
                        details { summary { "DMRGateway.ini" } pre.code { (dmr_gateway_ini(&masked)) } }
                    }
                    @if cfg.p25.enabled {
                        details { summary { "P25Gateway.ini" } pre.code { (p25_gateway_ini(cfg)) } }
                        @if cfg.dstar.enabled { details { summary { "DStarGateway.ini" } pre.code { (dstar_gateway_ini(&cfg.without_secrets())) } } }
                        @if cfg.nxdn.enabled { details { summary { "NXDNGateway.ini" } pre.code { (nxdn_gateway_ini(cfg)) } } }
                    }
                    }
                }
            }
        }
    };
    shell(&title, &nav(state, user, "devices"), flash, body)
}

fn other_roles(role: DeviceRole) -> String {
    DeviceRole::ALL
        .iter()
        .filter(|r| **r != role)
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The address to reach the Pi on: the one it reports, else the one it was
/// last seen from.
fn device_host(d: &Device) -> String {
    d.status
        .as_ref()
        .map(|s| s.address.trim().to_string())
        .filter(|a| !a.is_empty() && a != "none")
        .unwrap_or_else(|| d.last_ip.clone())
}

/// `http://192.0.2.9/` (an IPv6 address gets its brackets).
fn local_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]/")
    } else {
        format!("http://{host}/")
    }
}

/// An address that opens the Pi's own status page in a new tab.
fn local_link(host: &str) -> Markup {
    html! {
        @if host.is_empty() {
            span.muted { "none" }
        } @else {
            a href=(local_url(host)) target="_blank" rel="noopener" title="Open this Pi's own page" { (host) }
        }
    }
}

fn status_panel(d: &Device) -> Markup {
    let Some(s) = &d.status else {
        return html! { section.card.pad { h2 { "Live status" } p.muted style="margin:0" { "No heartbeat yet." } } };
    };
    let h = &s.health;
    html! {
        section.card.pad {
            h2 { "Live status" }
            div.small.mono style="display:flex;flex-direction:column;gap:6px" {
                div { span.muted { "hostname " } (s.hostname) " · " (local_link(&device_host(d))) }
                @if d.config.role.has_map() {
                    @let host = if s.address.is_empty() { d.last_ip.as_str() } else { s.address.as_str() };
                    div {
                        span.muted { "map " }
                        a href=(format!("http://{host}:{}/", dmrboot_core::roles::MAP_PORT)) target="_blank" rel="noopener" { "open the aircraft map" }
                    }
                }
                @if d.config.role == dmrboot_core::DeviceRole::FlightAware {
                    div {
                        span.muted { "feeder ID " }
                        @if d.config.flightaware.feeder_id.is_empty() { "not assigned yet" } @else {
                            (d.config.flightaware.feeder_id) " · "
                            a href="https://www.flightaware.com/adsb/piaware/claim" target="_blank" rel="noopener" { "claim on FlightAware" }
                        }
                    }
                }
                div { span.muted { "image " } (s.hello.image_version) " · boot " (s.hello.boot_source.label())
                    @if let Some(slot) = s.hello.boot_slot { " slot " (slot.to_ascii_uppercase()) } }
                div { span.muted { "config " } (match s.config_source { ConfigSource::Server => "server", ConfigSource::SdCard => "SD card", ConfigSource::None => "none" }) " rev " (s.config_revision)
                    @if s.config_revision != d.revision { " " span style="color:var(--warn)" { "(server has rev " (d.revision) ")" } } }
                div { span.muted { "uptime " } (h.uptime_secs / 3600) " h " ((h.uptime_secs % 3600) / 60) " min" }
                @if let Some(t) = h.cpu_temp_c { div { span.muted { "cpu " } (format!("{t:.1}")) " °C" } }
                @if let Some(t) = h.throttled { @if t != 0 { div style="color:var(--warn)" { "throttled flags 0x" (format!("{t:x}")) " (undervoltage or heat)" } } }
                div { span.muted { "memory " } (h.mem_available_kb / 1024) " / " (h.mem_total_kb / 1024) " MB free" }
                div { span.muted { "clock " }
                    @if h.time_source.is_empty() { "unknown" }
                    @else if h.time_source == "unset" { span style="color:var(--warn)" { "not set" } }
                    @else { (h.time_source) } }
                @if !s.modem_uart.is_empty() { div { span.muted { "modem UART " } (s.modem_uart) } }
                @if !s.modem_info.is_empty() { div { span.muted { "modem " } (s.modem_info) } }
                @if s.maintenance_open { div style="color:var(--ok)" { "maintenance page open" } }
            }
            div.actions {
                @for m in s.modes.iter().filter(|_| d.config.role == DeviceRole::Mmdvm) { span { (m.mode.label()) " " } (link_badge(if d.online() { m.link } else { LinkState::Down })) }
            }
            a.btn href={"/devices/" (d.id) "/logs"} { "Open live log" }
        }
    }
}

/// What the Pi reports about the card in its slot.
fn sd_card_panel(d: &Device) -> Markup {
    let Some(s) = &d.status else {
        return html! { p.muted style="margin:0" { "No heartbeat yet." } };
    };
    let sd = &s.sd;
    let gb = sd.size_bytes as f64 / 1e9;
    html! {
        div.small.mono style="display:flex;flex-direction:column;gap:6px" {
            div { span.muted { "slot " } (sd.state.label())
                @if sd.size_bytes > 0 { " · " (format!("{gb:.1}")) " GB" } }
            @if let Some(c) = &sd.card {
                div { span.muted { "card " } "settings rev " (c.revision)
                    @if c.serial.is_empty() { " · universal" }
                    @else if c.serial != d.serial { " · " span style="color:var(--warn)" { "from Pi " (c.serial) } }
                    @if c.password_included { " · password on card" } }
                @if c.layout >= dmrboot_core::sdcard::LAYOUT_SLOTS {
                    @for slot in ['a', 'b'] {
                        div {
                            span.muted { "slot " (slot.to_ascii_uppercase()) " " }
                            @let img = c.slot_image(slot);
                            @if img.is_empty() { span.muted { "empty" } } @else { (img) }
                            @if c.main_slot() == slot { " " (badge("ok plain", "main")) }
                            @if c.trial.as_ref().is_some_and(|t| t.slot.starts_with(slot)) { " " (badge("info plain", "trying")) }
                            @if sd.booted_slot.starts_with(slot) { " " span.muted { "(running)" } }
                        }
                    }
                    @if !c.failed.is_empty() {
                        div style="color:var(--warn)" { "rolled back: " (c.failed.join(", ")) }
                    }
                } @else {
                    div { span.muted { "image " } (c.image_version) " " (badge("warn plain", "single-image card")) }
                }
                div { span.muted { "written " } (local_date(c.built_at)) }
            }
            @if let Some(p) = sd.progress_pct { @if sd.state == SdState::Writing || sd.state == SdState::Trying { div { span.muted { "progress " } (p) "%" } } }
            @if !sd.reliability.is_empty() { div { (sd.reliability) } }
            @if !sd.message.is_empty() { div style={"color:" (if sd.state == SdState::Failed { "var(--err)" } else { "var(--muted)" })} { (sd.message) } }
        }
    }
}

fn commands_panel(state: &AppState, d: &Device) -> Markup {
    let recent = state.db.commands(Some(d.id), 5).unwrap_or_default();
    html! {
        section.card.pad {
            h2 { "Actions" }
            form.actions method="post" action={"/devices/" (d.id) "/command"} {
                button.btn type="submit" name="kind" value="restart_modes" { "Restart modes" }
                button.btn type="submit" name="kind" value="detect_modem" hidden[d.config.role != DeviceRole::Mmdvm] { "Detect modem" }
                button.btn.danger type="submit" name="kind" value="reboot" { "Reboot Pi" }
            }
            p.muted.small style="margin:0" { "Delivered through the Pi's outbound watch connection, or on its next heartbeat. Flashing is on the Modem firmware page." }
            @for c in &recent {
                div.small {
                    span.mono { (command_label(&c.payload)) } " · " span.muted { (age(c.created_at)) } " · "
                    @match (c.done_at, c.ok) {
                        (Some(_), Some(true)) => (badge("ok plain", "done")),
                        (Some(_), _) => (badge("err plain", "failed")),
                        (None, _) if c.delivered_at.is_some() => (badge("warn plain", "running")),
                        _ => (badge("plain", "queued")),
                    }
                    @if let Some(o) = &c.output { @if !o.is_empty() { details { summary { "output" } pre.code { (o) } } } }
                }
            }
        }
    }
}

pub fn command_label(k: &CommandKind) -> String {
    match k {
        CommandKind::RestartModes => "restart modes".into(),
        CommandKind::Reboot => "reboot".into(),
        CommandKind::DetectModem => "detect modem".into(),
        CommandKind::Flash {
            firmware_name,
            profile,
            ..
        } => format!("flash {firmware_name} ({profile})"),
        CommandKind::StageEeprom { .. } => "stage EEPROM update on the SD card".into(),
        CommandKind::OpenMaintenance { .. } => "open maintenance page".into(),
        CommandKind::CloseMaintenance => "close maintenance page".into(),
        CommandKind::WriteSdCard { full: false } => "update SD card".into(),
        CommandKind::WriteSdCard { full: true } => "rewrite whole SD card".into(),
        CommandKind::ScanSdCard => "scan for SD card".into(),
        CommandKind::WriteSdSlot { slot, make_main } => format!(
            "write the running image to SD slot {}{}",
            slot.to_ascii_uppercase(),
            if *make_main { " and make it main" } else { "" }
        ),
    }
}

pub async fn save(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<FormMap>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    let (mut cfg, errors) = form::parse(&f, &d.config, false);
    let action = f.get("action").map(String::as_str).unwrap_or("save");
    let image_pin = f.get("image_pin").filter(|v| !v.is_empty()).cloned();
    let sd_pw = f.contains_key("sd_password");

    if !errors.is_empty() {
        return Ok(render_device(&state, &user.username, &d, &cfg, &errors, None).into_response());
    }
    let checks = check(&cfg, &other_hostnames(&state, id));
    let mut problems: Vec<String> = Vec::new();
    if (action == "approve" || d.is_approved()) && has_errors(&checks) {
        problems.push("Fix the items marked FIX before saving an approved device.".into());
    }
    if action == "approve" && !f.contains_key("fingerprint_ok") {
        problems.push("Tick the box confirming the fingerprint matches the Pi.".into());
    }
    if !problems.is_empty() {
        return Ok(
            render_device(&state, &user.username, &d, &cfg, &problems, None).into_response(),
        );
    }

    if f.get("unifi_load").is_some_and(|v| v == "1") {
        let quality = f.get("unifi_quality").cloned().unwrap_or_default();
        let page = match load_unifi(&state, quality).await? {
            Ok(loaded) => {
                cfg.camwall.cameras = dmrboot_unifi::merge(&cfg.camwall.cameras, &loaded.cameras);
                state.db.audit(
                    &user.username,
                    "loaded UniFi cameras",
                    &format!("{} ({}), not saved yet", d.config.hostname, d.serial),
                );
                let msg = format!(
                    "Loaded {} cameras from UniFi. NOT SAVED YET: check the list and press Save. {}",
                    loaded.cameras.len(),
                    loaded.notes.join(". ")
                );
                render_device(&state, &user.username, &d, &cfg, &[], Some(&msg))
            }
            Err(e) => {
                let problem = format!("UniFi: {e}");
                render_device(&state, &user.username, &d, &cfg, &[problem], None)
            }
        };
        return Ok(page.into_response());
    }

    let mut cert_note = String::new();
    if cfg.role == DeviceRole::MeshcoreDisplay
        && remote_cert::wanted(&cfg.meshcore, &d.config.meshcore)
    {
        let url = cfg.meshcore.url.clone();
        match tokio::task::spawn_blocking(move || remote_cert::read(&url)).await? {
            Ok(found) => {
                cert_note = match &found {
                    Some(f) => format!(" Read and trusted RemoteTerm's certificate ({f})."),
                    None => " RemoteTerm's certificate is publicly trusted.".into(),
                };
                cfg.meshcore.fingerprint = found.unwrap_or_default();
            }
            Err(e) => {
                // An old address's fingerprint must not be kept for a new one.
                if cfg.meshcore.url != d.config.meshcore.url {
                    cfg.meshcore.fingerprint.clear();
                }
                cert_note = format!(
                    " Could not read RemoteTerm's certificate ({e}); check the address and save again."
                );
            }
        }
    }

    state
        .db
        .save_config(id, &cfg, image_pin.as_deref(), sd_pw)?;
    let group_id = f
        .get("group_id")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|g| state.db.group(*g).is_some());
    if f.contains_key("group_id") && group_id != d.group_id {
        state.db.set_device_group(id, group_id)?;
    }
    let msg = if action == "approve" && d.is_pending() {
        state.db.set_state(id, "approved")?;
        state.db.audit(
            &user.username,
            "approved device",
            &format!("{} ({}) as {}", d.serial, d.fingerprint, cfg.hostname),
        );
        "Approved. The Pi picks up its settings on its next poll (within about 20 seconds)."
    } else {
        state.db.audit(
            &user.username,
            "saved device",
            &format!("{} ({})", cfg.hostname, d.serial),
        );
        if d.is_approved() {
            "Saved. The Pi reloads its settings through its watch connection or next heartbeat."
        } else {
            "Saved. Still pending."
        }
    };
    Ok(back(
        &format!("/devices/{id}"),
        &format!("{msg}{cert_note}"),
    ))
}

/// Files read from a Pi-Star backup; everything else in the zip is ignored.
const PISTAR_FILES: [&str; 4] = ["mmdvmhost", "dmrgateway", "p25gateway", "hostname"];

fn read_pistar_zip(data: &[u8]) -> Result<HashMap<String, String>, String> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|_| "that file is not a zip".to_string())?;
    let mut out = HashMap::new();
    for i in 0..zip.len() {
        let Ok(mut f) = zip.by_index(i) else { continue };
        let Ok(name) = f.name().map(|n| n.to_string()) else {
            continue;
        };
        if name.starts_with("__MACOSX") || !f.is_file() {
            continue;
        }
        let base = name.rsplit('/').next().unwrap_or("").to_string();
        if !PISTAR_FILES.contains(&base.as_str()) || f.size() > 1_000_000 {
            continue;
        }
        let mut s = String::new();
        if f.by_ref().take(1_000_000).read_to_string(&mut s).is_ok() {
            out.insert(base, s);
        }
    }
    Ok(out)
}

pub async fn import_pistar(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    mut mp: axum::extract::Multipart,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    let mut data = None;
    while let Some(field) = mp.next_field().await? {
        if field.name() == Some("file") {
            data = Some(field.bytes().await?);
            break;
        }
    }
    let Some(data) = data else {
        return Ok(back(&format!("/devices/{id}"), "No file received."));
    };
    let imported =
        read_pistar_zip(&data).and_then(|files| dmrboot_core::pistar::import(&files, &d.config));
    match imported {
        Err(e) => Ok(back(
            &format!("/devices/{id}"),
            &format!("Import failed: {e}"),
        )),
        Ok(r) => {
            state.db.audit(
                &user.username,
                "read Pi-Star backup",
                &format!("{} ({}), not saved yet", d.config.hostname, d.serial),
            );
            let msg = format!(
                "Read the Pi-Star backup: {}. NOT SAVED YET: check the form and press Save. {}",
                r.taken.join("; "),
                r.notes.join(" ")
            );
            Ok(
                render_device(&state, &user.username, &d, &r.config, &[], Some(&msg))
                    .into_response(),
            )
        }
    }
}

/// The camera list from the UniFi console named in the site settings.
async fn load_unifi(
    state: &AppState,
    quality: String,
) -> anyhow::Result<Result<dmrboot_unifi::Loaded, String>> {
    use dmrboot_unifi as unifi;
    let url = state.db.setting_or(unifi::URL_SETTING, "");
    let key = state.db.setting_or(unifi::KEY_SETTING, "");
    if url.is_empty() || key.is_empty() {
        return Ok(Err(
            "set the console address and API key under Site settings first".into(),
        ));
    }
    let mut fingerprint = state.db.setting_or(unifi::CERT_SETTING, "");
    if fingerprint.is_empty() {
        let address = url.clone();
        match tokio::task::spawn_blocking(move || crate::remote_cert::read(&address)).await? {
            Ok(found) => fingerprint = found.unwrap_or_else(|| unifi::PUBLIC_CERT.into()),
            Err(e) => return Ok(Err(e)),
        }
        state.db.set_setting(unifi::CERT_SETTING, &fingerprint)?;
    }
    Ok(
        tokio::task::spawn_blocking(move || unifi::load(&url, &key, &fingerprint, &quality))
            .await?,
    )
}

pub async fn reject(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    state.db.set_state(id, "rejected")?;
    state.db.block(&d.serial)?;
    state.db.audit(
        &user.username,
        "rejected device",
        &format!("{} ({})", d.serial, d.fingerprint),
    );
    Ok(back("/devices", "Rejected and blocked."))
}

pub async fn delete(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    state.db.delete_device(id)?;
    state.db.audit(
        &user.username,
        "deleted device",
        &format!("{} ({})", d.config.hostname, d.serial),
    );
    Ok(back("/devices", "Deleted."))
}

pub async fn command(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    if !d.is_approved() {
        return Ok(back(&format!("/devices/{id}"), "Approve the device first."));
    }
    let kind = match f.get("kind").map(String::as_str) {
        Some("restart_modes") => CommandKind::RestartModes,
        Some("detect_modem") => CommandKind::DetectModem,
        Some("reboot") => CommandKind::Reboot,
        Some("write_sd" | "write_sd_full") if d.sd_mode == "never" => {
            return Ok(back(
                &format!("/devices/{id}"),
                "SD card writing is off for this Pi.",
            ))
        }
        Some(k @ ("write_slot_a" | "write_slot_b" | "main_slot_a" | "main_slot_b"))
            if d.sd_mode == "never" =>
        {
            let _ = k;
            return Ok(back(
                &format!("/devices/{id}"),
                "SD card writing is off for this Pi.",
            ));
        }
        Some(k @ ("write_slot_a" | "write_slot_b" | "main_slot_a" | "main_slot_b")) => {
            CommandKind::WriteSdSlot {
                slot: k[k.len() - 1..].to_string(),
                make_main: k.starts_with("main_"),
            }
        }
        Some("write_sd") => CommandKind::WriteSdCard { full: false },
        Some("write_sd_full") => CommandKind::WriteSdCard { full: true },
        Some("scan_sd") => CommandKind::ScanSdCard,
        _ => return Ok(back(&format!("/devices/{id}"), "Unknown action.")),
    };
    state.db.queue_command(id, &kind, &user.username)?;
    state.db.audit(
        &user.username,
        "queued command",
        &format!("{}: {}", d.config.hostname, command_label(&kind)),
    );
    Ok(back(
        &format!("/devices/{id}"),
        "Queued. Delivered through the watch connection or next heartbeat.",
    ))
}

pub async fn save_sd_mode(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    let mode = match f.get("sd_mode").map(String::as_str) {
        Some("never") => "never",
        _ => "auto",
    };
    state.db.set_sd_mode(id, mode)?;
    state.db.audit(
        &user.username,
        "set SD card writing",
        &format!("{}: {mode}", d.config.hostname),
    );
    Ok(back(&format!("/devices/{id}"), "Saved."))
}

pub async fn replace(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(new) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    let Some(old) = f
        .get("old_id")
        .and_then(|v| v.parse().ok())
        .and_then(|oid| state.db.device(oid).ok().flatten())
    else {
        return Ok(back(
            &format!("/devices/{id}"),
            "Pick the device to replace.",
        ));
    };
    if !new.is_pending() || !old.is_approved() || !f.contains_key("fingerprint_ok") {
        return Ok(back(
            &format!("/devices/{id}"),
            "Only a pending Pi can replace an approved one, after the fingerprint is confirmed.",
        ));
    }
    state.db.delete_device(old.id)?;
    state.db.save_config(
        id,
        &old.config,
        old.image_pin.as_deref(),
        old.sd_include_password,
    )?;
    state.db.set_sd_mode(id, &old.sd_mode)?;
    state.db.set_state(id, "approved")?;
    state.db.audit(
        &user.username,
        "replaced device",
        &format!(
            "{} moved from {} to {} ({})",
            old.config.hostname, old.serial, new.serial, new.fingerprint
        ),
    );
    Ok(back(
        &format!("/devices/{id}"),
        "Replaced. The new Pi now has the old device's settings.",
    ))
}

pub async fn sd_image(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
) -> PageResult {
    let Some(d) = state.db.device(id)? else {
        return Ok(back("/devices", "No such device"));
    };
    if !d.is_approved() {
        return Ok(back(&format!("/devices/{id}"), "Approve the device first."));
    }
    let st = state.clone();
    let dev = d.clone();
    let built =
        match tokio::task::spawn_blocking(move || sdimage::build(&st, Some(&dev), None)).await? {
            Ok(b) => b,
            Err(e) => {
                return Ok(back(
                    &format!("/devices/{id}"),
                    &format!("Could not build the SD image: {e:#}"),
                ))
            }
        };
    state
        .db
        .set_sd_built(id, d.revision, &built.image_version)?;
    state.db.audit(
        &user.username,
        "built device SD image",
        &format!(
            "{} image {} password {}",
            d.config.hostname,
            built.image_version,
            if d.sd_include_password {
                "included"
            } else {
                "not included"
            }
        ),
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

#[cfg(test)]
mod pistar_zip_tests {
    use super::{local_url, read_pistar_zip};
    use std::io::Write;

    #[test]
    fn local_urls() {
        assert_eq!(local_url("192.0.2.9"), "http://192.0.2.9/");
        assert_eq!(local_url("2001:db8::1"), "http://[2001:db8::1]/");
        assert_eq!(local_url("[2001:db8::1]"), "http://[2001:db8::1]/");
    }

    #[test]
    fn only_radio_files_are_read() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            for (n, t) in [
                ("Pi-Star_Config_x/mmdvmhost", "[General]\nCallsign=N0CALL\n"),
                ("Pi-Star_Config_x/wpa_supplicant.conf", "psk=secret"),
                ("__MACOSX/Pi-Star_Config_x/._mmdvmhost", "junk"),
            ] {
                z.start_file(n, o).unwrap();
                z.write_all(t.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let files = read_pistar_zip(buf.get_ref()).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files["mmdvmhost"].contains("N0CALL"));
        assert!(read_pistar_zip(b"not a zip").is_err());
    }
}
