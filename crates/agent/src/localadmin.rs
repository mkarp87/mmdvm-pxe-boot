//! `http://<pi>/admin`: the Pi's own admin page. Works on every role, with no
//! boot server in the way for signing in. Off until a password is set for it.
//!
//! It starts SD card updates, the same ones the boot server's buttons start.
//! The update itself still downloads the image from the boot server.

use std::io::Read;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use dmrboot_core::{camwall, DeviceRole, MeshcoreConfig};
use tiny_http::{Header, Request, Response};

use crate::meshsetup;
use crate::state::Shared;
use crate::web::{cookie, esc, form_value, html, random_token, redirect, STYLE};

static SESSION: Mutex<String> = Mutex::new(String::new());
/// Held through a failed sign-in, so guesses cannot run side by side.
static GUESS: Mutex<()> = Mutex::new(());

/// The password hash for this page; empty = the page is off. A camera viewer
/// with no password of its own uses its camera page password.
fn password(shared: &Shared) -> String {
    let g = shared.lock();
    let Some(c) = g.config.as_ref() else {
        return String::new();
    };
    if !c.admin_password.is_empty() {
        c.admin_password.clone()
    } else if c.role == DeviceRole::CameraWall {
        c.camwall.page_password.clone()
    } else {
        String::new()
    }
}

fn page(host: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{host} · admin</title><style>{STYLE}</style></head><body><main>\
<div class=\"brand\">LOCAL ADMIN</div><h1>{host}</h1>{body}<p><a href=\"/\">Status page</a></p></main></body></html>",
        host = esc(host),
    )
}

fn login(host: &str, msg: &str) -> String {
    page(
        host,
        &format!(
            "<div class=\"card pad\"><h2>Sign in</h2>{msg}<form method=\"post\" action=\"/admin/login\">\
<input type=\"password\" name=\"password\" autofocus> <button>Sign in</button></form></div>"
        ),
    )
}

fn note(class: &str, text: &str) -> String {
    format!("<p class=\"b {class}\">{}</p>", esc(text))
}

/// The MeshCore display's settings, editable here.
fn mesh_section(c: &MeshcoreConfig, local: bool) -> String {
    let option = |value: &str, label: &str, now: &str| {
        let selected = if value == now { " selected" } else { "" };
        format!("<option value=\"{value}\"{selected}>{label}</option>")
    };
    let sizes = format!(
        "{}{}{}",
        option("normal", "Normal", &c.text_size),
        option("small", "Small", &c.text_size),
        option("smaller", "Smaller", &c.text_size)
    );
    let windows: String = [
        (15, "15 minutes"),
        (30, "30 minutes"),
        (60, "1 hour"),
        (120, "2 hours"),
        (240, "4 hours"),
        (480, "8 hours"),
    ]
    .iter()
    .map(|(m, label)| option(&m.to_string(), label, &c.activity_minutes.to_string()))
    .collect();
    let checked = |on: bool| if on { " checked" } else { "" };
    let where_from = if local {
        "These settings are kept on this Pi's SD card and are used instead of the boot server's."
    } else {
        "These are the boot server's settings. Saving here keeps your own on this Pi's SD card, and they are used instead of the boot server's from then on."
    };
    let reset = if local {
        "<form method=\"post\" action=\"/admin/mesh/forget\" onsubmit=\"return confirm('Go back to the boot server settings?')\">\
<button>Use the boot server's settings again</button></form>"
    } else {
        ""
    };
    format!(
        "<div class=\"card pad\"><h2>MeshCore display</h2><p class=\"muted\">{where_from}</p>\
<form method=\"post\" action=\"/admin/mesh\" style=\"display:flex;flex-direction:column;gap:10px\">\
<label>RemoteTerm address<br><input name=\"url\" value=\"{url}\" placeholder=\"https://192.0.2.10:8000\" required style=\"width:100%;max-width:420px\"></label>\
<label>RemoteTerm user (if it has a login)<br><input name=\"username\" value=\"{user}\" autocomplete=\"off\"></label>\
<label>RemoteTerm password<br><input type=\"password\" name=\"password\" autocomplete=\"new-password\" placeholder=\"{pw}\"></label>\
<label>Certificate fingerprint (leave empty: read from the address)<br><input name=\"fingerprint\" value=\"{fp}\" autocomplete=\"off\" style=\"width:100%;max-width:420px\"></label>\
<label><input type=\"checkbox\" name=\"insecure\" value=\"1\"{insecure}> Skip certificate checking (not recommended)</label>\
<label>Time zone (America/Chicago; empty = RemoteTerm's)<br><input name=\"timezone\" value=\"{tz}\"></label>\
<label><input type=\"checkbox\" name=\"direct\" value=\"1\"{direct}> Show direct messages</label>\
<label>Message text size <select name=\"size\">{sizes}</select></label>\
<label>Channel counts on the left cover the last <select name=\"window\">{windows}</select></label>\
<div><button>Save settings</button></div></form>{reset}</div>",
        url = esc(&c.url),
        user = esc(&c.username),
        pw = if c.password.is_empty() { "not set" } else { "set; leave empty to keep" },
        fp = esc(&c.fingerprint),
        insecure = checked(c.insecure),
        tz = esc(&c.timezone),
        direct = checked(c.show_direct),
    )
}

