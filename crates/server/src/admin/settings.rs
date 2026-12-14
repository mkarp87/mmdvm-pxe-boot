//! Site settings, defaults template, users and the audit log.

use dmrboot_unifi as unifi;
use std::collections::HashMap;

use axum::extract::{Form, Query, State};
use axum::response::IntoResponse;
use maud::html;

use super::auth::{hash_password, verify_password, Admin};
use super::devices::command_label;
use super::form::{self, FormMap};
use super::layout::{age, local_date, shell};
use super::{back, nav, Msg, PageResult};
use crate::{alerts, AppState};

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let db = &state.db;
    let tftp = state
        .tftp_bind
        .map(|b| b.to_string())
        .unwrap_or_else(|| "disabled".into());
    let body = html! {
        div.crumb { "site-settings" }
        h1 { "Site settings" }
        form.card.pad method="post" action="/settings" {
            h2 { "This server" }
            div.fields {
                label.field.l {
                    span { "Public URL the Pis use to reach this server" }
                    input type="url" name="public_url" placeholder="http://203.0.113.10:8082" value=(state.public_url());
                }
                label.field.s { span { "TFTP block size (bytes)" } input type="number" name="tftp_blksize" min="512" max="1468" value=(db.setting_i64(crate::tftp::BLKSIZE_SETTING, crate::tftp::DEFAULT_BLKSIZE)); }
                label.field.s { span { "Restart a Pi this many seconds after a kernel panic (0 = stay on screen)" } input type="number" name="kernel_panic_secs" min="0" max="3600" value=(db.setting_i64("kernel_panic_secs", 10)); }
                label.field.s { span { "Maintenance page port on the Pi" } input type="number" name="maint_port" value=(db.setting_i64("maint_port", super::firmware::DEFAULT_MAINT_PORT)); }
            }
            p.muted.small style="margin:0" {
                "Use an address reachable from every site, such as this headend's tunnel address. It goes into each Pi's cmdline.txt and onto SD cards. "
                "HTTP listens on " span.mono { (state.http_bind) } ", TFTP on " span.mono { (tftp) } ". "
                "TFTP block size: 1024 is safe through WireGuard. Raise it up to 1468 only if the Pis are on the same local network as this server; it makes boots faster."
            }
            h2 style="margin-top:6px" { "Analog endpoint source (GitHub)" }
            div.fields {
                label.field.l { span { "GitHub token" } input type="password" name="endpoint_token" autocomplete="off" placeholder=(if db.setting_or("endpoint_token", "").is_empty() { "not set" } else { "set; leave empty to keep" }); }
            }
            p.muted.small style="margin:0" {
                "A token that can read the private analog-system-endpoint repository (a fine-grained token with read-only Contents access is enough). "
                "Builders use it to pull the program for analog endpoint images; a zip in the builder's endpoint folder is used first when there is one. The token is stored on this server and sent only to builders that claim a build."
            }
            label.check { input type="checkbox" name="clear_endpoint_token"; "Remove the stored GitHub token" }
            h2 style="margin-top:6px" { "Telegram alerts" }
            div.fields {
                label.field.l { span { "Bot token" } input type="password" name="telegram_token" autocomplete="off" placeholder=(if db.setting_or("telegram_token", "").is_empty() { "not set" } else { "set; leave empty to keep" }); }
                label.field { span { "Chat id" } input type="text" name="telegram_chat" value=(db.setting_or("telegram_chat", "")); }
            }
            label.check { input type="checkbox" name="alert_builds" checked[db.setting_bool("alert_builds", true)]; "Alert when a boot image build finishes or fails" }
            label.check { input type="checkbox" name="alert_reliability" checked[db.setting_bool("alert_reliability", true)]; "Alert on SD corruption, boot fallback, and repair outcomes (duplicates limited)" }
            label.check { input type="checkbox" name="alert_eeprom" checked[db.setting_bool("alert_eeprom", true)]; "Alert if a requested EEPROM profile does not match readback after reboot" }
            label.check { input type="checkbox" name="clear_telegram"; "Remove the stored bot token" }
            div.actions { button.btn.primary type="submit" { "Save" } }
        }
        form.card.pad method="post" action="/settings/telegram-test" {
            h2 { "Test" }
            div.actions { button.btn type="submit" { "Send a test Telegram message" } }
        }
        form.card.pad method="post" action="/settings/unifi" {
            h2 { "UniFi Protect (camera viewer)" }
            div.fields {
                label.field.l { span { "Console address" } input type="text" name="unifi_url" placeholder="192.168.1.1" value=(db.setting_or(unifi::URL_SETTING, "")); }
                label.field.l { span { "API key" } input type="password" name="unifi_key" autocomplete="new-password" placeholder=(if db.setting_or(unifi::KEY_SETTING, "").is_empty() { "not set" } else { "set; leave empty to keep" }); }
            }
            p.muted.small style="margin:0" { "Create the key on the UniFi console under Settings, Control Plane, Integrations. It is used to fill in a Unifi Camera Viewer's camera list, and stays on this server. The console's certificate is remembered on the first load; save here again if it changes." }
            label.check { input type="checkbox" name="clear_unifi"; "Remove the stored API key" }
            div.actions { button.btn.primary type="submit" { "Save UniFi settings" } }
        }
        (super::access_ui::site_cards(&state))
        form.card.pad method="post" action="/settings/clear-logs" onsubmit="return confirm('Delete the selected logs? This cannot be undone.')" {
            h2 { "Clear logs" }
            label.check { input type="checkbox" name="device_log" checked; "Pi program logs (device pages)" }
            label.check { input type="checkbox" name="boot_log"; "Boot log (network boot requests)" }
            label.check { input type="checkbox" name="heard"; "Last heard (call history)" }
            label.check { input type="checkbox" name="builds"; "Finished image build logs" }
            label.check { input type="checkbox" name="audit"; "Audit log" }
            div.fields {
                label.field.s {
                    span { "Older than (days, 0 = everything)" }
                    input type="number" name="days" min="0" max="3650" value="0";
                }
            }
            p.muted.small style="margin:0" { "Live status, settings and installed images are not touched. Clearing is itself recorded in the audit log." }
            div.actions { button.btn.danger type="submit" { "Clear selected logs" } }
        }
    };
    Ok(shell(
        "Site settings",
        &nav(&state, &user.username, "settings"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn save(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    let url = f
        .get("public_url")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .unwrap_or_default();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        return Ok(back(
            "/settings",
            "The public URL must start with http:// or https://",
        ));
    }
    db.set_setting("public_url", &url)?;
    if let Some(p) = f
        .get("maint_port")
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|p| *p >= 1024)
    {
        db.set_setting("maint_port", &p.to_string())?;
    }
    if let Some(b) = f
        .get("tftp_blksize")
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        db.set_setting(
            crate::tftp::BLKSIZE_SETTING,
            &b.clamp(512, 1468).to_string(),
        )?;
    }
    if let Some(n) = f
        .get("kernel_panic_secs")
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        db.set_setting("kernel_panic_secs", &n.clamp(0, 3600).to_string())?;
    }
    if f.contains_key("clear_endpoint_token") {
        db.set_setting("endpoint_token", "")?;
        write_endpoint_token_file(&state.data_dir, "");
    } else if let Some(t) = f
        .get("endpoint_token")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        db.set_setting("endpoint_token", t)?;
        write_endpoint_token_file(&state.data_dir, t);
    }
    if f.contains_key("clear_telegram") {
        db.set_setting("telegram_token", "")?;
    } else if let Some(t) = f
        .get("telegram_token")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        db.set_setting("telegram_token", t)?;
    }
    db.set_setting(
        "alert_builds",
        if f.contains_key("alert_builds") {
            "1"
        } else {
            "0"
        },
    )?;
    db.set_setting(
        "alert_reliability",
        if f.contains_key("alert_reliability") {
            "1"
        } else {
            "0"
        },
    )?;
    db.set_setting(
        "alert_eeprom",
        if f.contains_key("alert_eeprom") {
            "1"
        } else {
            "0"
        },
    )?;
    db.set_setting(
        "telegram_chat",
        f.get("telegram_chat").map(|s| s.trim()).unwrap_or(""),
    )?;
    db.audit(&user.username, "saved site settings", &url);
    Ok(back("/settings", "Saved."))
}

