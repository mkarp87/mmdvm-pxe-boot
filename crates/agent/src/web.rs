//! The Pi's own pages: the read-only status page (always on) and the
//! maintenance page (only while the admin UI has opened it).

use std::io::Read;
use std::thread;
use std::time::Duration;

use dmrboot_core::wire::{ConfigSource, HeardRow, LinkState};
use dmrboot_core::{DeviceRole, Mode};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Request, Response, Server};

use crate::client::Client;
use crate::flash;
use crate::state::{Enrollment, Shared};
use crate::sys::{env, eth0_address, health, hostname, now};

pub const STYLE: &str = ":root{--bg:#0B0F14;--panel:#121821;--line:#243041;--line2:#1B2430;--text:#E6EDF5;--soft:#C3CEDC;--muted:#8FA0B5;--accent:#38BDF8}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.45 system-ui,-apple-system,Segoe UI,sans-serif}\
main{max-width:1180px;margin:0 auto;padding:22px 18px 40px;display:flex;flex-direction:column;gap:16px}\
a{color:var(--accent)}h1{margin:2px 0 0;font:600 26px ui-monospace,Menlo,Consolas,monospace}h2{margin:0;font-size:15px}\
.top{display:flex;flex-wrap:wrap;gap:12px;align-items:flex-end;justify-content:space-between}\
.brand{font:12px ui-monospace,monospace;color:var(--accent);letter-spacing:.1em}\
.grid{display:flex;flex-wrap:wrap;gap:16px;align-items:flex-start}.wide{flex:999 1 600px;min-width:0;display:flex;flex-direction:column;gap:16px}\
.side{flex:1 1 280px;max-width:340px;min-width:0;display:flex;flex-direction:column;gap:16px}\
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px}.pad{padding:16px;display:flex;flex-direction:column;gap:10px}\
.bar{display:flex;flex-wrap:wrap;gap:8px;align-items:center;justify-content:space-between;padding:12px 16px;border-bottom:1px solid var(--line)}\
.mono,pre,td.m{font-family:ui-monospace,Menlo,Consolas,monospace}.muted{color:var(--muted)}.small{font-size:12px}\
.fp{font:600 40px ui-monospace,monospace;color:#FBBF24;letter-spacing:.06em}\
.b{display:inline-flex;align-items:center;gap:6px;padding:2px 8px;border-radius:4px;font-size:12px;font-weight:600;white-space:nowrap}\
.b.dot::before{content:'';width:6px;height:6px;border-radius:50%;background:currentColor}\
.ok{background:#0F2A1B;color:#4ADE80}.warn{background:#2E2410;color:#FBBF24}.err{background:#331517;color:#F87171}.off{background:#1B2430;color:#8FA0B5}.info{background:#0E2433;color:#7DD3FC}\
.scroll{overflow-x:auto}table{width:100%;border-collapse:collapse}\
th{text-align:left;padding:9px 10px;font-size:11px;font-weight:600;letter-spacing:.08em;text-transform:uppercase;color:var(--muted);border-bottom:1px solid var(--line);white-space:nowrap}\
td{padding:9px 10px;border-bottom:1px solid var(--line2);white-space:nowrap}td.w{white-space:normal;min-width:90px}tr:last-child td{border-bottom:0}\
.kv td{padding:5px 0;border:0;vertical-align:top;white-space:normal;word-break:break-word}.kv td:first-child{white-space:nowrap;word-break:normal}.kv td:first-child{color:var(--muted);padding-right:14px;width:1%}\
pre{margin:0;white-space:pre-wrap;word-break:break-all;font-size:12px;color:var(--soft);max-height:360px;overflow:auto}\
details summary{cursor:pointer;color:var(--soft)}\
input,button{min-height:44px;padding:8px 12px;border-radius:6px;border:1px solid #2F3E54;background:#0B0F14;color:var(--text);font:14px system-ui}\
button{background:var(--accent);color:#06141F;font-weight:700;border:0;cursor:pointer}";

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn html(body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body).with_header(
        Header::from_bytes("Content-Type", "text/html; charset=utf-8")
            .unwrap_or_else(|_| unreachable!()),
    )
}