/// Reads the form, checks it, and saves it on the card.
fn save_mesh(shared: &Shared, body: &str) -> Result<String, String> {
    let server = shared
        .lock()
        .config
        .as_ref()
        .map(|c| c.meshcore.clone())
        .unwrap_or_default();
    let old = meshsetup::effective(&server);
    let mut m = old.clone();
    m.url = form_value(body, "url")
        .trim()
        .trim_end_matches('/')
        .to_string();
    dmrboot_core::meshcore::parse_url(&m.url)?;
    m.username = form_value(body, "username").trim().to_string();
    let typed = form_value(body, "password");
    if m.username.is_empty() {
        m.password.clear();
    } else if !typed.is_empty() {
        m.password = typed;
    }
    m.insecure = form_value(body, "insecure") == "1";
    m.timezone = form_value(body, "timezone").trim().to_string();
    m.show_direct = form_value(body, "direct") == "1";
    m.text_size = match form_value(body, "size").as_str() {
        s @ ("small" | "smaller") => s.to_string(),
        _ => "normal".to_string(),
    };
    m.activity_minutes = match form_value(body, "window").parse::<u32>() {
        Ok(v) if [15, 30, 60, 120, 240, 480].contains(&v) => v,
        _ => 15,
    };
    let mut note = String::new();
    let typed_fp = form_value(body, "fingerprint").trim().to_string();
    // A certificate belongs to the address it was read from.
    m.fingerprint = if m.url != old.url && typed_fp == old.fingerprint {
        String::new()
    } else {
        typed_fp
    };
    if !m.fingerprint.is_empty()
        && dmrboot_core::meshcore::parse_fingerprint(&m.fingerprint).is_none()
    {
        return Err("the fingerprint must be 64 hexadecimal digits".into());
    }
    if m.fingerprint.is_empty() && m.url.starts_with("https://") && !m.insecure {
        match dmrboot_unifi::read_fingerprint(&m.url) {
            Ok(fp) => m.fingerprint = fp,
            Err(e) => {
                note = format!(
                    " Could not read RemoteTerm's certificate ({e}); this works only if the certificate is publicly trusted."
                );
            }
        }
    }
    meshsetup::save(Some(m))?;
    shared.lock().generation += 1;
    shared.agent_log("local admin page: MeshCore display settings saved on the SD card");
    Ok(format!(
        "Saved on this Pi's SD card. The display restarts with them.{note}"
    ))
}

fn admin(shared: &Shared, msg: &str) -> String {
    let g = shared.lock();
    let host = g
        .config
        .as_ref()
        .map(|c| c.hostname.clone())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(crate::sys::hostname);
    let lines: Vec<&String> = g.log.iter().filter(|l| l.contains("SD card")).collect();
    let sd: String = lines[lines.len().saturating_sub(12)..]
        .iter()
        .map(|l| esc(l) + "\n")
        .collect();
    let server = if g.server_url.is_empty() {
        "<p class=\"b warn\">This Pi has no boot server address, so it cannot fetch an image to write. \
It can still show its status and, on a camera viewer, choose cameras.</p>"
            .to_string()
    } else {
        format!(
            "<p class=\"muted\">Boot server: <span class=\"mono\">{}</span>. The update downloads the image from it, so it must be reachable.</p>",
            esc(&g.server_url)
        )
    };
    let mesh = match g.config.as_ref() {
        Some(c) if c.role == DeviceRole::MeshcoreDisplay => {
            mesh_section(&meshsetup::effective(&c.meshcore), meshsetup::is_local())
        }
        _ => String::new(),
    };
    let cameras = if g
        .config
        .as_ref()
        .is_some_and(|c| c.role == DeviceRole::CameraWall)
    {
        "<div class=\"card pad\"><h2>Cameras</h2><p><a href=\"/cameras\">Choose the cameras on this network</a></p></div>"
    } else {
        ""
    };
    page(
        &host,
        &format!(
            "{msg}{mesh}<div class=\"card pad\"><h2>SD card</h2>{server}\
<p class=\"muted\">The card must already be in the Pi. An update writes the newest image and settings to the card's spare slot; the whole rebuild also re-creates the card's layout. A Pi 3B+ only tries a new image when you press Update.</p>\
<div style=\"display:flex;gap:10px;flex-wrap:wrap\">\
<form method=\"post\" action=\"/admin/sd\"><input type=\"hidden\" name=\"full\" value=\"0\"><button>Update the SD card now</button></form>\
<form method=\"post\" action=\"/admin/sd\" onsubmit=\"return confirm('Rebuild the whole SD card? Settings kept on the card, such as a camera choice, are restored afterwards.')\"><input type=\"hidden\" name=\"full\" value=\"1\"><button>Rebuild the whole SD card</button></form>\
<form method=\"post\" action=\"/admin/scan\"><button>Scan for the SD card</button></form></div></div>\
{cameras}\
<div class=\"card pad\"><h2>SD card log</h2><p class=\"muted small\">Reload this page to see new lines.</p><pre>{sd}</pre></div>\
<form method=\"post\" action=\"/admin/logout\"><button>Sign out</button></form>"
        ),
    )
}

