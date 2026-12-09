//! Last heard (RF) across all Pis, and each Pi's streamed log.

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::Json;
use dmrboot_core::wire::HeardRow;
use maud::{html, Markup, PreEscaped};
use serde::Deserialize;

use super::auth::Admin;
use super::layout::shell;
use super::{nav, PageResult};
use crate::db::now;
use crate::heard::HeardEntry;
use crate::AppState;

/// Pi-Star style S-meter for VHF/UHF (S9 = -93 dBm, 6 dB per S unit).
pub fn s_meter(dbm: i32) -> String {
    if dbm >= -93 {
        format!("S9+{}dB", dbm + 93)
    } else {
        let s = (9 - ((-93 - dbm + 5) / 6)).max(0);
        format!("S{s}")
    }
}

fn pct_class(v: f32) -> &'static str {
    if v < 1.0 {
        "ok"
    } else if v < 3.0 {
        "warn"
    } else {
        "err"
    }
}

fn target(r: &HeardRow) -> String {
    if r.group {
        format!("TG {}", r.dst_id)
    } else {
        format!("{} (private)", r.dst_id)
    }
}

fn outcome_badge(o: &str) -> Markup {
    match o {
        "active" => html! { span.badge.info { "On air" } },
        "end" => html! {},
        "lost" => html! { span.badge.warn { "Lost" } },
        "rejected" => html! { span.badge.err { "Rejected" } },
        other => html! { span.badge { (other) } },
    }
}

/// Table rows; times are rendered by the browser in its own time zone.
pub fn rows(entries: &[HeardEntry], show_device: bool) -> Markup {
    html! {
        @if entries.is_empty() {
            tr { td.muted colspan="10" { "Nothing heard yet." } }
        }
        @for e in entries {
            @let r = &e.row;
            tr {
                td.mono { time data-ts=(r.started_at) { (r.started_at) } }
                @if show_device { td { a href=(format!("/devices/{}", e.device_id)) { (e.hostname) } } }
                td.mono { (r.mode) @if let Some(s) = r.slot { " TS" (s) } }
                td {
                    @if r.callsign.is_empty() {
                        span.mono { (r.src_id) }
                    } @else {
                        a.mono href=(format!("https://www.qrz.com/db/{}", r.callsign)) target="_blank" rel="noopener" { strong { (r.callsign) } }
                        div.muted.small.mono { (r.src_id) }
                    }
                }
                td.wrap { (r.name) }
                td.mono { (target(r)) }
                td.mono { @match r.duration { Some(d) => (format!("{d:.1}s")), None => span.muted { "—" } } }
                td.mono {
                    @match r.ber { Some(b) => span class=(format!("badge plain {}", pct_class(b))) { (format!("{b:.1}%")) }, None => span.muted { "—" } }
                }
                td.mono {
                    @match r.rssi_ave {
                        Some(v) => { (s_meter(v)) span.muted.small { " (" (v) "dBm)" } },
                        None => span.muted { "—" },
                    }
                }
                td { (outcome_badge(&r.outcome)) }
            }
        }
    }
}

pub fn table(entries: &[HeardEntry], show_device: bool, poll_url: &str) -> Markup {
    html! {
        div.scroll {
            table.t {
                thead { tr {
                    th { "Time" }
                    @if show_device { th { "Pi" } }
                    th { "Mode" } th { "Callsign" } th { "Name" } th { "Target" }
                    th { "Dur" } th { "BER" } th { "RSSI" } th {}
                } }
                tbody #heard data-poll=(poll_url) { (rows(entries, show_device)) }
            }
        }
        script { (PreEscaped(LOCAL_TIME_JS)) }
    }
}

/// Shows times in the viewer's zone and refreshes the table every 5 s.
const LOCAL_TIME_JS: &str = r#"
(function(){
  function fmt(root){root.querySelectorAll('time[data-ts]').forEach(function(t){
    var d=new Date(parseInt(t.dataset.ts,10)*1000);
    var today=new Date().toDateString()===d.toDateString();
    t.textContent=(today?'':d.toLocaleDateString()+' ')+d.toLocaleTimeString();});}
  var tb=document.getElementById('heard'); if(!tb) return; fmt(tb);
  var url=tb.dataset.poll; if(!url) return;
  setInterval(function(){ if(document.hidden) return;
    fetch(url,{credentials:'same-origin'}).then(function(r){return r.ok?r.text():null})
      .then(function(h){ if(h!==null){ tb.innerHTML=h; fmt(tb);} }).catch(function(){}); },5000);
})();
"#;

/// A form that submits "All" as an empty value (`?device=`) means no filter,
/// not a number that failed to parse.
fn empty_as_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let s = Option::<String>::deserialize(d)?;
    match s.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => v.parse().map(Some).map_err(serde::de::Error::custom),
    }
}

