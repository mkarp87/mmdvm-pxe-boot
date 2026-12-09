//! Boot image sets: build from the UI (via the builder service), check for
//! kernel and program updates, upload, activate, delete.

use std::collections::HashMap;

use axum::extract::{Form, Multipart, Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use dmrboot_core::build::{BuildState, BuildStatus, Pins, Ref, UpstreamInfo};
use maud::{html, Markup, PreEscaped};

use super::auth::Admin;
use super::layout::{age, badge, bytes, duration, local_date, shell};
use super::{back, nav, Msg, PageResult};
use crate::builds::Builds;
use crate::db::now;
use crate::images::{valid_version, Images};
use crate::AppState;

fn short(c: &str) -> &str {
    if c.len() > 10 {
        &c[..10]
    } else {
        c
    }
}

fn state_badge(s: BuildState) -> Markup {
    let class = match s {
        BuildState::Succeeded => "ok",
        BuildState::Running | BuildState::Queued => "warn",
        BuildState::Failed => "err",
        BuildState::Cancelled => "",
    };
    badge(class, s.label())
}

/// Today's date as a version, with a suffix if that one is taken.
fn suggest_version(images: &Images, builds: &[BuildStatus]) -> String {
    let s = super::layout::stamp(now());
    let base = format!("{}.{}.{}", &s[..4], &s[4..6], &s[6..8]);
    let taken = |v: &str| images.dir(v).is_some() || builds.iter().any(|b| b.version == v);
    if !taken(&base) {
        return base;
    }
    (2..100)
        .map(|n| format!("{base}-{n}"))
        .find(|v| !taken(v))
        .unwrap_or(base)
}

/// One row of the updates table: what the active image has, the builder's
/// default and the newest upstream.
fn version_row(name: &str, active: &str, default: &str, latest: Option<&Ref>) -> Markup {
    let newer = latest.is_some_and(|l| !default.is_empty() && l.commit != default);
    html! {
        tr {
            td { (name) }
            td.mono { (if active.is_empty() { "?" } else { short(active) }) }
            td.mono { (short(default)) }
            td.mono.wrap {
                @if let Some(l) = latest {
                    (l.name) br; (short(&l.commit))
                    @if newer { " " (badge("info plain", "newer")) }
                } @else { span.muted { "not checked" } }
            }
        }
    }
}

fn pin_select(name: &str, label: &str, default: &str, latest: &[Ref]) -> Markup {
    html! {
        div.fields {
            label.field {
                span { (label) }
                select name=(name) {
                    option value="" { "Default (" (short(default)) ")" }
                    @for (i, r) in latest.iter().enumerate() {
                        option value=(r.name) { (r.name) @if i == 0 { " (newest)" } " · " (short(&r.commit)) }
                    }
                }
            }
            label.field {
                span { "or another commit, branch or tag" }
                input type="text" name={(name) "_custom"} placeholder="e.g. a full commit hash";
            }
        }
    }
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let images = Images::new(&state.data_dir);
    let list = images.list();
    let active = images.active(&state.db);
    // Active image per type (the MMDVM one is `active` above).
    let is_active = |i: &crate::images::ImageInfo| -> bool {
        let k = i.manifest.kind();
        if k == "mmdvm" {
            active.as_deref() == Some(i.version.as_str())
        } else {
            state.db.setting(&Images::active_key(&k)).as_deref() == Some(i.version.as_str())
        }
    };
    let active_manifest = list
        .iter()
        .find(|i| Some(&i.version) == active.as_ref())
        .map(|i| i.manifest.clone())
        .unwrap_or_default();
    let devices = state.db.devices()?;
    let groups = state.db.groups().unwrap_or_default();
    let pinned = |v: &str| {
        let devs = devices
            .iter()
            .filter(|d| d.image_pin.as_deref() == Some(v))
            .count();
        let gs: Vec<&str> = groups
            .iter()
            .filter(|g| g.image.as_deref() == Some(v))
            .map(|g| g.name.as_str())
            .collect();
        if gs.is_empty() {
            devs.to_string()
        } else {
            format!("{devs} + group {}", gs.join(", "))
        }
    };
    let builds = Builds::new(&state.data_dir);
    let builder = builds.builder();
    let online = builds.builder_online();
    let history = builds.list();
    let running = builds.active();
    let up: UpstreamInfo = builds.upstream().unwrap_or_default();
    let defaults = builder
        .as_ref()
        .map(|b| b.defaults.clone())
        .unwrap_or_default();
    let suggested = suggest_version(&images, &history);
    let all_builders = builds.builders();
    let route = builds.route();
    let has_token = !state
        .db
        .setting_or(crate::builder_api::TOKEN_SETTING, "")
        .is_empty();
    let one = |r: &Option<Ref>| r.clone().into_iter().collect::<Vec<_>>();

    let body = html! {
        div.crumb { "boot-images" }
        div {
            h1 { "Boot images" }
            p.sub { "The RAM-only OS: one kernel and initramfs for Pi 3B+, Pi 4 and Pi 5, plus the Raspberry Pi firmware files." }
        }

        @if let Some(b) = &running {
            p.notice.warn {
                "Building " strong.mono { (b.version) } " (" (b.state.label().to_lowercase()) "). "
                a href={"/images/builds/" (b.id)} { "Watch the log" }
            }
        }

        div.row {
            section.card.pad.half {
                div.head {
                    h2 { "Build a new image" }
                    @if online { (badge("ok", "Builder online")) } @else { (badge("err", "Builder offline")) }
                }
                @if !online {
                    p.notice.warn {
                        "No builder that may take builds is online. Start the local one with "
                        span.mono { "docker compose up -d builder" } ", or a remote builder (see Builders below), and check \"New builds run on\"."
                    }
                }
                @if let Some(b) = &builder {
                    p.muted.small style="margin:0" { "Buildroot " (b.buildroot) " · builder " (b.version) }
                }
                form method="post" action="/images/build" style="display:flex;flex-direction:column;gap:14px" {
                    div.fields {
                        label.field.s { span { "Version" } input type="text" name="version" value=(suggested) required pattern="[A-Za-z0-9._\\-]{1,40}"; }
                    }
                    div.fields {
                        label.field {
                            span { "Image type" }
                            select name="kind" id="kind-select" onchange="mmdvmPins()" {
                                @for r in dmrboot_core::DeviceRole::ALL {
                                    option value=(r.as_str()) { (r.label()) }
                                }
                            }
                        }
                    }
                    p.muted.small style="margin:0" { "Each type holds only its own programs. The MMDVM program versions appear only for the MMDVM type. The analog endpoint type needs a zip of the endpoint source in the builder's endpoint folder (or a GitHub token saved under Site settings)." }
                    (pin_select("kernel", "Kernel (raspberrypi/linux)", &defaults.kernel, &up.kernel_branches))
                    details id="mmdvm-pins" {
                        summary { "MMDVM-Host, gateway and MMDVM-Display versions" }
                        div style="display:flex;flex-direction:column;gap:12px;margin-top:12px" {
                            (pin_select("mmdvmhost", "MMDVM-Host", &defaults.mmdvmhost, &one(&up.mmdvmhost)))
                            (pin_select("dmrgateway", "DMRGateway", &defaults.dmrgateway, &one(&up.dmrgateway)))
                            (pin_select("p25clients", "P25Gateway", &defaults.p25clients, &one(&up.p25clients)))
                            (pin_select("mmdvmdisplay", "MMDVM-Display", &defaults.mmdvmdisplay, &one(&up.mmdvmdisplay)))
                            (pin_select("dstargateway", "DStarGateway", &defaults.dstargateway, &one(&up.dstargateway)))
                            (pin_select("nxdnclients", "NXDNGateway", &defaults.nxdnclients, &one(&up.nxdnclients)))
                            p.notice.warn { "Newer MMDVM-Host or gateway commits can rename settings. If programs fail to start on the test Pi, check their log on its device page." }
                        }
                    }

                    p.muted.small style="margin:0" {
                        "The first build takes an hour or more; later builds reuse the cache and take minutes. "
                        "A different kernel rebuilds only the kernel. Pin one test Pi to the new image before making it active."
                    }
                    div.actions { button.btn.primary type="submit" disabled[!online] { "Start build" } }
                    script { (PreEscaped("function mmdvmPins(){var k=document.getElementById('kind-select').value;document.getElementById('mmdvm-pins').style.display=(k==='mmdvm')?'':'none'}mmdvmPins()")) }
                }
            }

            section.card.pad.half {
                div.head {
                    h2 { "Updates" }
                    form.inline method="post" action="/images/check" { button.btn type="submit" disabled[!online] { "Check for updates" } }
                }
                p.muted.small style="margin:0" {
                    @if up.checked_at > 0 { "Checked " (age(up.checked_at)) "." } @else { "Not checked yet." }
                    " Compares the active image with the builder's defaults and the newest upstream commits."
                }
                @if !up.error.is_empty() { p.notice.err { (up.error) } }
                div.scroll { table.t {
                    tr { th { "Part" } th { "Active image" } th { "Default" } th { "Newest upstream" } }
                    (version_row("Kernel", &active_manifest.kernel, &defaults.kernel, up.kernel_branches.first()))
                    (version_row("MMDVM-Host", &active_manifest.mmdvmhost, &defaults.mmdvmhost, up.mmdvmhost.as_ref()))
                    (version_row("DMRGateway", &active_manifest.dmrgateway, &defaults.dmrgateway, up.dmrgateway.as_ref()))
                    (version_row("P25Gateway", &active_manifest.p25gateway, &defaults.p25clients, up.p25clients.as_ref()))
                    (version_row("MMDVM-Display", &active_manifest.mmdvmdisplay, &defaults.mmdvmdisplay, up.mmdvmdisplay.as_ref()))
                    (version_row("DStarGateway", &active_manifest.dstargateway, &defaults.dstargateway, up.dstargateway.as_ref()))
                    (version_row("NXDNGateway", &active_manifest.nxdngateway, &defaults.nxdnclients, up.nxdnclients.as_ref()))
                } }
                @if up.kernel_branches.len() > 1 {
                    div.lbl { "Kernel branches" }
                    div.small.mono { @for r in &up.kernel_branches { div { (r.name) " " (short(&r.commit)) } } }
                }
            }
        }

        section.card {
            div.bar { h2 { "Builds" } }
            @if history.is_empty() {
                p.pad.muted style="margin:0" { "No builds yet." }
            } @else {
                div.scroll { table.t {
                    tr { th { "Version" } th { "State" } th { "Kernel" } th { "Started" } th { "Took" } th { "By" } th {} }
                    @for b in history.iter().take(15) {
                        tr {
                            td.mono style="font-weight:600" { (b.version) }
                            td { (state_badge(b.state)) }
                            td.mono.small { (if b.pins.kernel.is_empty() { "default" } else { short(&b.pins.kernel) }) }
                            td.muted { @if let Some(s) = b.started_at { (age(s)) } @else { "waiting" } }
                            td.muted {
                                @if let (Some(s), Some(f)) = (b.started_at, b.finished_at) { (duration(f - s)) }
                                @else if let Some(s) = b.started_at { (duration(now() - s)) }
                            }
                            td.mono { (b.requested_by) }
                            td style="text-align:right" { a.btn href={"/images/builds/" (b.id)} { "Log" } }
                        }
                    }
                } }
            }
        }

        section.card.pad {
            h2 { "Builders" }
            @if all_builders.is_empty() {
                p.muted style="margin:0" { "No builder has checked in yet." }
            } @else {
                div.scroll { table.t {
                    tr { th { "Builder" } th { "State" } th { "Buildroot" } th { "Last seen" } th {} }
                    @for b in &all_builders {
                        tr {
                            td.mono { (b.name) @if b.name == "local" { span.muted { " (this server)" } } }
                            td {
                                @if now() - b.at >= 20 { (badge("err plain", "offline")) }
                                @else if let Some(id) = &b.busy { (badge("warn plain", "building")) " " a href={"/images/builds/" (id)} { "log" } }
                                @else { (badge("ok", "idle")) }
                            }
                            td.mono.small { (b.buildroot) }
                            td.muted.small { (age(b.at)) }
                            td {
                                @if now() - b.at >= 60 {
                                    form.inline method="post" action="/images/builder-remove" {
                                        input type="hidden" name="name" value=(b.name);
                                        button.btn.danger type="submit" { "Remove" }
                                    }
                                }
                            }
                        }
                    }
                } }
            }
            form method="post" action="/images/builder-route" style="display:flex;gap:10px;align-items:flex-end;flex-wrap:wrap;margin-top:12px" {
                label.field {
                    span { "New builds run on" }
                    select name="route" {
                        option value="any" selected[route == "any"] { "Any free builder" }
                        option value="local" selected[route == "local"] { "This server only" }
                        option value="remote" selected[route == "remote"] { "Remote builders only" }
                        @for b in all_builders.iter().filter(|b| b.name != "local") {
                            option value=(b.name) selected[route == b.name] { "Only " (b.name) }
                        }
                    }
                }
                button.btn type="submit" { "Save" }
            }
            details style="margin-top:12px" open[!has_token && all_builders.iter().all(|b| b.name == "local")] {
                summary { strong { "Remote builder (another, faster machine)" } }
                p.small { "Run the builder on any machine with Docker that can reach this server's public URL over HTTP. It takes builds from the queue, streams its log here and uploads the finished image. The local builder can keep running too; choose above which one takes new builds." }
                div.actions {
                    form.inline method="post" action="/images/builder-token" {
                        input type="hidden" name="action" value="create";
                        button.btn type="submit" { (if has_token { "Replace the token" } else { "Create a token" }) }
                    }
                    @if has_token {
                        form.inline method="post" action="/images/builder-token" {
                            input type="hidden" name="action" value="remove";
                            button.btn.danger type="submit" { "Remove the token (disables remote builders)" }
                        }
                    }
                }
                p.small { "Click Create a token. You get one command to paste on the other machine (as root, with Docker installed). It downloads the builder from this server, builds it and starts it. No GitHub login needed. Run the same command again later to update it." }
                p.muted.small style="margin:0" { "The first build on a new machine compiles everything (an hour or more); later builds reuse its cache." }
            }
        }

        p.notice.info { "Changing the active image affects every network-booted Pi that is not pinned, on its next reboot. Pin one test device to a new image first, then make it active." }
        section.card {
            div.bar { h2 { "Installed images" } }
            @if list.is_empty() {
                p.pad.muted style="margin:0" { "No image installed yet. Build one above, or upload a .tar.gz below." }
            } @else {
                div.scroll { table.t {
                    tr { th { "Version" } th { "Built" } th { "Kernel" } th { "MMDVM-Host" } th { "Type" } th { "Size" } th { "Pinned devices" } th { "State" } th {} }
                    @for i in &list {
                        tr {
                            td.mono style="font-weight:600" { (i.version) }
                            td.muted { (i.manifest.built) }
                            td.mono.small { (short(&i.manifest.kernel)) }
                            td.mono.small { (short(&i.manifest.mmdvmhost)) }
                            td.small { (dmrboot_core::DeviceRole::parse(&i.manifest.kind()).map(|r| r.label()).unwrap_or("?")) }
                            td { (bytes(i.size)) span.muted { " · " (i.files) " files" } }
                            td.mono { (pinned(&i.version)) }
                            td {
                                @if !i.missing.is_empty() { (badge("err plain", &format!("missing {}", i.missing.join(", ")))) }
                                @else if is_active(i) { (badge("ok", "Active")) }
                                @else { (badge("", "Available")) }
                            }
                            td style="text-align:right" {
                                div.actions style="justify-content:flex-end" {
                                    @if !is_active(i) && i.missing.is_empty() {
                                        form.inline method="post" action="/images/active" { input type="hidden" name="version" value=(i.version); button.btn type="submit" { "Make active" } }
                                        form.inline method="post" action="/images/delete" { input type="hidden" name="version" value=(i.version); button.btn.danger type="submit" { "Delete" } }
                                    }
                                }
                            }
                        }
                    }
                } }
            }
            form.pad method="post" action="/images/upload" enctype="multipart/form-data" {
                div.actions {
                    input type="file" name="file" accept=".gz,.tgz" required aria-label="Image set (.tar.gz)";
                    button.btn type="submit" { "Upload image set" }
                }
                p.muted.small style="margin:0" { "Only needed for images built elsewhere (for example by CI)." }
            }
        }
        @if running.is_some() {
            script { (PreEscaped("setTimeout(()=>{if(!document.querySelector('input:focus,select:focus'))location.reload()},10000)")) }
        }
    };
    Ok(shell(
        "Boot images",
        &nav(&state, &user.username, "images"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn build(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let pick = |k: &str| -> String {
        let custom = f
            .get(&format!("{k}_custom"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if custom.is_empty() {
            f.get(k).map(|s| s.trim().to_string()).unwrap_or_default()
        } else {
            custom
        }
    };
    let version = f
        .get("version")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !valid_version(&version) {
        return Ok(back(
            "/images",
            "Version: letters, digits, dots, dashes or underscores.",
        ));
    }
    let builds = Builds::new(&state.data_dir);
    if !builds.builder_online() {
        return Ok(back(
            "/images",
            "The builder service is offline; start it first.",
        ));
    }
    let pins = Pins {
        kernel: pick("kernel"),
        mmdvmhost: pick("mmdvmhost"),
        dmrgateway: pick("dmrgateway"),
        p25clients: pick("p25clients"),
        mmdvmdisplay: pick("mmdvmdisplay"),
        dstargateway: pick("dstargateway"),
        nxdnclients: pick("nxdnclients"),
        kind: f
            .get("kind")
            .and_then(|k| dmrboot_core::DeviceRole::parse(k))
            .unwrap_or_default(),
    };
    match builds.enqueue(&state.data_dir, &version, pins.clone(), &user.username) {
        Ok(id) => {
            let k = if pins.kernel.is_empty() {
                "default".to_string()
            } else {
                pins.kernel.clone()
            };
            state.db.audit(
                &user.username,
                "started image build",
                &format!("{version} (kernel {k})"),
            );
            Ok(back(
                &format!("/images/builds/{id}"),
                "Build queued. The log updates below.",
            ))
        }
        Err(e) => Ok(back("/images", &format!("Not started: {e}"))),
    }
}

pub async fn builder_route(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let r = f
        .get("route")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let ok = !r.is_empty()
        && r.len() <= 40
        && r.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Ok(back("/images", "Pick a builder."));
    }
    Builds::new(&state.data_dir).set_route(&r)?;
    state.db.audit(&user.username, "set build route", &r);
    Ok(back(
        "/images",
        "Saved. Queued builds go to the chosen builder.",
    ))
}

pub async fn builder_remove(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let name = f
        .get("name")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    match Builds::new(&state.data_dir).remove_builder(&name) {
        Ok(()) => {
            state.db.audit(&user.username, "removed builder", &name);
            Ok(back("/images", &format!("Removed builder {name}.")))
        }
        Err(e) => Ok(back("/images", &format!("Not removed: {e}"))),
    }
}

pub async fn builder_token(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    use crate::builder_api::{token_hash, TOKEN_SETTING};
    if f.get("action").map(String::as_str) == Some("remove") {
        state.db.set_setting(TOKEN_SETTING, "")?;
        state
            .db
            .audit(&user.username, "removed remote builder token", "");
        return Ok(back(
            "/images",
            "Token removed. Remote builders can no longer connect.",
        ));
    }
    let token = crate::admin::auth::random_token(24);
    state.db.set_setting(TOKEN_SETTING, &token_hash(&token))?;
    state
        .db
        .audit(&user.username, "created remote builder token", "");
    let mut url = state.public_url();
    if url.is_empty() {
        url = "http://THIS-SERVER:8082".into();
    }
    Ok(back(
        "/images",
        &format!("Copy this command now (shown once) and paste it on the other machine as root: T={token}; curl -fsSL -H \"Authorization: Bearer $T\" {url}/builder-api/setup | T=$T sh   Any older token stops working."),
    ))
}

pub async fn check(State(state): State<AppState>, Admin(user): Admin) -> PageResult {
    Builds::new(&state.data_dir).request_check()?;
    state
        .db
        .audit(&user.username, "checked for image updates", "");
    // The builder answers within a few seconds.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    Ok(back(
        "/images",
        "Checked for updates. Reload in a few seconds if the table has not changed.",
    ))
}

pub async fn build_page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<String>,
    Query(q): Query<Msg>,
) -> PageResult {
    let builds = Builds::new(&state.data_dir);
    let Some(b) = builds.get(&id) else {
        return Ok(back("/images", "No such build."));
    };
    let log = builds.log_tail(&id, 96 * 1024);
    let live = !b.state.finished();
    let pin = |p: &str| {
        if p.is_empty() {
            "default".to_string()
        } else {
            p.to_string()
        }
    };
    let body = html! {
        div.crumb { a href="/images" style="text-decoration:none" { "boot-images" } " / build " (b.version) }
        div.head {
            div {
                h1 { "Build " (b.version) }
                p.sub {
                    "Requested by " (b.requested_by)
                    @if let Some(s) = b.started_at { " · started " (local_date(s)) }
                    @if let (Some(s), Some(f)) = (b.started_at, b.finished_at) { " · took " (duration(f - s)) }
                    @else if let Some(s) = b.started_at { " · running for " (duration(now() - s)) }
                }
            }
            div.actions {
                (state_badge(b.state))
                @if live {
                    form.inline method="post" action={"/images/builds/" (b.id) "/cancel"} { button.btn.danger type="submit" { "Cancel build" } }
                }
            }
        }
        @if live {
            @if let Some(pr) = builds.progress(&id) {
                section.card.pad {
                    div style="display:flex;justify-content:space-between;gap:12px" {
                        strong { (pr.percent) "%" }
                        span.muted { (pr.stage) @if let Some(e) = pr.eta_secs { " · about " (duration(e)) " left" } @else { " · estimate appears once packages start finishing" } }
                    }
                    div style="height:10px;background:var(--line,#ddd);border-radius:5px;margin-top:8px;overflow:hidden" {
                        div style={"height:100%;background:var(--accent,#2a7);width:" (pr.percent) "%"} {}
                    }
                    p.muted.small style="margin:8px 0 0" { "Rough: the kernel is the biggest single piece, and packages already built in an earlier build are skipped." }
                }
            }
        }
        @if !b.message.is_empty() {
            p class={"notice " (match b.state { BuildState::Failed => "err", BuildState::Succeeded => "ok", _ => "info" })} { (b.message) }
        }
        @if b.state == BuildState::Succeeded {
            p.notice.info { "Next: pin one test Pi to " span.mono { (b.version) } " on its device page, reboot it and check it, then make the image active on Boot images." }
        }
        section.card.pad {
            h2 { "Versions" }
            div.small.mono style="display:flex;flex-direction:column;gap:4px" {
                div { span.muted { "kernel      " } (pin(&b.pins.kernel)) }
                @if b.pins.kind == dmrboot_core::DeviceRole::Mmdvm {
                    div { span.muted { "MMDVM-Host  " } (pin(&b.pins.mmdvmhost)) }
                    div { span.muted { "DMRGateway  " } (pin(&b.pins.dmrgateway)) }
                    div { span.muted { "P25Gateway  " } (pin(&b.pins.p25clients)) }
                    div { span.muted { "MMDVM-Display  " } (pin(&b.pins.mmdvmdisplay)) }
                    div { span.muted { "DStarGateway  " } (pin(&b.pins.dstargateway)) }
                    div { span.muted { "NXDNGateway  " } (pin(&b.pins.nxdnclients)) }
                }
                div { span.muted { "Image type  " } (b.pins.kind.label()) }
            }
        }
        section.card.pad {
            div.head {
                h2 { "Log" @if live { " (updates every 5 s)" } }
                @if builds.log_path(&id).is_some() { a.btn href={"/images/builds/" (b.id) "/log"} { "Download full log" } }
            }
            pre.code #log style="max-height:640px" { (if log.is_empty() { "Waiting for the builder to start..." } else { log.as_str() }) }
        }
        script { (PreEscaped("var l=document.getElementById('log');l.scrollTop=l.scrollHeight;")) }
        @if live { script { (PreEscaped("setTimeout(()=>location.reload(),5000)")) } }
    };
    Ok(shell(
        &format!("Build {}", b.version),
        &nav(&state, &user.username, "images"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn build_log(
    State(state): State<AppState>,
    Admin(_user): Admin,
    Path(id): Path<String>,
) -> PageResult {
    let builds = Builds::new(&state.data_dir);
    let Some(p) = builds.log_path(&id) else {
        return Ok(back("/images", "No log for that build."));
    };
    let data = tokio::fs::read(p).await?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"build-{id}.log\""),
            ),
        ],
        data,
    )
        .into_response())
}

pub async fn cancel(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<String>,
) -> PageResult {
    Builds::new(&state.data_dir).cancel(&id)?;
    state.db.audit(&user.username, "cancelled image build", &id);
    Ok(back(&format!("/images/builds/{id}"), "Cancelling."))
}

pub async fn upload(
    State(state): State<AppState>,
    Admin(user): Admin,
    mut mp: Multipart,
) -> PageResult {
    while let Some(field) = mp.next_field().await? {
        if field.name() != Some("file") {
            continue;
        }
        let data = field.bytes().await?;
        let dir = state.data_dir.clone();
        let res =
            tokio::task::spawn_blocking(move || Images::new(&dir).install_tar_gz(&data)).await?;
        return Ok(match res {
            Ok(v) => {
                state.db.audit(&user.username, "installed boot image", &v);
                back("/images", &format!("Installed image {v}."))
            }
            Err(e) => back("/images", &format!("Upload refused: {e:#}")),
        });
    }
    Ok(back("/images", "No file received."))
}

pub async fn set_active(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let v = f.get("version").cloned().unwrap_or_default();
    let images = Images::new(&state.data_dir);
    let Some(info) = images.list().into_iter().find(|i| i.version == v) else {
        return Ok(back("/images", "No such image."));
    };
    let kind = info.manifest.kind();
    state.db.set_setting(&Images::active_key(&kind), &v)?;
    state.db.audit(
        &user.username,
        "activated boot image",
        &format!("{v} ({kind})"),
    );
    Ok(back(
        "/images",
        &format!("{v} is the active {kind} image. Unpinned Pis with that role use it on their next reboot."),
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let v = f.get("version").cloned().unwrap_or_default();
    let images = Images::new(&state.data_dir);
    let actives: Vec<String> = dmrboot_core::DeviceRole::ALL
        .iter()
        .filter_map(|r| state.db.setting(&Images::active_key(r.as_str())))
        .chain(images.active(&state.db))
        .collect();
    if actives.iter().any(|a| a == &v) {
        return Ok(back("/images", "An active image cannot be deleted."));
    }
    if state
        .db
        .groups()?
        .iter()
        .any(|g| g.image.as_deref() == Some(v.as_str()))
    {
        return Ok(back(
            "/images",
            "A device group uses that image; change the group first.",
        ));
    }
    if state
        .db
        .devices()?
        .iter()
        .any(|d| d.image_pin.as_deref() == Some(v.as_str()))
    {
        return Ok(back(
            "/images",
            "Devices are pinned to that image; unpin them first.",
        ));
    }
    images.delete(&v)?;
    state.db.audit(&user.username, "deleted boot image", &v);
    Ok(back("/images", "Deleted."))
}