fn link_class(l: LinkState) -> &'static str {
    match l {
        LinkState::Linked => "ok",
        LinkState::Reconnecting | LinkState::Starting => "warn",
        LinkState::Down => "err",
        LinkState::Disabled => "off",
    }
}

/// Pi-Star style S-meter for VHF/UHF (S9 = -93 dBm, 6 dB per S unit).
fn s_meter(dbm: i32) -> String {
    if dbm >= -93 {
        format!("S9+{}dB", dbm + 93)
    } else {
        format!("S{}", (9 - ((-93 - dbm + 5) / 6)).max(0))
    }
}

fn pct(v: Option<f32>, digits: usize) -> String {
    match v {
        Some(v) => {
            let c = if v < 1.0 {
                "ok"
            } else if v < 3.0 {
                "warn"
            } else {
                "err"
            };
            format!("<span class=\"b {c}\">{v:.digits$}%</span>")
        }
        None => "<span class=\"muted\">—</span>".into(),
    }
}

/// UTC time of day; the Pi has no time zone set.
fn hms(ts: u64) -> String {
    let t = ts % 86_400;
    format!("{:02}:{:02}:{:02}", t / 3600, (t % 3600) / 60, t % 60)
}

fn heard_rows(rows: &[HeardRow]) -> String {
    if rows.is_empty() {
        return "<tr><td colspan=\"8\" class=\"muted\">Nothing heard on RF yet.</td></tr>".into();
    }
    let mut out = String::new();
    for r in rows {
        let call = if r.callsign.is_empty() {
            format!("<span class=\"mono\">{}</span>", r.src_id)
        } else {
            format!(
                "<strong class=\"mono\">{}</strong><div class=\"muted small mono\">{}</div>",
                esc(&r.callsign),
                r.src_id
            )
        };
        let target = if r.group {
            format!("TG {}", r.dst_id)
        } else {
            format!("{} (private)", r.dst_id)
        };
        let slot = r.slot.map(|s| format!(" TS{s}")).unwrap_or_default();
        let dur = match (r.outcome.as_str(), r.duration) {
            ("active", _) => "<span class=\"b info dot\">On air</span>".to_string(),
            (_, Some(d)) => format!("{d:.1}s"),
            _ => "—".into(),
        };
        let note = match r.outcome.as_str() {
            "lost" => " <span class=\"b warn\">Lost</span>",
            "rejected" => " <span class=\"b err\">Rejected</span>",
            _ => "",
        };
        let rssi = r
            .rssi_ave
            .map(|v| format!("{} <span class=\"muted small\">({v}dBm)</span>", s_meter(v)))
            .unwrap_or_else(|| "<span class=\"muted\">—</span>".into());
        out.push_str(&format!(
            "<tr><td class=\"m\">{t}</td><td class=\"m\">{mode}{slot}</td><td>{call}</td><td class=\"w\">{name}</td>\
<td class=\"m\">{target}</td><td class=\"m\">{dur}{note}</td><td>{ber}</td><td class=\"m\">{rssi}</td></tr>",
            t = hms(r.started_at),
            mode = esc(&r.mode),
            name = esc(&r.name),
            ber = pct(r.ber, 1),
        ));
    }
    out
}

/// The Pi's own recent calls, for when the server can't be asked.
fn local_rows(shared: &Shared) -> Vec<HeardRow> {
    shared
        .lock()
        .recent_calls
        .iter()
        .map(|c| HeardRow {
            started_at: c.started_at,
            mode: c.mode.clone(),
            slot: c.slot,
            src_id: c.src_id,
            callsign: if c.src_info.chars().any(|x| x.is_ascii_alphabetic()) {
                c.src_info.clone()
            } else {
                String::new()
            },
            name: String::new(),
            dst_id: c.dst_id,
            group: c.group,
            outcome: c.outcome.clone(),
            duration: c.duration,
            ber: c.ber,
            loss: c.loss,
            rssi_ave: c.rssi.map(|r| r.ave),
        })
        .collect()
}