#[derive(Deserialize, Default)]
pub struct HeardFilter {
    #[serde(default, deserialize_with = "empty_as_none")]
    pub device: Option<i64>,
}

const PAGE_ROWS: i64 = 100;

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(f): Query<HeardFilter>,
) -> PageResult {
    let db = &state.db;
    let devices = db.devices()?;
    let entries = db.last_heard(f.device, PAGE_ROWS)?;
    let (calls_24h, stations_24h) = db.heard_counts(now() - 86_400)?;
    let on_air = entries.iter().filter(|e| e.row.outcome == "active").count();
    let rid = crate::radioid::status(db);
    let poll = match f.device {
        Some(d) => format!("/heard/rows?device={d}"),
        None => "/heard/rows".to_string(),
    };
    let body = html! {
        div.crumb { "last-heard" }
        div.head {
            div {
                h1 { "Last heard" }
                p.sub { "RF transmissions heard by each Pi's modem. Updates every 5 seconds." }
            }
            form.actions method="get" action="/heard" {
                select name="device" onchange="this.form.submit()" {
                    option value="" selected[f.device.is_none()] { "All Pis" }
                    @for d in devices.iter().filter(|d| d.is_approved()) {
                        option value=(d.id) selected[f.device == Some(d.id)] { (d.config.hostname) }
                    }
                }
                noscript { button.btn type="submit" { "Show" } }
            }
        }
        div.tiles {
            div.tile { div.k { "CALLS · 24 H" } div.v { (calls_24h) } }
            div.tile { div.k { "STATIONS · 24 H" } div.v { (stations_24h) } }
            div.tile { div.k { "ON AIR NOW" } div.v style=(if on_air > 0 { "color:var(--info)" } else { "" }) { (on_air) } }
            div.tile {
                div.k { "CALLSIGN LIST" }
                div.v style="font-size:20px;margin-top:10px" {
                    @if rid.count > 0 { (rid.count) " IDs" } @else { a href="/settings#radioid" { "Not loaded" } }
                }
            }
        }
        section.card { (table(&entries, f.device.is_none(), &poll)) }
        p.muted.small style="margin:0" {
            "Kept for " (crate::heard::retention_days(db)) " days (Site settings). Callsigns from the RadioID list; QRZ links open in a new tab."
        }
    };
    Ok(shell(
        "Last heard",
        &nav(&state, &user.username, "heard"),
        None,
        body,
    )
    .into_response())
}

pub async fn rows_partial(
    State(state): State<AppState>,
    Admin(_user): Admin,
    Query(f): Query<HeardFilter>,
) -> PageResult {
    let entries = state.db.last_heard(f.device, PAGE_ROWS)?;
    Ok((
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        rows(&entries, f.device.is_none()).into_string(),
    )
        .into_response())
}

/// Rows for one device's page panel (no device column).
pub async fn device_rows(
    State(state): State<AppState>,
    Admin(_user): Admin,
    Path(id): Path<i64>,
) -> PageResult {
    let entries = state.db.last_heard(Some(id), 15)?;
    Ok((
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        rows(&entries, false).into_string(),
    )
        .into_response())
}

#[derive(Deserialize, Default)]
pub struct LogQuery {
    #[serde(default, deserialize_with = "empty_as_none")]
    pub program: Option<String>,
    #[serde(default, deserialize_with = "empty_as_none")]
    pub after: Option<i64>,
}

pub async fn logs_page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Query(q): Query<LogQuery>,
) -> PageResult {
    let db = &state.db;
    let Some(d) = db.device(id)? else {
        return Ok(super::back("/devices", "No such device."));
    };
    let program = q.program.clone().filter(|p| !p.is_empty());
    let lines = db.device_logs(id, None, program.as_deref(), 500)?;
    let programs = db.log_programs(id)?;
    let last_id = lines.last().map(|l| l.id).unwrap_or(0);
    let poll = format!(
        "/devices/{id}/logs/poll?program={}",
        program.as_deref().unwrap_or("")
    );
    let body = html! {
        div.crumb { a href="/devices" { "devices" } " / " a href=(format!("/devices/{id}")) { (d.config.hostname) } " / log" }
        div.head {
            div {
                h1 { "Log · " (d.config.hostname) }
                p.sub { "Streamed from the Pi as it happens. Times in your browser time zone, newest at the bottom; kept for " (crate::heard::retention_days(db)) " days." }
            }
            form.actions method="get" {
                select name="program" onchange="this.form.submit()" {
                    option value="" selected[program.is_none()] { "All programs" }
                    @for p in &programs { option value=(p) selected[program.as_deref() == Some(p.as_str())] { (p) } }
                }
                label.check { input #follow type="checkbox" checked; "Follow" }
            }
        }
        section.card.pad {
            pre.code #log data-poll=(poll) data-after=(last_id) style="max-height:70vh" {
                @for l in &lines { span data-log-ts=(l.at) { (log_line(l.at, &l.program, &l.line)) } }
            }
        }
        script { (PreEscaped(LOG_JS)) }
    };
    Ok(shell(
        &format!("Log · {}", d.config.hostname),
        &nav(&state, &user.username, "devices"),
        None,
        body,
    )
    .into_response())
}

