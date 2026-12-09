//! Local admin accounts, sessions and login.

use std::net::SocketAddr;

use anyhow::Result;
use argon2::password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use axum::extract::{ConnectInfo, Form, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Redirect, Response};
use maud::html;
use serde::Deserialize;

use super::layout::bare_page;
use crate::db::{now, User};
use crate::{client_ip, AppState};

pub const COOKIE: &str = "dmrboot_session";
const SESSION_TTL: i64 = 12 * 3600;

pub fn random_token(bytes: usize) -> String {
    use rand::Rng;
    let mut b = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// Readable random string from an unambiguous alphabet, e.g. for passwords and OTPs.
pub fn random_code(len: usize) -> String {
    use rand::Rng;
    const A: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZabcdefghjkmnpqrstvwxyz";
    let mut b = vec![0u8; len];
    rand::rng().fill_bytes(&mut b);
    b.iter()
        .map(|x| A[(*x as usize) % A.len()] as char)
        .collect()
}

pub fn hash_password(pw: &str) -> Result<String> {
    Argon2::default()
        .hash_password(pw.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hash: {e}"))
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(h) => Argon2::default().verify_password(pw.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

/// First start: create the admin account from env, or with a random password
/// written to `<data>/initial-admin-password.txt` (and the log).
pub fn bootstrap_admin(state: &AppState) -> Result<()> {
    if state.db.user_count()? > 0 {
        return Ok(());
    }
    let user = std::env::var("DMRBOOT_ADMIN_USER").unwrap_or_else(|_| "admin".into());
    let (pw, generated) = match std::env::var("DMRBOOT_ADMIN_PASSWORD") {
        Ok(p) if p.len() >= 10 => (p, false),
        Ok(_) => anyhow::bail!("DMRBOOT_ADMIN_PASSWORD must be at least 10 characters"),
        Err(_) => (random_code(16), true),
    };
    state.db.add_user(&user, &hash_password(&pw)?)?;
    state.db.audit("system", "admin created", &user);
    if generated {
        let path = state.data_dir.join("initial-admin-password.txt");
        std::fs::write(&path, format!("{user}\n{pw}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        tracing::warn!(
            "created admin user '{user}' with a generated password; it is in {} (delete the file after logging in)",
            path.display()
        );
    }
    Ok(())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Extractor for a logged-in admin. Redirects to the login page otherwise.
pub struct Admin(pub User);

impl FromRequestParts<AppState> for Admin {
    type Rejection = Redirect;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = cookie_value(&parts.headers, COOKIE).ok_or(Redirect::to("/login"))?;
        state
            .db
            .session_user(&token)
            .map(Admin)
            .ok_or(Redirect::to("/login"))
    }
}

pub async fn login_page() -> Response {
    login_form(None).into_response()
}

fn login_form(error: Option<&str>) -> maud::Markup {
    bare_page(
        "Sign in",
        html! {
            form.card.login method="post" action="/login" {
                div.brand { "ENDPOINT BOOT" }
                h1 { "Sign in" }
                @if let Some(e) = error { p.notice.err { (e) } }
                label.field { span { "Username" } input type="text" name="username" autocomplete="username" required autofocus; }
                label.field { span { "Password" } input type="password" name="password" autocomplete="current-password" required; }
                button.btn.primary type="submit" { "Sign in" }
            }
        },
    )
}

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(f): Form<LoginForm>,
) -> Response {
    let ip = client_ip(&state, &headers, peer);
    {
        let mut m = state
            .login_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((n, at)) = m.get(&ip) {
            if *n >= 5 && now() - at < 300 {
                return login_form(Some("Too many failed attempts. Wait five minutes."))
                    .into_response();
            }
            if now() - at >= 300 {
                m.remove(&ip);
            }
        }
    }
    let user = state.db.user_by_name(f.username.trim()).ok().flatten();
    let ok = user
        .as_ref()
        .map(|u| verify_password(&f.password, &u.pw_hash))
        .unwrap_or(false);
    if !ok {
        let mut m = state
            .login_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let e = m.entry(ip).or_insert((0, now()));
        e.0 += 1;
        e.1 = now();
        drop(m);
        state.db.audit(&f.username, "login failed", &ip.to_string());
        return login_form(Some("Wrong username or password.")).into_response();
    }
    let user = user.unwrap_or_else(|| unreachable!());
    let token = random_token(32);
    if state
        .db
        .create_session(&token, user.id, SESSION_TTL)
        .is_err()
    {
        return login_form(Some("Could not start a session.")).into_response();
    }
    state
        .login_failures
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&ip);
    state.db.audit(&user.username, "login", &ip.to_string());
    let secure = if state.cookie_secure { "; Secure" } else { "" };
    let cookie = format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_TTL}{secure}"
    );
    ([(header::SET_COOKIE, cookie)], Redirect::to("/devices")).into_response()
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(t) = cookie_value(&headers, COOKIE) {
        state.db.delete_session(&t);
    }
    let cookie = format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    ([(header::SET_COOKIE, cookie)], Redirect::to("/login")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a hash"));
    }

    #[test]
    fn codes() {
        assert_eq!(random_code(8).len(), 8);
        assert_eq!(random_token(16).len(), 32);
    }
}
