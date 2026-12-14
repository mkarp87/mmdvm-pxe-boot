//! What RemoteTerm's `/api/display/feed` returns.

use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq)]
pub struct Message {
    pub id: i64,
    pub time: String,
    pub channel: String,
    pub sender: String,
    pub text: String,
    pub path: String,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct Activity {
    pub channel: String,
    pub count: u32,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct Feed {
    pub time: String,
    pub radio_connected: bool,
    pub messages: Vec<Message>,
    pub activity: Vec<Activity>,
    pub heard: Vec<String>,
}

/// The request path for these settings.
pub fn path(include_direct: bool, timezone: &str) -> String {
    let mut path = format!("/api/display/feed?limit=12&include_direct={include_direct}");
    let tz = timezone.trim();
    if !tz.is_empty() {
        path.push_str("&tz=");
        for b in tz.bytes() {
            if b.is_ascii_alphanumeric() || b"/_-".contains(&b) {
                path.push(b as char);
            } else {
                path.push_str(&format!("%{b:02X}"));
            }
        }
    }
    path
}

#[cfg(test)]
mod tests {
    #[test]
    fn query() {
        assert_eq!(
            super::path(false, "Etc/GMT+5"),
            "/api/display/feed?limit=12&include_direct=false&tz=Etc/GMT%2B5"
        );
    }
}
