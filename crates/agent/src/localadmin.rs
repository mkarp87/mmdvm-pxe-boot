//! `http://<pi>/admin`: the Pi's own admin page. Works on every role, with no
//! boot server in the way for signing in. Off until a password is set for it.
//!
//! It starts SD card updates, the same ones the boot server's buttons start.
//! The update itself still downloads the image from the boot server.

use std::io::Read;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use dmrboot_core::{camwall, DeviceRole};
use tiny_http::{Header, Request, Response};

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
            "{msg}<div class=\"card pad\"><h2>SD card</h2>{server}\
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
        let _ = req.as_reader().take(4096).read_to_string(&mut body);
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