/// Asks the boot server for this Pi's last heard (2 s limit), else uses the
/// small local list. Returns the rows and a note on where they came from.
fn last_heard(shared: &Shared) -> (Vec<HeardRow>, String) {
    let (url, serial, mac, approved) = {
        let g = shared.lock();
        (
            g.server_url.clone(),
            g.id.serial.clone(),
            g.id.mac.clone(),
            // Approved earlier and running server settings, even if the
            // server is unreachable right now.
            g.config_source == ConfigSource::Server || g.enrollment == Enrollment::Approved,
        )
    };
    if approved && !url.is_empty() {
        let c = Client::with_timeout(&url, Duration::from_secs(2));
        if let Ok(rows) = c.last_heard(&serial, &mac, 20) {
            return (rows, "from the boot server".into());
        }
        return (
            local_rows(shared),
            "boot server unreachable: this Pi's last 10 calls, no callsign lookup".into(),
        );
    }
    (local_rows(shared), "this Pi's last 10 calls".into())
}

fn status_html(shared: &Shared) -> String {
    let (rows, rows_note) = last_heard(shared);
    let g = shared.lock();
    let h = health();
    let enroll_class = match g.enrollment {
        Enrollment::Approved => "ok",
        Enrollment::Pending | Enrollment::Contacting => "warn",
        _ => "err",
    };
    let role = g.config.as_ref().map(|c| c.role);
    let radio = role == Some(DeviceRole::Mmdvm);
    let mut modes = String::new();
    for m in [Mode::Dmr, Mode::P25, Mode::DStar, Mode::Nxdn]
        .into_iter()
        .filter(|_| radio)
    {
        let l = g.links.get(&m).map(|x| x.0).unwrap_or(LinkState::Disabled);
        if matches!(m, Mode::DStar | Mode::Nxdn) && l == LinkState::Disabled {
            continue;
        }
        modes.push_str(&format!(
            "<span class=\"b dot {}\">{} {}</span> ",
            link_class(l),
            m.label(),
            l.label()
        ));
    }
    let (master, reflector) = g
        .config
        .as_ref()
        .map(|c| {
            (
                if c.dmr.enabled {
                    c.dmr.master_address.clone()
                } else {
                    "off".into()
                },
                if c.p25.enabled {
                    format!(
                        "TG {} · {}:{}",
                        c.p25.talkgroup, c.p25.reflector_address, c.p25.reflector_port
                    )
                } else {
                    "off".into()
                },
            )
        })
        .unwrap_or_default();
    let main_card = if radio {
        format!(
            "<div class=\"card\"><div class=\"bar\"><h2>Last heard (RF)</h2><span class=\"muted small\">{rows_note} · times UTC · refreshes every 10 s</span></div>\
<div class=\"scroll\"><table><thead><tr><th>Time</th><th>Mode</th><th>Callsign</th><th>Name</th><th>Target</th><th>Dur</th><th>BER</th><th>RSSI</th></tr></thead>\
<tbody>{heard}</tbody></table></div></div>",
            rows_note = esc(&rows_note),
            heard = heard_rows(&rows),
        )
    } else {
        String::new()
    };
    let role_card = match (role, g.config.as_ref()) {
        (Some(DeviceRole::Mmdvm), _) => format!(
            "<div class=\"card pad\"><h2>Links</h2><table class=\"kv\">\
<tr><td>DMR master</td><td class=\"m\">{master}</td></tr>\
<tr><td>P25 reflector</td><td class=\"m\">{reflector}</td></tr>\
<tr><td>modem</td><td class=\"m\">{modem}</td></tr></table></div>",
            master = esc(if master.is_empty() { "—" } else { &master }),
            reflector = esc(if reflector.is_empty() { "—" } else { &reflector }),
            modem = esc(if g.modem_info.is_empty() { "not detected yet" } else { &g.modem_info }),
        ),
        (Some(DeviceRole::MeshcoreDisplay), Some(c)) => {
            let mc = crate::meshsetup::effective(&c.meshcore);
            format!(
            "<div class=\"card pad\"><h2>MeshCore display</h2><table class=\"kv\">\
<tr><td>RemoteTerm</td><td class=\"m\">{url}</td></tr>\
<tr><td>counts cover</td><td class=\"m\">{window} min</td></tr>\
<tr><td>text size</td><td class=\"m\">{size}</td></tr></table></div>",
            url = esc(if mc.url.is_empty() { "not set" } else { &mc.url }),
            window = mc.activity_minutes,
            size = esc(&mc.text_size),
            )
        }
        (Some(DeviceRole::CameraWall), _) => {
            let setup = crate::camsetup::get();
            let shown = setup.cameras.iter().filter(|c| c.screen > 0).count();
            format!(
                "<div class=\"card pad\"><h2>Camera viewer</h2><table class=\"kv\">\
<tr><td>cameras</td><td class=\"m\">{}</td></tr></table>\
<p style=\"margin:0\"><a href=\"/cameras\">Choose cameras</a></p></div>",
                if setup.cameras.is_empty() {
                    "from the boot server's list".to_string()
                } else {
                    format!("{shown} shown, chosen on this Pi")
                }
            )
        }
        (Some(r), _) if r.has_map() => format!(
            "<div class=\"card pad\"><h2>{}</h2><p style=\"margin:0\"><a href=\"http://{}:{}/\">Open the aircraft map</a></p></div>",
            esc(r.label()),
            esc(&eth0_address().unwrap_or_default()),
            dmrboot_core::roles::MAP_PORT,
        ),
        (Some(r), _) => format!(
            "<div class=\"card pad\"><h2>{}</h2><p class=\"muted\" style=\"margin:0\">Nothing more to show here; the log is below and on the boot server.</p></div>",
            esc(r.label())
        ),
        (None, _) => String::new(),
    };
    let links = format!(
        "{}<a href=\"/admin\">Admin: SD card update</a>",
        if role == Some(DeviceRole::CameraWall) {
            "<a href=\"/cameras\">Choose cameras</a> · "
        } else {
            ""
        }
    );
    let log_open = if radio { "" } else { " open" };
    let fingerprint_card = if g.config.is_some() || g.enrollment == Enrollment::Approved {
        String::new()
    } else {
        format!(
            "<div class=\"card pad\"><h2>Fingerprint</h2><div class=\"fp\">{}</div>\
<p class=\"muted\" style=\"margin:0\">Match this code in the boot server's admin UI before approving.</p></div>",
            esc(&g.fingerprint)
        )
    };
    let log: String = g
        .log
        .iter()
        .rev()
        .take(60)
        .rev()
        .map(|l| esc(l) + "\n")
        .collect();
    let ssh = match &g.ssh {
        Some(l) => format!("on · user <span class=\"mono\">{}</span>", esc(&l.user)),
        None => "off".into(),
    };
    let clock = if g.time_source.is_empty() {
        "unknown".to_string()
    } else {
        g.time_source.clone()
    };
    let clock_class = if g.time_source.starts_with("NTP") {
        "ok"
    } else if g.time_source == "unset" {
        "err"
    } else {
        "warn"
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta http-equiv=\"refresh\" content=\"10\"><title>{host} · status</title><style>{STYLE}</style></head><body><main>\
<div class=\"top\"><div><div class=\"brand\">{brand} · STATUS</div><h1>{host}</h1>{links}</div>\
<div><span class=\"b dot {enroll_class}\">{enroll}</span> {modes}</div></div>\
{fingerprint_card}\
<div class=\"grid\"><div class=\"wide\">\
{main_card}\
<div class=\"card pad\"><details{log_open}><summary>Log (last 60 lines in RAM; full log on the boot server)</summary><pre style=\"margin-top:10px\">{log}</pre></details></div>\
</div><div class=\"side\">\
{role_card}\
<div class=\"card pad\"><h2>System</h2><table class=\"kv\">\
<tr><td>address</td><td class=\"m\">{addr}</td></tr>\
<tr><td>clock</td><td><span class=\"b {clock_class}\">{clock}</span></td></tr>\
<tr><td>uptime</td><td class=\"m\">{up_h} h {up_m} min</td></tr>\
<tr><td>cpu</td><td class=\"m\">{temp}</td></tr>\
<tr><td>memory</td><td class=\"m\">{mem_free} / {mem_total} MB free</td></tr>\
<tr><td>SSH</td><td>{ssh}</td></tr></table></div>\
<div class=\"card pad\"><h2>Boot</h2><table class=\"kv\">\
<tr><td>serial</td><td class=\"m\">{serial}</td></tr>\
<tr><td>image</td><td class=\"m\">{image}</td></tr>\
<tr><td>booted from</td><td>{boot}{boot_slot}</td></tr>\
<tr><td>config</td><td>{src} · rev {rev}</td></tr>\
<tr><td>boot server</td><td class=\"m\">{server}</td></tr></table></div>\
</div></div></main></body></html>",
        host = esc(&g
            .config
            .as_ref()
            .map(|c| c.hostname.clone())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(hostname)),
        enroll = g.enrollment.label(),
        brand = match role {
            Some(DeviceRole::Mmdvm) => "MMDVM HOTSPOT",
            Some(DeviceRole::AnalogEndpoint) => "ANALOG ENDPOINT",
            Some(DeviceRole::Adsb) => "ADS-B RECEIVER",
            Some(DeviceRole::FlightAware) => "FLIGHTAWARE",
            Some(DeviceRole::MeshcoreDisplay) => "MESHCORE DISPLAY",
            Some(DeviceRole::CameraWall) => "UNIFI CAMERA VIEWER",
            None => "DEVICE",
        },
        addr = esc(&eth0_address().unwrap_or_else(|| "none".into())),
        serial = esc(&g.id.serial),
        server = esc(if g.server_url.is_empty() { "not set" } else { &g.server_url }),
        image = esc(&g.id.image_version),
        boot = g.id.boot_source.label(),
        boot_slot = g
            .id
            .boot_slot
            .map(|s| format!(" · slot {}", s.to_ascii_uppercase()))
            .unwrap_or_default(),
        src = match g.config_source { ConfigSource::Server => "boot server", ConfigSource::SdCard => "SD card", ConfigSource::None => "none yet" },
        rev = g.revision,
        up_h = h.uptime_secs / 3600,
        up_m = (h.uptime_secs % 3600) / 60,
        temp = h.cpu_temp_c.map(|t| format!("{t:.1} °C")).unwrap_or_else(|| "n/a".into()),
        mem_free = h.mem_available_kb / 1024,
        mem_total = h.mem_total_kb / 1024,
        clock = esc(&clock),
    )
}