fn answer(shared: &Shared, req: &mut Request) -> Response<std::io::Cursor<Vec<u8>>> {
    let stored = password(shared);
    let host = {
        let g = shared.lock();
        g.config
            .as_ref()
            .map(|c| c.hostname.clone())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(crate::sys::hostname)
    };
    if stored.is_empty() {
        return html(&page(
            &host,
            "<div class=\"card pad\"><h2>This page is off</h2><p>Set a local page password for this Pi on its device page in the boot server's admin UI.</p></div>",
        ));
    }
    let post = req.method() == &tiny_http::Method::Post;
    let url = req.url().to_string();
    let mut body = String::new();
    if post {
        let _ = req.as_reader().take(16 * 1024).read_to_string(&mut body);
    }

    if post && url == "/admin/login" {
        let _one = GUESS.lock().unwrap_or_else(|e| e.into_inner());
        if !camwall::password_matches(&stored, &form_value(&body, "password")) {
            thread::sleep(Duration::from_secs(3));
            return html(&login(&host, &note("err", "Wrong password.")));
        }
        let token = random_token();
        *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        shared.agent_log("local admin page: signed in");
        return redirect("/admin").with_header(
            Header::from_bytes(
                "Set-Cookie",
                format!("adm={token}; Path=/admin; HttpOnly; SameSite=Strict"),
            )
            .unwrap_or_else(|_| unreachable!()),
        );
    }
    let session = SESSION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if session.is_empty() || cookie(req, "adm").as_deref() != Some(session.as_str()) {
        return html(&login(&host, ""));
    }

    let msg = match (post, url.as_str()) {
        (false, "/admin") => String::new(),
        (true, "/admin/sd") => {
            let full = form_value(&body, "full") == "1";
            if shared.lock().server_url.is_empty() {
                note(
                    "err",
                    "No boot server address on this Pi; there is no image to write.",
                )
            } else {
                // Same request the boot server's button makes (id 0: nobody waits for an answer).
                shared.lock().sd_request = Some((0, full));
                shared.agent_log(format!(
                    "SD card: {} requested from the local admin page",
                    if full { "whole rebuild" } else { "update" }
                ));
                note(
                    "ok",
                    "SD card update requested. It starts now; reload this page to follow it in the log.",
                )
            }
        }
        (true, "/admin/mesh") => match save_mesh(shared, &body) {
            Ok(text) => note("ok", &text),
            Err(e) => note("err", &e),
        },
        (true, "/admin/mesh/forget") => match meshsetup::save(None) {
            Ok(()) => {
                shared.lock().generation += 1;
                note("ok", "Back to the boot server's settings.")
            }
            Err(e) => note("err", &e),
        },
        (true, "/admin/scan") => {
            shared.lock().sd_scan_request = Some(0);
            note(
                "ok",
                "Scanning for the SD card; the result is in the log in a few seconds.",
            )
        }
        (true, "/admin/logout") => {
            SESSION.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return redirect("/admin");
        }
        _ => return Response::from_string("not found").with_status_code(404),
    };
    html(&admin(shared, &msg))
}

pub fn serve(shared: Shared, mut req: Request) {
    thread::spawn(move || {
        let resp = answer(&shared, &mut req);
        let _ = req.respond(resp);
    });
}
