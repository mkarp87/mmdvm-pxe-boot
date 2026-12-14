//! Page shell, styles and small view helpers (dark NOC style).

use dmrboot_core::wire::LinkState;
use maud::{html, Markup, PreEscaped, DOCTYPE};

use crate::db::now;

pub const CSS: &str = r#"
:root{--bg:#0B0F14;--side:#0A0D12;--panel:#121821;--line:#243041;--line2:#1B2430;--field:#2F3E54;
--text:#E6EDF5;--soft:#C3CEDC;--muted:#8FA0B5;--accent:#38BDF8;--accent2:#7DD3FC;--ink:#06141F;
--ok:#4ADE80;--okbg:#0F2A1B;--warn:#FBBF24;--warnbg:#2E2410;--err:#F87171;--errbg:#331517;--info:#7DD3FC;--infobg:#0E2433;
--mono:'JetBrains Mono',ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--text);font:14px/1.45 Inter,system-ui,-apple-system,Segoe UI,sans-serif}
a{color:var(--accent)}a:hover{color:var(--accent2)}
.app{display:flex;flex-wrap:wrap;min-height:100vh}
.side{flex:1 1 220px;max-width:240px;background:var(--side);border-right:1px solid var(--line2);padding:20px 12px;display:flex;flex-direction:column;gap:4px}
.brand{font-family:var(--mono);font-size:13px;color:var(--accent);letter-spacing:.08em}
.side .who{font-size:12px;color:var(--muted);margin:4px 0 14px}
.side nav a{display:flex;justify-content:space-between;align-items:center;padding:9px 12px;border-radius:6px;color:var(--soft);text-decoration:none}
.side nav a.on{background:#121A26;color:var(--accent);font-weight:600}
.side nav a:hover{background:#101722}
.side .foot{margin-top:auto;padding:16px 12px 0;font-family:var(--mono);font-size:12px;color:var(--muted);display:flex;flex-direction:column;gap:6px}
.side form{margin:0}
.main{flex:999 1 560px;min-width:0;padding:28px 40px 48px;display:flex;flex-direction:column;gap:22px}
@media (max-width:700px){.main{padding:20px 16px}.side{max-width:none}}
.crumb{font-family:var(--mono);font-size:12px;color:var(--muted)}
h1{margin:0;font-size:28px;font-weight:700}h2{margin:0;font-size:16px;font-weight:600}
.sub{margin:6px 0 0;color:var(--muted)}
.head{display:flex;flex-wrap:wrap;gap:16px;align-items:flex-end;justify-content:space-between}
.row{display:flex;flex-wrap:wrap;gap:16px;align-items:flex-start}
.row>.grow{flex:999 1 520px;min-width:0;display:flex;flex-direction:column;gap:18px}
.row>.aside{flex:1 1 320px;max-width:460px;min-width:0;display:flex;flex-direction:column;gap:18px}
.row>.half{flex:1 1 420px;min-width:0}
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px}
.card.pad,.card .pad{padding:20px;display:flex;flex-direction:column;gap:14px}
.card .bar{display:flex;flex-wrap:wrap;gap:12px;align-items:center;justify-content:space-between;padding:14px 18px;border-bottom:1px solid var(--line)}
.box{border:1px solid var(--field);border-radius:8px;padding:16px;display:flex;flex-direction:column;gap:14px}
.tiles{display:flex;flex-wrap:wrap;gap:16px}
.tile{flex:1 1 170px;background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:14px 18px}
.tile .k{font-family:var(--mono);font-size:11px;letter-spacing:.08em;color:var(--muted)}
.tile .v{font-family:var(--mono);font-size:30px;font-weight:600;margin-top:4px}
.scroll{overflow-x:auto}
table.t{width:100%;border-collapse:collapse}
.t th{text-align:left;padding:10px 14px;font-size:11px;font-weight:600;letter-spacing:.08em;text-transform:uppercase;color:var(--muted);border-bottom:1px solid var(--line);white-space:nowrap}
.t td{padding:11px 14px;border-bottom:1px solid var(--line2);white-space:nowrap;vertical-align:middle}
.t tr:last-child td{border-bottom:0}
.t td.wrap{white-space:normal}
.mono{font-family:var(--mono)}.muted{color:var(--muted)}.small{font-size:12px}
.fp{font-family:var(--mono);font-weight:600;color:var(--warn);letter-spacing:.04em}
.fp.big{font-size:34px}
.badge{display:inline-flex;align-items:center;gap:6px;padding:2px 8px;border-radius:4px;font-size:12px;font-weight:600;background:var(--line2);color:var(--muted)}
.badge::before{content:"";width:6px;height:6px;border-radius:50%;background:currentColor}
.badge.plain::before{display:none}
.badge.ok{background:var(--okbg);color:var(--ok)}.badge.warn{background:var(--warnbg);color:var(--warn)}
.badge.err{background:var(--errbg);color:var(--err)}.badge.info{background:var(--infobg);color:var(--info)}
.notice{margin:0;padding:10px 12px;border-radius:6px;font-size:13px;line-height:1.5}
.notice.warn{background:var(--warnbg);color:var(--warn)}.notice.err{background:var(--errbg);color:var(--err)}
.notice.ok{background:var(--okbg);color:var(--ok)}.notice.info{background:var(--infobg);color:var(--info)}
.btn{display:inline-flex;align-items:center;justify-content:center;padding:10px 16px;min-height:44px;border-radius:6px;border:1px solid var(--field);background:transparent;color:var(--text);font:600 14px Inter,system-ui,sans-serif;text-decoration:none;cursor:pointer}
.btn:hover{border-color:var(--accent);color:var(--text)}
.btn.primary{background:var(--accent);border-color:var(--accent);color:var(--ink)}
.btn.primary:hover{background:var(--accent2)}
.btn.danger{color:var(--err)}.btn.danger:hover{border-color:var(--err)}
.btn.link{border:0;color:var(--soft);font-weight:500}
.actions{display:flex;flex-wrap:wrap;gap:8px;align-items:center}
form.inline{display:inline}
.fields{display:flex;flex-wrap:wrap;gap:14px}
.field{display:block;flex:1 1 200px}.field.s{flex-basis:120px}.field.l{flex-basis:320px}
.field>span{display:block;font-size:12px;color:var(--muted);margin-bottom:6px}
.pad>.field,form>.field,details .field{flex:0 0 auto}
input[type=text],input[type=password],input[type=number],input[type=url],input:not([type]),select,textarea{width:100%;min-height:44px;padding:10px 12px;background:var(--bg);border:1px solid var(--field);border-radius:6px;color:var(--text);font:14px var(--mono)}
select{font-family:Inter,system-ui,sans-serif}
input:focus,select:focus,textarea:focus{outline:2px solid var(--accent);outline-offset:1px}
input[type=file]{color:var(--soft)}
.check{display:flex;align-items:center;gap:10px;font-size:14px}
.check input{accent-color:var(--accent);width:20px;height:20px}
pre.code{margin:0;padding:12px;background:var(--bg);border:1px solid var(--line2);border-radius:6px;font:12px/1.55 var(--mono);color:var(--soft);white-space:pre-wrap;word-break:break-all;max-height:420px;overflow:auto}
.lbl{font-family:var(--mono);font-size:11px;letter-spacing:.08em;color:var(--muted);text-transform:uppercase}
.checks div{display:flex;gap:10px;align-items:flex-start;font-size:13px;line-height:1.4}
details summary{cursor:pointer;color:var(--soft)}
.login{max-width:380px;margin:12vh auto;padding:28px;display:flex;flex-direction:column;gap:16px}
.flash{position:sticky;top:0;z-index:5}
[hidden]{display:none!important}
#devform,form[action="/templates"]{counter-reset:step}
h2.step::before{counter-increment:step;content:counter(step) ". "}
"#;

pub struct Nav {
    pub active: &'static str,
    pub user: String,
    pub pending: usize,
}

pub fn bare_page(title: &str, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · Endpoint Boot" }
                style { (PreEscaped(CSS)) }
            }
            body { (body)
                script { (PreEscaped(r#"document.querySelectorAll('time[data-local-ts]').forEach(function(t){var d=new Date(Number(t.dataset.localTs)*1000);if(!isNaN(d.getTime())){t.title=d.toISOString();t.textContent=d.toLocaleString(undefined,{year:'numeric',month:'short',day:'numeric',hour:'numeric',minute:'2-digit',second:'2-digit',timeZoneName:'short'});}});"#)) }
                // Show only the settings of the chosen device role. Hidden fields are still saved.
                script { (PreEscaped(r#"var role=document.querySelector('select[name=role]');if(role){var show=function(){document.querySelectorAll('[data-roles]').forEach(function(e){e.hidden=e.dataset.roles.split(' ').indexOf(role.value)<0;});};role.addEventListener('change',show);show();}"#)) }
            }
        }
    }
}

pub fn shell(title: &str, nav: &Nav, flash: Option<&str>, body: Markup) -> Markup {
    let items: [(&str, &str, &str); 11] = [
        ("devices", "/devices", "Devices"),
        ("groups", "/groups", "Groups"),
        ("heard", "/heard", "Last heard"),
        ("templates", "/templates", "Defaults template"),
        ("enrollment", "/enrollment", "Enrollment & SD images"),
        ("firmware", "/firmware", "Modem firmware"),
        ("images", "/images", "Boot images"),
        ("bootlog", "/bootlog", "Boot log"),
        ("settings", "/settings", "Site settings"),
        ("users", "/users", "Users"),
        ("audit", "/audit", "Audit log"),
    ];
    bare_page(
        title,
        html! {
            div.app {
                aside.side {
                    div style="padding:4px 12px" {
                        div.brand { "ENDPOINT BOOT" }
                        div.who { "v" (env!("CARGO_PKG_VERSION")) " · " (nav.user) }
                    }
                    nav {
                        @for (key, href, label) in items.iter().filter(|i| !i.0.is_empty()) {
                            a.on[nav.active == *key] href=(href) {
                                (label)
                                @if *key == "devices" && nav.pending > 0 {
                                    span.badge.warn.plain.mono { (nav.pending) }
                                }
                            }
                        }
                    }
                    div.foot {
                        form method="post" action="/logout" { button.btn.link type="submit" { "Sign out" } }
                    }
                }
                main.main {
                    @if let Some(f) = flash {
                        p.notice.info.flash role="status" { (f) }
                    }
                    (body)
                }
            }
        },
    )
}

pub fn age(ts: i64) -> String {
    let d = now() - ts;
    if d < 0 {
        return "just now".into();
    }
    match d {
        0..=59 => format!("{d} s ago"),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} hr ago", d / 3600),
        _ => format!("{} days ago", d / 86_400),
    }
}

pub fn until(ts: i64) -> String {
    let d = (ts - now()).max(0);
    format!("{}:{:02}", d / 60, d % 60)
}

pub fn date(ts: i64) -> String {
    // UTC date and time without pulling in a date crate.
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

pub fn local_date(ts: i64) -> Markup {
    html! { time data-local-ts=(ts) { (date(ts)) } }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Compact UTC stamp for ids and suggested versions: 20261206-121530.
pub fn stamp(ts: i64) -> String {
    let (y, m, d) = civil_from_days(ts.div_euclid(86_400));
    let s = ts.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        s / 3600,
        (s % 3600) / 60,
        s % 60
    )
}

pub fn duration(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

pub fn bytes(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

pub fn link_badge(l: LinkState) -> Markup {
    let class = match l {
        LinkState::Linked => "ok",
        LinkState::Reconnecting | LinkState::Starting => "warn",
        LinkState::Down => "err",
        LinkState::Disabled => "",
    };
    html! { span class={"badge " (class)} { (l.label()) } }
}

pub fn badge(class: &str, text: &str) -> Markup {
    html! { span class={"badge " (class)} { (text) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01 00:00 UTC");
        assert_eq!(date(1_796_549_353), "2026-12-06 09:29 UTC");
    }
}