/// The status page: read-only, no forms. Sign-in pages live under /admin and /cameras.
pub fn run_status(shared: Shared) {
    let bind = env("DMRBOOT_STATUS_BIND", "0.0.0.0:80");
    let server = match Server::http(&bind) {
        Ok(s) => s,
        Err(e) => {
            shared.agent_log(format!("status page cannot listen on {bind}: {e}"));
            return;
        }
    };
    shared.agent_log(format!("status page on {bind}"));
    for req in server.incoming_requests() {
        if req.url() == "/admin" || req.url().starts_with("/admin/") {
            crate::localadmin::serve(shared.clone(), req);
            continue;
        }
        if req.url() == "/cameras" || req.url().starts_with("/cameras/") {
            crate::camweb::serve(shared.clone(), req);
            continue;
        }
        let resp = if req.url() == "/" || req.url().starts_with("/?") {
            html(&status_html(&shared))
        } else {
            Response::from_string("not found").with_status_code(404)
        };
        let _ = req.respond(resp);
    }
}

// ---------------- maintenance page ----------------

pub fn cookie(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .filter(|h| h.field.equiv("Cookie"))
        .flat_map(|h| {
            h.value
                .as_str()
                .split(';')
                .map(|s| s.trim().to_string())
                .collect::<Vec<_>>()
        })
        .find_map(|kv| kv.strip_prefix(&format!("{name}=")).map(|v| v.to_string()))
}

