//! Site settings cards and device panel for Pi logins, time and the callsign list.

use std::collections::HashMap;

use axum::extract::{Form, Multipart, Path, State};
use maud::{html, Markup};

use super::auth::Admin;
use super::layout::{age, local_date};
use super::{back, PageResult};
use crate::access::{self, DeviceMode, SiteLogin};
use crate::agent_api::ntp_servers;
use crate::db::Device;
use crate::{heard, radioid, AppState};

fn keys_text(keys: &[String]) -> String {
    keys.join("\n")
}

/// The three cards shown on Site settings.
pub fn site_cards(state: &AppState) -> Markup {
    let db = &state.db;
    let s = db.site_login();
    let rid = radioid::status(db);
    html! {
        form.card.pad #ssh method="post" action="/settings/ssh" {
            h2 { "Pi login (SSH and console)" }
            p.muted style="margin:0" {
                "One login for every Pi; each device can override it or switch it off on its page. "
                "The account has full admin rights on the Pi. Only a hash of the password is stored and sent."
            }
            label.check { input type="checkbox" name="ssh_enabled" checked[s.enabled]; "Enable SSH on the Pis (port 22)" }
            div.fields {
                label.field.s { span { "Username" } input type="text" name="ssh_user" value=(s.user) autocomplete="off"; }
                label.field {
                    span { "Password" }
                    input type="password" name="ssh_password" autocomplete="new-password"
                        placeholder=(if s.password_hash.is_empty() { "not set (keys only)" } else { "set; leave empty to keep" });
                }
            }
            label.check { input type="checkbox" name="clear_password"; "Remove the password (SSH keys only)" }
            label.field {
                span { "Authorized SSH public keys, one per line" }
                textarea name="ssh_keys" rows="4" placeholder="ssh-ed25519 AAAA... you@laptop" { (keys_text(&s.keys)) }
            }
            div.actions { button.btn.primary type="submit" { "Save login" } }
        }
        form.card.pad #time method="post" action="/settings/time" {
            h2 { "Time and history" }
            div.fields {
                label.field.l {
                    span { "NTP servers for the Pis (space separated; “gateway” = each Pi's gateway)" }
                    input type="text" name="ntp_servers" value=(ntp_servers(db).join(" "));
                }
                label.field.s {
                    span { "Keep last heard and logs (days)" }
                    input type="number" min="1" max="3650" name="history_days" value=(heard::retention_days(db));
                }
            }
            p.muted.small style="margin:0" {
                "A device's own NTP field overrides this list. Until NTP answers, a Pi with no clock sets it from this server on first contact."
            }
            div.actions { button.btn.primary type="submit" { "Save" } }
        }
        section.card.pad #radioid {
            h2 { "Callsign list (RadioID)" }
            p.small style="margin:0" {
                @if rid.count > 0 {
                    span.mono { (rid.count) } " IDs"
                    @if let Some(t) = rid.updated_at { ", updated " (age(t)) " (" (local_date(t)) ")" }
                } @else { span.muted { "Not loaded yet." } }
            }
            @if !rid.last_error.is_empty() { p.notice.warn { "Last update failed: " (rid.last_error) } }
            form method="post" action="/settings/radioid" style="display:flex;flex-direction:column;gap:14px" {
                label.field { span { "Download URL (CSV)" } input type="url" name="radioid_url" value=(rid.url); }
                label.check { input type="checkbox" name="radioid_auto" checked[rid.auto]; "Update automatically every week" }
                div.actions { button.btn type="submit" { "Save" } }
            }
            div.actions {
                form.inline method="post" action="/settings/radioid/update" { button.btn.primary type="submit" { "Update now" } }
                form.inline method="post" action="/settings/radioid/upload" enctype="multipart/form-data" {
                    span.actions {
                        input type="file" name="file" accept=".csv,text/csv" required;
                        button.btn type="submit" { "Upload CSV" }
                    }
                }
            }
            p.muted.small style="margin:0" { "Upload works without internet access: download user.csv from radioid.net on another computer." }
        }
    }
}