fn log_line(at: i64, program: &str, line: &str) -> String {
    let t = at % 86_400;
    format!(
        "{:02}:{:02}:{:02} {:<11} {}\n",
        t / 3600,
        (t % 3600) / 60,
        t % 60,
        program,
        line
    )
}

#[derive(serde::Serialize)]
pub struct LogPoll {
    after: i64,
    text: String,
    lines: Vec<PollLine>,
}

#[derive(serde::Serialize)]
struct PollLine {
    at: i64,
    program: String,
    line: String,
}

pub async fn logs_poll(
    State(state): State<AppState>,
    Admin(_user): Admin,
    Path(id): Path<i64>,
    Query(q): Query<LogQuery>,
) -> Result<Json<LogPoll>, super::PageError> {
    let program = q.program.filter(|p| !p.is_empty());
    let after = q.after.unwrap_or(0);
    let lines = state
        .db
        .device_logs(id, Some(after), program.as_deref(), 1000)?;
    Ok(Json(LogPoll {
        after: lines.last().map(|l| l.id).unwrap_or(after),
        text: lines
            .iter()
            .map(|l| log_line(l.at, &l.program, &l.line))
            .collect(),
        lines: lines
            .into_iter()
            .map(|l| PollLine {
                at: l.at,
                program: l.program,
                line: l.line,
            })
            .collect(),
    }))
}

const LOG_JS: &str = r#"
(function(){
  var pre=document.getElementById('log'), follow=document.getElementById('follow');
  if(!pre) return;
  function localTime(at){var d=new Date(Number(at)*1000);return isNaN(d.getTime())?'?':d.toLocaleString(undefined,{year:'numeric',month:'2-digit',day:'2-digit',hour:'numeric',minute:'2-digit',second:'2-digit',timeZoneName:'short'});}
  pre.querySelectorAll('[data-log-ts]').forEach(function(el){el.textContent=localTime(el.dataset.logTs)+el.textContent.slice(8);});
  pre.scrollTop=pre.scrollHeight;
  setInterval(function(){ if(document.hidden) return;
    fetch(pre.dataset.poll+'&after='+pre.dataset.after,{credentials:'same-origin'})
      .then(function(r){return r.ok?r.json():null}).then(function(j){
        if(!j) return; pre.dataset.after=j.after;
        if(j.lines&&j.lines.length){j.lines.forEach(function(l){pre.appendChild(document.createTextNode(localTime(l.at)+' '+l.program.padEnd(11)+' '+l.line+'\n'));});
          if(follow.checked) pre.scrollTop=pre.scrollHeight; }
      }).catch(function(){}); },3000);
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_meter_matches_pistar_scale() {
        assert_eq!(s_meter(-93), "S9+0dB");
        assert_eq!(s_meter(-77), "S9+16dB");
        assert_eq!(s_meter(-99), "S8");
        assert_eq!(s_meter(-141), "S1");
        assert_eq!(s_meter(-200), "S0");
    }

    use axum::http::Uri;

    fn filter(q: &str) -> Result<HeardFilter, String> {
        let uri: Uri = format!("/heard?{q}").parse().unwrap();
        Query::<HeardFilter>::try_from_uri(&uri)
            .map(|q| q.0)
            .map_err(|e| e.to_string())
    }

    #[test]
    fn all_pis_is_an_empty_device() {
        assert_eq!(filter("device=").unwrap().device, None);
        assert_eq!(filter("").unwrap().device, None);
        assert_eq!(filter("device=7").unwrap().device, Some(7));
        assert!(filter("device=abc").is_err());
    }

    #[test]
    fn log_query_ignores_empty_values() {
        let uri: Uri = "/logs?program=&after=".parse().unwrap();
        let q = Query::<LogQuery>::try_from_uri(&uri).unwrap().0;
        assert_eq!(q.program, None);
        assert_eq!(q.after, None);
        let uri: Uri = "/logs?program=MMDVM-Host&after=12".parse().unwrap();
        let q = Query::<LogQuery>::try_from_uri(&uri).unwrap().0;
        assert_eq!(q.program.as_deref(), Some("MMDVM-Host"));
        assert_eq!(q.after, Some(12));
    }
}
