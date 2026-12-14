//! `http://<pi>/cameras`: choose the cameras from the UniFi console on the
//! Pi's own network. Off until the boot server sets a password for it.

use std::io::Read;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use dmrboot_core::{camwall, DeviceRole};
use tiny_http::{Header, Request, Response};

use crate::camsetup::{self, Setup};
use crate::state::Shared;
use crate::web::{cookie, esc, form_value, html, random_token, redirect, STYLE};

static SESSION: Mutex<String> = Mutex::new(String::new());
/// Held through a failed sign-in, so guesses cannot run side by side.
static GUESS: Mutex<()> = Mutex::new(());

/// The password hash, when this Pi is a camera viewer.
fn password(shared: &Shared) -> Option<String> {
    let g = shared.lock();
    let c = g.config.as_ref()?;
    (c.role == DeviceRole::CameraWall).then(|| c.camwall.page_password.clone())
}

fn page(body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Cameras</title><style>{STYLE}input[type=checkbox]{{min-height:0;vertical-align:middle}}select{{min-height:44px;border-radius:6px;border:1px solid #2F3E54;background:#0B0F14;color:var(--text);padding:0 8px}}</style></head><body><main>\
<div class=\"brand\">UNIFI CAMERA VIEWER</div>{body}<p><a href=\"/\">Status page</a></p></main></body></html>"
    )
}

fn login(msg: &str) -> String {
    page(&format!(
        "<div class=\"card pad\"><h2>Sign in</h2>{msg}<form method=\"post\" action=\"/cameras/login\">\
<input type=\"password\" name=\"password\" autofocus> <button>Sign in</button></form></div>"
    ))
}

fn setup_page(s: &Setup, msg: &str) -> String {
    let option = |value: &str, label: &str, now: &str| {
        let selected = if value == now { " selected" } else { "" };
        format!("<option value=\"{value}\"{selected}>{label}</option>")
    };
    let rows: String = s
        .cameras
        .iter()
        .map(|c| {
            let screen = c.screen.to_string();
            format!(
                "<tr><td>{name}</td><td><select name=\"s_{name}\">{}{}{}</select></td>\
<td><input type=\"number\" name=\"o_{name}\" value=\"{}\" min=\"0\" style=\"width:5em\"></td></tr>",
                option("0", "Off", &screen),
                option("1", "Screen 1", &screen),
                option("2", "Screen 2", &screen),
                c.order,
                name = esc(&c.name),
            )
        })
        .collect();
    let choose = if s.cameras.is_empty() {
        String::new()
    } else {
        format!(
            "<form class=\"card pad\" method=\"post\" action=\"/cameras/save\"><h2>Cameras to show</h2>\
<div class=\"scroll\"><table><thead><tr><th>Camera</th><th>Show on</th><th>Order</th></tr></thead><tbody>{rows}</tbody></table></div>\
<label>Tiles on screen 1 <input type=\"number\" name=\"t1\" min=\"0\" max=\"16\" value=\"{}\"></label>\
<label>Tiles on screen 2 <input type=\"number\" name=\"t2\" min=\"0\" max=\"16\" value=\"{}\"></label>\
<p class=\"muted small\">0 = one tile for each camera. With fewer tiles than cameras, the tiles take turns.</p>\
<label>Seconds before a tile switches <input type=\"number\" name=\"seconds\" min=\"1\" value=\"{}\"></label>\
<div><button>Save and show</button></div></form>",
            s.tiles[0], s.tiles[1], s.seconds
        )
    };
    let q = s.quality.as_str();
    let kept = if s.unifi_key.is_empty() {
        ("API key", "")
    } else {
        ("API key (leave empty to use the kept one)", " checked")
    };
    page(&format!(
        "<h1>Cameras</h1>{msg}\
<form class=\"card pad\" method=\"post\" action=\"/cameras/load\"><h2>UniFi console on this network</h2>\
<label>Address<br><input name=\"url\" value=\"{url}\" placeholder=\"192.168.1.1\" required></label>\
<label>{label}<br><input type=\"password\" name=\"key\" autocomplete=\"off\"></label>\
<label><input type=\"checkbox\" name=\"keep\" value=\"1\"{checked}> Keep the key on this Pi's SD card</label>\
<label>Tile quality <select name=\"quality\">{}{}{}</select></label>\
<div><button>Load cameras</button></div></form>{choose}\
<form class=\"card pad\" method=\"post\" action=\"/cameras/forget\" onsubmit=\"return confirm('Remove the choice made on this Pi?')\">\
<p class=\"muted\">Removes the console details and camera choice from this Pi and goes back to the boot server's list.</p>\
<div><button>Forget this Pi's choice</button></div></form>",
        option("low", "Low (many cameras)", q),
        option("medium", "Medium", q),
        option("high", "High", q),
        url = esc(&s.unifi_url),
        label = kept.0,
        checked = kept.1,
    ))
}

fn note(class: &str, text: &str) -> String {
    format!("<p class=\"b {class}\">{}</p>", esc(text))
}

/// Saves and has the supervisor restart viewpie with the new wall.
fn apply(shared: &Shared, setup: Option<Setup>) -> Result<(), String> {
    camsetup::save(setup)?;
    shared.lock().generation += 1;
    Ok(())
}

fn load(body: &str) -> (Setup, Result<String, String>) {
    let mut s = camsetup::get();
    let result = (|| {
        let url = dmrboot_unifi::base_url(&form_value(body, "url"))?;
        let typed = form_value(body, "key").trim().to_string();
        // A kept key and certificate belong to the address they came with.
        if url != s.unifi_url {
            s.unifi_url = url.clone();
            s.unifi_key.clear();
            s.fingerprint.clear();
        }
        let key = if typed.is_empty() {
            s.unifi_key.clone()
        } else {
            typed
        };
        if key.is_empty() {
            return Err("enter the API key".into());
        }
        if s.fingerprint.is_empty() {
            s.fingerprint = dmrboot_unifi::read_fingerprint(&url)?;
        }
        s.quality = form_value(body, "quality");
        let loaded = dmrboot_unifi::load(&url, &key, &s.fingerprint, &s.quality)?;
        s.unifi_key = if form_value(body, "keep") == "1" {
            key
        } else {
            String::new()
        };
        let mut text = format!(
            "Found {} cameras. Choose below, then press Save and show.",
            loaded.cameras.len()
        );
        if !loaded.notes.is_empty() {
            text = format!("{text} {}", loaded.notes.join(". "));
        }
        s.take(loaded.cameras);
        Ok(text)
    })();
    (s, result)
}

fn chosen(body: &str) -> Setup {
    let mut s = camsetup::get();
    let number = |key: &str| form_value(body, key).parse::<u32>().unwrap_or(0);
    for c in &mut s.cameras {
        c.screen = number(&format!("s_{}", c.name)).min(2) as u8;
        c.order = number(&format!("o_{}", c.name));
    }
    s.tiles = [number("t1").min(16), number("t2").min(16)];
    s.seconds = number("seconds").max(1);
    s
}

fn answer(shared: &Shared, req: &mut Request) -> Response<std::io::Cursor<Vec<u8>>> {
    let Some(stored) = password(shared) else {
        return Response::from_string("not found").with_status_code(404);
    };
    if stored.is_empty() {
        return html(&page(
            "<div class=\"card pad\"><h2>This page is off</h2><p>Set a camera page password for this Pi in the boot server's admin UI.</p></div>",
        ));
    }
    let post = req.method() == &tiny_http::Method::Post;
    let url = req.url().to_string();
    let mut body = String::new();
    if post {
        let _ = req.as_reader().take(16 * 1024).read_to_string(&mut body);
    }

    if post && url == "/cameras/login" {
        let _one = GUESS.lock().unwrap_or_else(|e| e.into_inner());
        if !camwall::password_matches(&stored, &form_value(&body, "password")) {
            thread::sleep(Duration::from_secs(3));
            return html(&login(&note("err", "Wrong password.")));
        }
        let token = random_token();
        *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        shared.agent_log("camera page: signed in");
        return redirect("/cameras").with_header(
            Header::from_bytes(
                "Set-Cookie",
                format!("cams={token}; Path=/cameras; HttpOnly; SameSite=Strict"),
            )
            .unwrap_or_else(|_| unreachable!()),
        );
    }
    let session = SESSION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if session.is_empty() || cookie(req, "cams").as_deref() != Some(session.as_str()) {
        return html(&login(""));
    }

    let (setup, msg) = match (post, url.as_str()) {
        (false, "/cameras") => (camsetup::get(), String::new()),
        (true, "/cameras/load") => {
            let (s, result) = load(&body);
            match result.and_then(|text| apply(shared, Some(s.clone())).map(|()| text)) {
                Ok(text) => (s, note("ok", &text)),
                // Show what was loaded even if the card could not take it.
                Err(e) => (s, note("err", &e)),
            }
        }
        (true, "/cameras/save") => {
            let s = chosen(&body);
            match s.wall().and_then(|_| apply(shared, Some(s.clone()))) {
                Ok(()) => {
                    shared.agent_log("camera page: a new camera choice is in use");
                    (
                        s,
                        note("ok", "Saved. The screen restarts with your choice."),
                    )
                }
                Err(e) => (s, note("err", &e)),
            }
        }
        (true, "/cameras/forget") => match apply(shared, None) {
            Ok(()) => (Setup::default(), note("ok", "Removed.")),
            Err(e) => (camsetup::get(), note("err", &e)),
        },
        _ => return Response::from_string("not found").with_status_code(404),
    };
    html(&setup_page(&setup, &msg))
}

/// Answers on its own thread: the console can take a while.
pub fn serve(shared: Shared, mut req: Request) {
    thread::spawn(move || {
        let resp = answer(&shared, &mut req);
        let _ = req.respond(resp);
    });
}