pub async fn save_site(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    let mut s = db.site_login();
    s.enabled = f.contains_key("ssh_enabled");
    let u = f.get("ssh_user").map(|v| v.trim()).unwrap_or("");
    if !access::valid_user(u) {
        return Ok(back(
            "/settings",
            "Username: lowercase letters, digits, - and _, starting with a letter; not root or a system name.",
        ));
    }
    s.user = u.to_string();
    if f.contains_key("clear_password") {
        s.password_hash.clear();
    } else if let Some(pw) = f.get("ssh_password").filter(|p| !p.is_empty()) {
        match access::hash_password(pw) {
            Ok(h) => s.password_hash = h,
            Err(e) => return Ok(back("/settings", &format!("{e}"))),
        }
    }
    match access::parse_keys(f.get("ssh_keys").map(String::as_str).unwrap_or("")) {
        Ok(k) => s.keys = k,
        Err(e) => return Ok(back("/settings", &format!("{e}"))),
    }
    if s.enabled && s.password_hash.is_empty() && s.keys.is_empty() {
        return Ok(back(
            "/settings",
            "Set a password or at least one SSH key before enabling SSH.",
        ));
    }
    db.save_site_login(&SiteLogin { ..s.clone() })?;
    db.audit(
        &user.username,
        "saved Pi login",
        &format!(
            "{} user {} ({} keys{})",
            if s.enabled { "enabled" } else { "disabled" },
            s.user,
            s.keys.len(),
            if s.password_hash.is_empty() {
                ""
            } else {
                ", password"
            }
        ),
    );
    Ok(back(
        "/settings",
        "Saved. Pis pick up the login on their next heartbeat.",
    ))
}

pub async fn save_time(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    let servers: Vec<&str> = f
        .get("ntp_servers")
        .map(|v| {
            v.split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if servers.iter().any(|s| {
        !s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':')
    }) {
        return Ok(back(
            "/settings",
            "NTP servers must be host names or addresses.",
        ));
    }
    db.set_setting("ntp_servers", &servers.join(" "))?;
    if let Some(d) = f
        .get("history_days")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|d| (1..=3650).contains(d))
    {
        db.set_setting("history_days", &d.to_string())?;
    }
    db.audit(
        &user.username,
        "saved time and history settings",
        &servers.join(" "),
    );
    Ok(back("/settings", "Saved."))
}

pub async fn save_radioid(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let url = f.get("radioid_url").map(|v| v.trim()).unwrap_or("");
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Ok(back(
            "/settings",
            "The RadioID URL must start with http:// or https://",
        ));
    }
    state.db.set_setting("radioid_url", url)?;
    state.db.set_setting(
        "radioid_auto",
        if f.contains_key("radioid_auto") {
            "1"
        } else {
            "0"
        },
    )?;
    state
        .db
        .audit(&user.username, "saved callsign list settings", url);
    Ok(back("/settings", "Saved."))
}

pub async fn update_radioid(State(state): State<AppState>, Admin(user): Admin) -> PageResult {
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || radioid::update(&db)).await?;
    Ok(match res {
        Ok(n) => {
            state
                .db
                .audit(&user.username, "updated callsign list", &n.to_string());
            back("/settings", &format!("Loaded {n} IDs."))
        }
        Err(e) => back("/settings", &format!("Update failed: {e:#}")),
    })
}

pub async fn upload_radioid(
    State(state): State<AppState>,
    Admin(user): Admin,
    mut mp: Multipart,
) -> PageResult {
    let mut data = None;
    while let Some(field) = mp.next_field().await? {
        if field.name() == Some("file") {
            data = Some(field.bytes().await?);
        }
    }
    let Some(data) = data else {
        return Ok(back("/settings", "Choose a CSV file."));
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || radioid::import_csv(&db, &data[..])).await?;
    Ok(match res {
        Ok(n) => {
            state
                .db
                .audit(&user.username, "uploaded callsign list", &n.to_string());
            back("/settings", &format!("Loaded {n} IDs."))
        }
        Err(e) => back("/settings", &format!("That file didn't load: {e:#}")),
    })
}

