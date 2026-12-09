//! Telegram alerts (optional). Sent in the background; failures are only logged.

use crate::AppState;

pub fn telegram(state: &AppState, text: String) {
    let token = state.db.setting_or("telegram_token", "");
    let chat = state.db.setting_or("telegram_chat", "");
    if token.is_empty() || chat.is_empty() {
        return;
    }
    tokio::task::spawn_blocking(move || {
        if let Err(e) = send(&token, &chat, &text) {
            tracing::warn!("telegram alert failed: {e}");
        }
    });
}

pub fn send(token: &str, chat: &str, text: &str) -> anyhow::Result<()> {
    let url = format!("https://api.telegram.org/bot{token}/sendMessage");
    let body =
        serde_json::json!({ "chat_id": chat, "text": text, "disable_web_page_preview": true });
    ureq::post(&url)
        .header("Content-Type", "application/json")
        .send(body.to_string())?;
    Ok(())
}