pub fn form_value(body: &str, key: &str) -> String {
    for pair in body.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                let v = v.replace('+', " ");
                let bytes = v.as_bytes();
                let mut out = Vec::new();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'%' && i + 2 < bytes.len() {
                        let hex = v.get(i + 1..i + 3).unwrap_or_default();
                        if let Ok(b) = u8::from_str_radix(hex, 16) {
                            out.push(b);
                            i += 3;
                            continue;
                        }
                    }
                    out.push(bytes[i]);
                    i += 1;
                }
                return String::from_utf8_lossy(&out).to_string();
            }
        }
    }
    String::new()
}

pub fn random_token() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    hex::encode(buf)
}

/// Drives the offset sweep card on the maintenance page.
const CAL_JS: &str = "const $=i=>document.getElementById(i);\
async function poll(){try{const s=await(await fetch('/cal.json')).json();\
$('cmsg').textContent=(s.running?'['+s.phase+'] ':'')+s.message+(s.running&&s.freq?' - modem at '+s.freq+' Hz ('+(s.freq-s.nominal>=0?'+':'')+(s.freq-s.nominal)+')':'');\
$('cgo').disabled=s.running;$('cstop').disabled=!s.running;\
let t='';if(s.points.length){t='<table><tr><th>Offset</th><th>BER %</th><th>Frames</th></tr>';\
for(const p of s.points){const o=p.freq-s.nominal;t+='<tr><td>'+(o>=0?'+':'')+o+' Hz</td><td>'+p.ber.toFixed(3)+'</td><td>'+p.frames+'</td></tr>'}t+='</table>'}\
if(s.best)t+='<p><b>Suggested RXOffset: '+(s.best.offset>=0?'+':'')+s.best.offset+' Hz</b> (BER '+s.best.ber.toFixed(3)+'%). Enter it as RXOffset under Modem for this Pi in the boot server admin UI. TX offset needs a separate measurement with a receiver.</p>';\
$('ctab').innerHTML=t;$('clog').textContent=s.log.join('\\n')}catch(e){}}\
$('cgo').onclick=async()=>{const b='mode='+$('cm').value+'&range='+$('cr').value+'&step='+$('cs').value;\
const r=await fetch('/cal/start',{method:'POST',body:b});if(!r.ok)$('cmsg').textContent=await r.text();poll()};\
$('cstop').onclick=()=>fetch('/cal/stop',{method:'POST'});setInterval(poll,1500);poll();";