/// SSH panel on an approved device's page.
pub fn device_panel(state: &AppState, d: &Device) -> Markup {
    let Ok(l) = state.db.device_login(d.id) else {
        return html! {};
    };
    let site = state.db.site_login();
    let effective = state.db.effective_login(d.id).ok().flatten();
    let host_line = access::host_public_line(&l.host_key).unwrap_or_default();
    let fp = access::host_fingerprint(&l.host_key).unwrap_or_default();
    let addr = if d.config.network.is_static() {
        d.config.network.address.clone()
    } else {
        d.last_ip.clone()
    };
    html! {
        section.card.pad {
            h2 { "Login (SSH and console)" }
            p.small style="margin:0" {
                @match &effective {
                    Some(e) => { span.badge.ok { "On" } " user " span.mono { (e.user) }
                        @if !addr.is_empty() { " · " span.mono { "ssh " (e.user) "@" (addr) } } },
                    None => { span.badge { "Off" } }
                }
            }
            form method="post" action={"/devices/" (d.id) "/ssh"} style="display:flex;flex-direction:column;gap:12px" {
                label.check { input type="radio" name="mode" value="site" checked[l.mode == DeviceMode::Site];
                    "Use the site login" @if !site.enabled { span.muted.small { " (SSH is off in Site settings)" } } }
                label.check { input type="radio" name="mode" value="custom" checked[l.mode == DeviceMode::Custom]; "Custom login for this Pi" }
                label.check { input type="radio" name="mode" value="off" checked[l.mode == DeviceMode::Off]; "SSH off on this Pi" }
                details open[l.mode == DeviceMode::Custom] {
                    summary { "Custom login" }
                    div style="display:flex;flex-direction:column;gap:12px;margin-top:12px" {
                        label.field { span { "Username" } input type="text" name="user" value=(l.user) autocomplete="off"; }
                        label.field { span { "Password" } input type="password" name="password" autocomplete="new-password"
                            placeholder=(if l.password_hash.is_empty() { "not set" } else { "set; leave empty to keep" }); }
                        label.check { input type="checkbox" name="clear_password"; "Remove the password" }
                        label.field { span { "SSH public keys" } textarea name="keys" rows="3" { (keys_text(&l.keys)) } }
                    }
                }
                div.actions { button.btn type="submit" { "Save login" } }
            }
            details {
                summary { "Host key" }
                div.small style="display:flex;flex-direction:column;gap:8px;margin-top:10px" {
                    div { span.muted { "fingerprint " } span.mono { (fp) } }
                    div.lbl { "known_hosts line" }
                    pre.code { (if addr.is_empty() { d.config.hostname.clone() } else { addr }) " " (host_line) }
                    p.muted style="margin:0" { "Kept on this server, so it stays the same across reboots." }
                }
            }
        }
    }
}

pub async fn save_device(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    let Some(d) = db.device(id)? else {
        return Ok(back("/devices", "No such device."));
    };
    let here = format!("/devices/{id}");
    let mut l = db.device_login(id)?;
    l.mode = DeviceMode::parse(f.get("mode").map(String::as_str).unwrap_or("site"));
    if l.mode == DeviceMode::Custom {
        let u = f.get("user").map(|v| v.trim()).unwrap_or("");
        if !access::valid_user(u) {
            return Ok(back(&here, "Username: lowercase letters, digits, - and _, starting with a letter; not root or a system name."));
        }
        l.user = u.to_string();
        if f.contains_key("clear_password") {
            l.password_hash.clear();
        } else if let Some(pw) = f.get("password").filter(|p| !p.is_empty()) {
            match access::hash_password(pw) {
                Ok(h) => l.password_hash = h,
                Err(e) => return Ok(back(&here, &format!("{e}"))),
            }
        }
        match access::parse_keys(f.get("keys").map(String::as_str).unwrap_or("")) {
            Ok(k) => l.keys = k,
            Err(e) => return Ok(back(&here, &format!("{e}"))),
        }
        if l.password_hash.is_empty() && l.keys.is_empty() {
            return Ok(back(
                &here,
                "Set a password or at least one SSH key for the custom login.",
            ));
        }
    }
    db.save_device_login(id, &l)?;
    db.audit(
        &user.username,
        "saved device login",
        &format!("{}: {}", d.config.hostname, l.mode.as_str()),
    );
    Ok(back(
        &here,
        "Saved. The Pi picks it up on its next heartbeat.",
    ))
}
