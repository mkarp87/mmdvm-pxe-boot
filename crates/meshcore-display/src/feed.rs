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
    /// How many minutes `activity` covers. An older RemoteTerm leaves it out
    /// and always counts 15.
    #[serde(default)]
    pub window_minutes: Option<u32>,
}

/// The request path for these settings.
pub fn path(include_direct: bool, timezone: &str, window_minutes: u32) -> String {
    let window = window_minutes.clamp(1, 1440);
    let mut path =
        format!("/api/display/feed?limit=12&include_direct={include_direct}&window={window}");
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
            super::path(false, "Etc/GMT+5", 15),
            "/api/display/feed?limit=12&include_direct=false&window=15&tz=Etc/GMT%2B5"
        );
        assert!(super::path(true, "", 480).ends_with("&window=480"));
        assert!(super::path(true, "", 0).ends_with("&window=1"));
    }
}