fn maint_page(shared: &Shared, msg: &str) -> String {
    let g = shared.lock();
    let (profile, until) = g
        .maintenance
        .as_ref()
        .map(|m| (m.profile.clone(), m.until))
        .unwrap_or_default();
    let log: String = g
        .log
        .iter()
        .rev()
        .take(80)
        .rev()
        .map(|l| esc(l) + "\n")
        .collect();
    let left = until.saturating_sub(now());
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Maintenance</title><style>{STYLE}</style></head><body><main>\
<div class=\"brand\">DMR ENDPOINT · MAINTENANCE</div><h1 class=\"mono\">{host}</h1>\
<p class=\"muted\">Closes by itself in {m} min {s} s. Configuration is changed only in the boot server's admin UI.</p>\
{msg}\
<div class=\"card\"><h2>Modem</h2><p class=\"mono\">{modem}</p><p class=\"muted\">Board profile: <span class=\"mono\">{profile}</span></p>\
<form method=\"post\" action=\"/detect\"><button type=\"submit\">Detect modem</button></form></div>\
<div class=\"card\"><h2>SD card</h2><p class=\"muted\">Starts at once, without waiting. The result shows in the log below and in the boot server's device page. The card must already be in the Pi.</p>\
<form method=\"post\" action=\"/sdscan\" style=\"display:inline\"><button type=\"submit\">Scan for SD card</button></form> \
<form method=\"post\" action=\"/sdcard\" style=\"display:inline\"><input type=\"hidden\" name=\"full\" value=\"1\"><button type=\"submit\">Rebuild the whole SD card</button></form> \
<form method=\"post\" action=\"/sdcard\" style=\"display:inline\"><input type=\"hidden\" name=\"full\" value=\"0\"><button type=\"submit\">Update the SD card</button></form></div>\
<div class=\"card\"><h2>Flash firmware</h2><p class=\"muted\">Uses the board profile above. A wrong file can leave the board unusable. Some boards need a jumper set first.</p>\
<label for=\"fw\">Firmware file (.bin or .hex)</label><br><input id=\"fw\" type=\"file\"> <button id=\"go\" type=\"button\">Flash</button>\
<pre id=\"out\"></pre></div>\
<div class=\"card\"><h2>Offset sweep</h2>\
<p class=\"muted\">Finds the RXOffset that gives the lowest bit error rate. The modes stop while it runs. You key a radio at each step; it moves on by itself after every call. Only boards MMDVMCal can tune (MMDVM_HS style) work.</p>\
<div id=\"cal-form\"><label>Test mode <select id=\"cm\"><option value=\"b\">DMR</option><option value=\"j\">P25</option><option value=\"n\">NXDN</option><option value=\"J\">YSF</option><option value=\"K\">D-STAR</option></select></label> \
<label>Range &plusmn; <input id=\"cr\" type=\"number\" value=\"1500\" style=\"width:5em\"> Hz</label> \
<label>Step <input id=\"cs\" type=\"number\" value=\"150\" style=\"width:5em\"> Hz</label> \
<button id=\"cgo\" type=\"button\">Start sweep</button> <button id=\"cstop\" type=\"button\">Stop</button></div>\
<p id=\"cmsg\" class=\"mono\"></p><div id=\"ctab\"></div><pre id=\"clog\"></pre></div>\
<div class=\"card\"><h2>Log</h2><pre>{log}</pre></div></main>\
<script>{CAL_JS}</script><script>document.getElementById('go').onclick=async()=>{{const f=document.getElementById('fw').files[0];const o=document.getElementById('out');\
if(!f){{o.textContent='Pick a file first.';return}}if(!confirm('Flash '+f.name+'?'))return;o.textContent='Flashing, this takes up to a minute...';\
const r=await fetch('/flash',{{method:'POST',headers:{{'X-Filename':f.name}},body:f}});o.textContent=await r.text()}}</script></body></html>",
        host = esc(&hostname()),
        m = left / 60,
        s = left % 60,
        modem = esc(if g.modem_info.is_empty() { "not detected yet" } else { &g.modem_info }),
        profile = esc(&profile),
    )
}

