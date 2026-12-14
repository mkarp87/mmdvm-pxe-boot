//! Admin web UI.

mod access_ui;
pub mod auth;
mod bootlog;
mod devices;
pub(crate) mod eeprom;
mod enrollment;
mod firmware;
mod form;
mod groups;
mod heard;
mod images;
pub mod layout;
mod settings;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use maud::html;
use serde::Deserialize;

use crate::AppState;
use layout::Nav;

pub fn routes(_state: AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/devices") }))
        .route("/login", get(auth::login_page).post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/devices", get(devices::list))
        .route("/devices/{id}", get(devices::show).post(devices::save))
        .route("/devices/{id}/reject", post(devices::reject))
        .route("/devices/{id}/import-pistar", post(devices::import_pistar))
        .route("/devices/{id}/delete", post(devices::delete))
        .route("/devices/{id}/command", post(devices::command))
        .route("/devices/{id}/replace", post(devices::replace))
        .route("/devices/{id}/sd", get(devices::sd_image))
        .route(
            "/templates",
            get(settings::template_page).post(settings::template_save),
        )
        .route("/enrollment", get(enrollment::page).post(enrollment::save))
        .route("/enrollment/networks", post(enrollment::add_network))
        .route(
            "/enrollment/networks/remove",
            post(enrollment::remove_network),
        )
        .route("/enrollment/unblock", post(enrollment::unblock))
        .route("/enrollment/sd", post(enrollment::save_sd))
        .route("/sd/universal", get(enrollment::universal_sd))
        .route("/sd/pi3-netboot", get(enrollment::pi3_netboot_card))
        .route("/eeprom", get(eeprom::page))
        .route("/eeprom/build", post(eeprom::build))
        .route("/devices/{id}/eeprom-expect", post(eeprom::expect))
        .route("/devices/{id}/eeprom-stage", post(eeprom::stage))
        .route("/firmware", get(firmware::page))
        .route("/firmware/upload", post(firmware::upload))
        .route("/firmware/fetch", post(firmware::fetch))
        .route("/firmware/delete", post(firmware::delete))
        .route("/firmware/flash", post(firmware::flash))
        .route("/firmware/maintenance", post(firmware::maintenance))
        .route("/firmware/profiles", post(firmware::save_profile))
        .route("/firmware/profiles/delete", post(firmware::delete_profile))
        .route("/images", get(images::page))
        .route("/images/upload", post(images::upload))
        .route("/images/active", post(images::set_active))
        .route("/images/delete", post(images::delete))
        .route("/images/build", post(images::build))
        .route("/images/check", post(images::check))
        .route("/groups", get(groups::page).post(groups::add))
        .route("/groups/{id}", post(groups::save))
        .route("/images/builder-route", post(images::builder_route))
        .route("/images/builder-remove", post(images::builder_remove))
        .route("/images/builder-token", post(images::builder_token))
        .route("/images/builds/{id}", get(images::build_page))
        .route("/images/builds/{id}/log", get(images::build_log))
        .route("/images/builds/{id}/cancel", post(images::cancel))
        .route("/settings", get(settings::page).post(settings::save))
        .route("/settings/telegram-test", post(settings::telegram_test))
        .route("/settings/unifi", post(settings::save_unifi))
        .route("/settings/clear-logs", post(settings::clear_logs))
        .route("/settings/ssh", post(access_ui::save_site))
        .route("/settings/time", post(access_ui::save_time))
        .route("/settings/radioid", post(access_ui::save_radioid))
        .route("/settings/radioid/update", post(access_ui::update_radioid))
        .route("/settings/radioid/upload", post(access_ui::upload_radioid))
        .route("/devices/{id}/ssh", post(access_ui::save_device))
        .route("/devices/{id}/sd-mode", post(devices::save_sd_mode))
        .route("/devices/{id}/heard", get(heard::device_rows))
        .route("/devices/{id}/logs", get(heard::logs_page))
        .route("/devices/{id}/logs/poll", get(heard::logs_poll))
        .route("/heard", get(heard::page))
        .route("/heard/rows", get(heard::rows_partial))
        .route("/users", get(settings::users))
        .route("/users/add", post(settings::add_user))
        .route("/users/delete", post(settings::delete_user))
        .route("/users/password", post(settings::change_password))
        .route("/bootlog", get(bootlog::page))
        .route("/audit", get(settings::audit))
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        .layer(middleware::from_fn(same_origin))
}

/// Blocks cross-site form posts: a POST must come from this host. Session
/// cookies are also `SameSite=Strict`.
async fn same_origin(req: Request<Body>, next: Next) -> Response {
    if req.method() == Method::POST {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .or_else(|| req.headers().get(header::REFERER))
            .and_then(|v| v.to_str().ok());
        if let Some(o) = origin {
            let o_host = o
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split('/')
                .next()
                .unwrap_or("");
            if o != "null" && !o_host.eq_ignore_ascii_case(host) {
                return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
            }
        }
    }
    next.run(req).await
}

#[derive(Deserialize, Default)]
pub struct Msg {
    pub msg: Option<String>,
}

impl Msg {
    pub fn get(&self) -> Option<&str> {
        self.msg
            .as_deref()
            .map(|m| if m.len() > 300 { &m[..300] } else { m })
    }
}

pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn back(path: &str, msg: &str) -> Response {
    Redirect::to(&format!("{path}?msg={}", enc(msg))).into_response()
}

pub fn nav(state: &AppState, user: &str, active: &'static str) -> Nav {
    let pending = state
        .db
        .devices()
        .map(|d| d.iter().filter(|d| d.is_pending()).count())
        .unwrap_or(0);
    Nav {
        active,
        user: user.to_string(),
        pending,
    }
}

/// Error type for page handlers: renders a plain error page.
pub struct PageError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for PageError {
    fn from(e: E) -> Self {
        PageError(e.into())
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        tracing::error!("admin page error: {:#}", self.0);
        let body = layout::bare_page(
            "Error",
            html! {
                div.card.login {
                    h1 { "Something went wrong" }
                    p.notice.err { (format!("{:#}", self.0)) }
                    a.btn href="/devices" { "Back to devices" }
                }
            },
        );
        (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
    }
}

pub type PageResult = Result<Response, PageError>;