/// The local builder shares the data folder and reads the token from here.
fn write_endpoint_token_file(dir: &std::path::Path, token: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("endpoint-token");
    if token.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    if std::fs::write(&path, token).is_ok() {
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

pub async fn clear_logs(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let days = f
        .get("days")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0)
        .clamp(0, 3650);
    let on = |k: &str| f.contains_key(k);
    let (logs, heard, audit) =
        state
            .db
            .clear_logs(on("device_log"), on("heard"), on("audit"), days)?;
    let boots = if on("boot_log") {
        state.db.clear_boot_log(days)?
    } else {
        0
    };
    let builds = if on("builds") {
        let cutoff = if days == 0 {
            i64::MAX
        } else {
            crate::db::now() - days * 86_400
        };
        crate::builds::Builds::new(&state.data_dir).clear_finished(cutoff)
    } else {
        0
    };
    let when = if days == 0 {
        "all".to_string()
    } else {
        format!("older than {days} days")
    };
    let msg = format!(
        "Cleared ({when}): {logs} log lines, {boots} boot requests, {heard} calls, {builds} builds, {audit} audit entries."
    );
    state.db.audit(&user.username, "cleared logs", &msg);
    Ok(back("/settings", &msg))
}

pub async fn save_unifi(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let db = &state.db;
    let field = |k: &str| f.get(k).map(|s| s.trim()).unwrap_or("");
    let url = match field("unifi_url") {
        "" => String::new(),
        input => match unifi::base_url(input) {
            Ok(url) => url,
            Err(e) => return Ok(back("/settings", &format!("UniFi: {e}"))),
        },
    };
    // A stored key is only ever meant for the console it was entered with.
    let moved = url != db.setting_or(unifi::URL_SETTING, "");
    if !field("unifi_key").is_empty() {
        db.set_setting(unifi::KEY_SETTING, field("unifi_key"))?;
    } else if moved || f.contains_key("clear_unifi") {
        db.set_setting(unifi::KEY_SETTING, "")?;
    }
    db.set_setting(unifi::URL_SETTING, &url)?;
    db.set_setting(unifi::CERT_SETTING, "")?;
    db.audit(&user.username, "saved UniFi settings", &url);
    Ok(back("/settings", "Saved."))
}

pub async fn telegram_test(State(state): State<AppState>, Admin(user): Admin) -> PageResult {
    let token = state.db.setting_or("telegram_token", "");
    let chat = state.db.setting_or("telegram_chat", "");
    if token.is_empty() || chat.is_empty() {
        return Ok(back("/settings", "Set the bot token and chat id first."));
    }
    let res = tokio::task::spawn_blocking(move || {
        alerts::send(&token, &chat, "Endpoint Boot test message")
    })
    .await?;
    Ok(match res {
        Ok(()) => {
            state.db.audit(&user.username, "telegram test", "ok");
            back("/settings", "Test message sent.")
        }
        Err(e) => back("/settings", &format!("Telegram refused the message: {e}")),
    })
}

pub async fn template_page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let t = state.db.template();
    let profiles = state.db.all_profiles();
    let body = html! {
        div.crumb { "defaults-template" }
        div {
            h1 { "Defaults template" }
            p.sub { "New pending devices start with these settings. Hostname and static address are set per device." }
        }
        form method="post" action="/templates" style="display:flex;flex-direction:column;gap:18px" {
            (form::render(&t, &profiles, true, false))
            div.actions { button.btn.primary type="submit" { "Save defaults" } }
        }
    };
    Ok(shell(
        "Defaults template",
        &nav(&state, &user.username, "templates"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn template_save(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<FormMap>,
) -> PageResult {
    let existing = state.db.template();
    let (t, errors) = form::parse(&f, &existing, true);
    if !errors.is_empty() {
        return Ok(back("/templates", &errors.join(" ")));
    }
    state.db.set_template(&t)?;
    state
        .db
        .audit(&user.username, "saved defaults template", "");
    Ok(back(
        "/templates",
        "Saved. Applies to devices that enroll from now on.",
    ))
}

pub async fn users(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let users = state.db.users()?;
    let body = html! {
        div.crumb { "users" }
        h1 { "Users" }
        section.card {
            div.bar { h2 { "Admin accounts" } span.muted.small { "Every account has full access." } }
            div.scroll { table.t {
                tr { th { "Username" } th { "Created" } th {} }
                @for u in &users {
                    tr {
                        td.mono { (u.username) @if u.id == user.id { " " span.muted { "(you)" } } }
                        td.muted { (local_date(u.created_at)) }
                        td style="text-align:right" {
                            @if u.id != user.id {
                                form.inline method="post" action="/users/delete" { input type="hidden" name="id" value=(u.id); button.btn.danger type="submit" { "Delete" } }
                            }
                        }
                    }
                }
            } }
        }
        div.row {
            form.card.pad.half method="post" action="/users/add" {
                h2 { "Add a user" }
                label.field { span { "Username" } input type="text" name="username" required pattern="[A-Za-z0-9_.-]{2,32}"; }
                label.field { span { "Password (10+ characters)" } input type="password" name="password" required minlength="10" autocomplete="new-password"; }
                div.actions { button.btn.primary type="submit" { "Add user" } }
            }
            form.card.pad.half method="post" action="/users/password" {
                h2 { "Change your password" }
                label.field { span { "Current password" } input type="password" name="current" required autocomplete="current-password"; }
                label.field { span { "New password (10+ characters)" } input type="password" name="new" required minlength="10" autocomplete="new-password"; }
                div.actions { button.btn type="submit" { "Change password" } }
                p.muted.small style="margin:0" { "Signs out your other sessions." }
            }
        }
    };
    Ok(shell(
        "Users",
        &nav(&state, &user.username, "users"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn add_user(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let name = f
        .get("username")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let pw = f.get("password").cloned().unwrap_or_default();
    if name.len() < 2
        || name.len() > 32
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Ok(back(
            "/users",
            "Usernames are 2-32 letters, digits, dots, dashes or underscores.",
        ));
    }
    if pw.len() < 10 {
        return Ok(back("/users", "Passwords need at least 10 characters."));
    }
    if state.db.user_by_name(&name)?.is_some() {
        return Ok(back("/users", "That username exists."));
    }
    state.db.add_user(&name, &hash_password(&pw)?)?;
    state.db.audit(&user.username, "added user", &name);
    Ok(back("/users", "User added."))
}

pub async fn delete_user(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let id: i64 = f.get("id").and_then(|v| v.parse().ok()).unwrap_or(0);
    if id == user.id {
        return Ok(back("/users", "You cannot delete your own account."));
    }
    if state.db.user_count()? <= 1 {
        return Ok(back("/users", "Keep at least one user."));
    }
    state.db.delete_user(id)?;
    state
        .db
        .audit(&user.username, "deleted user", &id.to_string());
    Ok(back("/users", "User deleted."))
}

pub async fn change_password(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let cur = f.get("current").cloned().unwrap_or_default();
    let new = f.get("new").cloned().unwrap_or_default();
    if !verify_password(&cur, &user.pw_hash) {
        return Ok(back("/users", "Current password is wrong."));
    }
    if new.len() < 10 {
        return Ok(back("/users", "Passwords need at least 10 characters."));
    }
    state.db.set_password(user.id, &hash_password(&new)?)?;
    state.db.audit(&user.username, "changed password", "");
    Ok(back("/login", "Password changed. Sign in again."))
}

pub async fn audit(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let rows = state.db.audit_list(300)?;
    let cmds = state.db.commands(None, 50)?;
    let body = html! {
        div.crumb { "audit-log" }
        h1 { "Audit log" }
        section.card {
            div.bar { h2 { "Events" } span.muted.small { "Most recent 300" } }
            div.scroll { table.t {
                tr { th { "When" } th { "Who" } th { "What" } th { "Detail" } }
                @for r in &rows {
                    tr { td.muted.small { (local_date(r.at)) } td.mono { (r.actor) } td { (r.action) } td.wrap.small { (r.detail) } }
                }
            } }
        }
        section.card {
            div.bar { h2 { "Commands sent to devices" } }
            div.scroll { table.t {
                tr { th { "When" } th { "Device" } th { "Command" } th { "By" } th { "Result" } }
                @for c in &cmds {
                    tr {
                        td.muted.small { (age(c.created_at)) }
                        td.mono { (c.hostname) }
                        td { (command_label(&c.payload)) }
                        td.mono { (c.created_by) }
                        td.wrap.small { @match c.ok { Some(true) => "ok", Some(false) => "failed", None => "pending" } }
                    }
                }
            } }
        }
    };
    Ok(shell(
        "Audit log",
        &nav(&state, &user.username, "audit"),
        q.get(),
        body,
    )
    .into_response())
}