fn login_page(msg: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Maintenance sign in</title><style>{STYLE}</style></head><body><main><div class=\"brand\">DMR ENDPOINT · MAINTENANCE</div>\
<div class=\"card\"><h2>One-time password</h2><p class=\"muted\">Shown in the admin UI next to this device.</p>{msg}\
<form method=\"post\" action=\"/login\"><label for=\"p\">Password</label><br><input id=\"p\" name=\"password\" autocomplete=\"off\" autofocus> <button type=\"submit\">Sign in</button></form>\
</div></main></body></html>"
    )
}

pub fn redirect(to: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string("")
        .with_status_code(303)
        .with_header(Header::from_bytes("Location", to).unwrap_or_else(|_| unreachable!()))
}

/// Serves the maintenance page until its window ends or it is closed.
pub fn run_maintenance(shared: Shared, port: u16) {
    let server = match Server::http(("0.0.0.0", port)) {
        Ok(s) => s,
        Err(e) => {
            shared.agent_log(format!("maintenance page cannot listen on {port}: {e}"));
            shared.lock().maintenance = None;
            return;
        }
    };
    shared.agent_log(format!("maintenance page open on port {port}"));
    let session = random_token();
    let mut failures = 0u32;
    loop {
        let open = shared
            .lock()
            .maintenance
            .as_ref()
            .is_some_and(|m| m.until > now() && m.port == port);
        if !open {
            break;
        }
        let Ok(Some(mut req)) = server.recv_timeout(Duration::from_secs(1)) else {
            continue;
        };
        let authed = cookie(&req, "maint").as_deref() == Some(session.as_str());
        let url = req.url().to_string();
        let post = req.method() == &tiny_http::Method::Post;
        let resp = match (post, url.as_str(), authed) {
            (true, "/login", _) => {
                let mut body = String::new();
                let _ = req.as_reader().take(4096).read_to_string(&mut body);
                let pw = form_value(&body, "password");
                let want = shared
                    .lock()
                    .maintenance
                    .as_ref()
                    .map(|m| m.otp_sha256.clone())
                    .unwrap_or_default();
                if failures < 10
                    && !want.is_empty()
                    && hex::encode(Sha256::digest(pw.trim().as_bytes())) == want
                {
                    shared.agent_log("maintenance page: signed in");
                    redirect("/").with_header(
                        Header::from_bytes(
                            "Set-Cookie",
                            format!("maint={session}; Path=/; HttpOnly; SameSite=Strict"),
                        )
                        .unwrap_or_else(|_| unreachable!()),
                    )
                } else {
                    failures += 1;
                    thread::sleep(Duration::from_secs(2));
                    html(&login_page("<p class=\"b err\">Wrong password.</p>"))
                }
            }
            (_, _, false) => html(&login_page("")),
            (false, "/", true) => html(&maint_page(&shared, "")),
            (true, "/detect", true) => {
                let info = flash::detect(&shared);
                html(&maint_page(
                    &shared,
                    &format!("<p class=\"b ok\">Modem: {}</p>", esc(&info)),
                ))
            }
            (true, "/sdscan", true) => {
                shared.lock().sd_scan_request = Some(0);
                html(&maint_page(
                    &shared,
                    "<p class=\"b ok\">Scanning for the SD card; the result is in the log below in a few seconds.</p>",
                ))
            }
            (true, "/sdcard", true) => {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let full = form_value(&body, "full") == "1";
                // Same request the boot server's button makes (id 0: nobody waits for an answer).
                shared.lock().sd_request = Some((0, full));
                shared.agent_log(format!(
                    "SD card: {} requested from the maintenance page",
                    if full { "whole rebuild" } else { "update" }
                ));
                html(&maint_page(
                    &shared,
                    "<p class=\"b ok\">SD card update requested; it starts now. Watch the log below.</p>",
                ))
            }
            (false, "/cal.json", true) => Response::from_string(crate::cal::state_json())
                .with_header(
                    Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap_or_else(|_| unreachable!()),
                ),
            (true, "/cal/start", true) => {
                let mut body = String::new();
                let _ = req.as_reader().take(4096).read_to_string(&mut body);
                let params = crate::cal::Params {
                    range: form_value(&body, "range").parse().unwrap_or(0),
                    step: form_value(&body, "step").parse().unwrap_or(0),
                    mode: form_value(&body, "mode").chars().next().unwrap_or('b'),
                };
                match crate::cal::start(&shared, params) {
                    Ok(()) => Response::from_string("started"),
                    Err(e) => Response::from_string(e).with_status_code(400),
                }
            }
            (true, "/cal/stop", true) => {
                crate::cal::request_stop();
                Response::from_string("stopping")
            }
            (true, "/flash", true) => {
                let name = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("X-Filename"))
                    .map(|h| h.value.as_str().to_string())
                    .unwrap_or_else(|| "firmware.bin".into());
                let mut data = Vec::new();
                let _ = req
                    .as_reader()
                    .take(2 * 1024 * 1024 + 1)
                    .read_to_end(&mut data);
                if data.is_empty() || data.len() > 2 * 1024 * 1024 {
                    Response::from_string("file must be between 1 byte and 2 MB")
                        .with_status_code(400)
                } else {
                    let (method, port) = {
                        let g = shared.lock();
                        (
                            g.maintenance.as_ref().map(|m| m.method.clone()),
                            g.config
                                .as_ref()
                                .map(|c| c.modem.port.clone())
                                .unwrap_or_default(),
                        )
                    };
                    match method {
                        Some(m) => {
                            shared.agent_log(format!("maintenance page: flashing {name}"));
                            let (ok, out) = flash::flash(&shared, &m, &port, &name, &data);
                            Response::from_string(format!(
                                "{}\n\n{out}",
                                if ok { "OK" } else { "FAILED" }
                            ))
                        }
                        None => {
                            Response::from_string("maintenance window closed").with_status_code(409)
                        }
                    }
                }
            }
            _ => Response::from_string("not found").with_status_code(404),
        };
        let _ = req.respond(resp);
    }
    shared.lock().maintenance = None;
    shared.agent_log("maintenance page closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_decoding() {
        assert_eq!(
            form_value("password=K7P2-M9QX&x=1", "password"),
            "K7P2-M9QX"
        );
        assert_eq!(form_value("password=a%2Bb+c", "password"), "a+b c");
        assert_eq!(form_value("x=1", "password"), "");
        assert_eq!(form_value("x=%a\u{e9}", "x"), "%a\u{e9}");
    }

    #[test]
    fn escapes() {
        assert_eq!(esc("<a href=\"x\">&"), "&lt;a href=&quot;x&quot;&gt;&amp;");
    }
}
