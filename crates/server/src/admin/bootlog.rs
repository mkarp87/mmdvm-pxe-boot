//! Boot log page: what each Pi asked for while booting and how it went.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::response::IntoResponse;
use maud::{html, Markup};
use serde::Deserialize;

use super::auth::Admin;
use super::layout::{age, badge, local_date, shell};
use super::{nav, PageResult};
use crate::bootlog::BootRow;
use crate::AppState;

#[derive(Deserialize, Default)]
pub struct BootQuery {
    msg: Option<String>,
    /// Present (any value) to hide requests that were served.
    problems: Option<String>,
    /// Serial or address to show.
    q: Option<String>,
}

fn result_badge(r: &str) -> Markup {
    match r {
        "sent" => badge("ok plain", "sent"),
        "sending" => badge("info plain", "sending"),
        "size check" => badge("plain", "size check"),
        "optional" => badge("plain", "optional"),
        "not found" => badge("warn plain", "not found"),
        other => badge("err plain", other),
    }
}

/// One line per client, built from its newest requests.
struct Client {
    key: String,
    name: String,
    ip: String,
    last_at: i64,
    last_file: String,
    last_result: String,
    stage: Option<crate::bootlog::BootStage>,
    ok: usize,
    bad: usize,
}

fn clients(state: &AppState, rows: &[BootRow]) -> Vec<Client> {
    let mut out: Vec<Client> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // Rows are newest first. Count only the newest burst of each client: the
    // requests within ten minutes of its latest one.
    for r in rows {
        let key = r.client();
        match index.get(&key) {
            None => {
                let device = if r.serial.is_empty() {
                    None
                } else {
                    state.db.device_by_serial(&r.serial).ok().flatten()
                };
                let name = device
                    .as_ref()
                    .map(|d| d.config.hostname.clone())
                    .unwrap_or_default();
                let stage = device
                    .as_ref()
                    .and_then(|d| crate::bootlog::stage(state, d));
                index.insert(key.clone(), out.len());
                out.push(Client {
                    key,
                    name,
                    ip: r.ip.clone(),
                    last_at: r.at,
                    last_file: r.file.clone(),
                    last_result: r.result.clone(),
                    stage,
                    ok: usize::from(!r.is_problem()),
                    bad: usize::from(r.is_problem()),
                });
            }
            Some(&i) => {
                let c = &mut out[i];
                if c.last_at - r.at <= 600 {
                    if r.is_problem() {
                        c.bad += 1;
                    } else {
                        c.ok += 1;
                    }
                }
            }
        }
    }
    out
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<BootQuery>,
) -> PageResult {
    let problems = q.problems.is_some();
    let client = q.q.clone().unwrap_or_default().trim().to_string();
    let rows = state.db.boot_log(300, problems, &client)?;
    let recent = state.db.boot_log(1000, false, "")?;
    let summary = clients(&state, &recent);
    let body = html! {
        div.crumb { "boot-log" }
        h1 { "Boot log" }
        p.muted { "Every file a Pi asks for while it boots over the network (TFTP and HTTP), and how the request ended. A Pi that fails here never starts its agent, so this is the only place its problems show. Kept for 30 days." }
        section.card {
            div.bar { h2 { "Last boot attempt per Pi" } span.muted.small { "newest request from each address or serial" } }
            @if summary.is_empty() {
                div.pad { p.muted style="margin:0" { "Nothing yet. If a Pi is booting and nothing appears here, its requests are not reaching this server: check the router's DHCP (next-server and option 43), the TFTP address and that UDP 69 is open." } }
            } @else {
                div.scroll { table.t {
                    tr { th { "Pi" } th { "Address" } th { "Last request" } th { "File" } th { "Result" } th { "Boot progress" } th { "Files OK" } th { "Problems" } }
                    @for c in &summary {
                        tr {
                            td { a href={"/bootlog?q=" (c.key)} { @if c.name.is_empty() { span.mono { (c.key) } } @else { (c.name) " " span.muted.mono { (c.key) } } } }
                            td.mono { (c.ip) }
                            td.muted.small { (local_date(c.last_at)) " (" (age(c.last_at)) ")" }
                            td.mono.small { (c.last_file) }
                            td { (result_badge(&c.last_result)) }
                            td { @match &c.stage { Some(s) => (badge(s.class(), &s.label())), None => span.muted { "-" } } }
                            td { (c.ok) }
                            td { @if c.bad > 0 { span style="color:var(--warn)" { (c.bad) } } @else { "0" } }
                        }
                    }
                } }
            }
        }
        section.card {
            div.bar {
                h2 { "Requests" }
                span.muted.small { "most recent 300" @if !client.is_empty() { " · " (client) } }
            }
            form.pad method="get" action="/bootlog" style="display:flex;gap:12px;align-items:center;flex-wrap:wrap" {
                input type="text" name="q" value=(client) placeholder="serial or address (empty = all)";
                label.check { input type="checkbox" name="problems" value="1" checked[problems]; "Problems only" }
                button.btn type="submit" { "Show" }
            }
            div.scroll { table.t {
                tr { th { "When" } th { "Pi" } th { "Address" } th { "Via" } th { "File" } th { "Bytes" } th { "Result" } th { "Detail" } }
                @for r in &rows {
                    tr {
                        td.muted.small { (local_date(r.at)) }
                        td.mono.small { (r.client()) }
                        td.mono.small { (r.ip) }
                        td.small { (r.via) }
                        td.mono.small { (r.file) }
                        td.small {
                            @if r.result == "sending" && r.total > 0 {
                                (r.bytes) " / " (r.total) " (" (r.bytes * 100 / r.total) "%)"
                            } @else { (r.bytes) }
                        }
                        td { (result_badge(&r.result)) }
                        td.wrap.small { (r.note) }
                    }
                }
                @if rows.is_empty() { tr { td.muted colspan="8" { "No requests match." } } }
            } }
        }
        section.card.pad {
            h2 { "How to read it" }
            ul.small {
                li { b { "sending" } ". The transfer is still running. A Pi 3B+ fetches over TFTP slowly: a 3 MB file can take minutes, the kernel much longer over a WAN." }
                li { b { "size check" } ". The Pi asked only for the size and hung up, as a Pi 3 does for start.elf before reading config.txt. Normal." }
                li { b { "optional" } ". The firmware checks for a file it does not need (autoboot.txt, recovery.elf, bootsig.bin, dt-blob.bin and similar). Informational only." }
                li { b { "Boot progress" } ". How much of what this Pi needs (start file, kernel, first stage, full image) has been sent in its current boot. At 100% the Pi starts Linux; it shows online a little later." }
                li { b { "sent" } ". The file was served. HTTP can only say it was sent, not that the Pi received it." }
                li { b { "not found" } ". The Pi asked for a file the server does not have. A Pi asks for a few optional files, so one or two are normal. A missing kernel or start file is not." }
                li { b { "timeout" } ". The server sent data and the Pi stopped answering. On a Pi 3B+ this usually means a slow or lossy link, or replies coming from another address than the one the Pi was told (set the TFTP address to the next-server address)." }
                li { b { "aborted" } ". The Pi cancelled the transfer midway." }
                li { "No rows at all while a Pi boots means the requests are not arriving: DHCP next-server (option 66) and option 43 (Raspberry Pi Boot), UDP 69 reachable, and the Pi 3B+ needs to boot with no SD card, or with one that has no boot files." }
            }
        }
    };
    let body = html! {
        (body)
        script { (maud::PreEscaped("setTimeout(()=>{if(!document.querySelector('input:focus'))location.reload()},5000)")) }
    };
    Ok(shell(
        "Boot log",
        &nav(&state, &user.username, "bootlog"),
        q.msg.as_deref(),
        body,
    )
    .into_response())
}
