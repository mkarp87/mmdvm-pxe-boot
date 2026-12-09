//! Image builds requested from the admin UI and run by the builder service.
//!
//! The two containers share the boot server's data folder. Everything goes
//! through files under `<data>/builds/`:
//!
//! - `queue/<id>.json`   a [`BuildRequest`] written by the server
//! - `<id>.status.json`  [`BuildStatus`], written by the builder
//! - `<id>.log`          the build output
//! - `<id>.cancel`       present = the admin asked to cancel
//! - `check.request`     present = the admin asked for an upstream check
//! - `upstream.json`     [`UpstreamInfo`], written by the builder
//! - `builder.json`      [`BuilderInfo`], the builder's heartbeat

use serde::{Deserialize, Serialize};

pub const BUILDS_DIR: &str = "builds";
pub const QUEUE_DIR: &str = "queue";

/// Upstream repositories that can be pinned per build.
pub const KERNEL_REPO: &str = "https://github.com/raspberrypi/linux";
pub const MMDVMHOST_REPO: &str = "https://github.com/g4klx/MMDVMHost";
pub const DMRGATEWAY_REPO: &str = "https://github.com/g4klx/DMRGateway";
pub const P25CLIENTS_REPO: &str = "https://github.com/g4klx/P25Clients";
pub const MMDVMDISPLAY_REPO: &str = "https://github.com/g4klx/MMDVM-Display";
pub const DSTARGATEWAY_REPO: &str = "https://github.com/g4klx/DStarGateway";
pub const NXDNCLIENTS_REPO: &str = "https://github.com/g4klx/NXDNClients";

/// Commit pins for one build. An empty field means the default pin of the
/// builder (Buildroot's kernel, the commits in `os/external`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Pins {
    pub kernel: String,
    pub mmdvmhost: String,
    pub dmrgateway: String,
    pub p25clients: String,
    pub mmdvmdisplay: String,
    pub dstargateway: String,
    pub nxdnclients: String,
    /// What the image is for: only that role's programs go in.
    pub kind: crate::model::DeviceRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildRequest {
    pub id: String,
    pub version: String,
    /// What the admin chose; refs (branch names) are resolved to commits by
    /// the builder before the build starts.
    pub pins: Pins,
    pub requested_by: String,
    pub requested_at: i64,
    /// GitHub token for the private analog endpoint repository. Never
    /// stored in the queue: the server adds it when a remote builder claims
    /// the request.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub endpoint_token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl BuildState {
    pub fn label(self) -> &'static str {
        match self {
            BuildState::Queued => "Queued",
            BuildState::Running => "Running",
            BuildState::Succeeded => "Succeeded",
            BuildState::Failed => "Failed",
            BuildState::Cancelled => "Cancelled",
        }
    }
    pub fn finished(self) -> bool {
        matches!(
            self,
            BuildState::Succeeded | BuildState::Failed | BuildState::Cancelled
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildStatus {
    pub id: String,
    pub version: String,
    pub state: BuildState,
    /// Commits actually used (resolved).
    #[serde(default)]
    pub pins: Pins,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub requested_by: String,
    /// Name of the builder running it ("local" or a remote builder).
    #[serde(default)]
    pub builder: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BuilderInfo {
    /// Unix seconds; the builder rewrites this every few seconds.
    pub at: i64,
    pub version: String,
    pub buildroot: String,
    /// The default pins (full commits).
    pub defaults: Pins,
    pub busy: Option<String>,
    /// "local" for the builder next to the server, otherwise the remote
    /// builder's name.
    #[serde(default)]
    pub name: String,
}

/// The server's answer to a remote builder's heartbeat.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BuilderReply {
    /// The admin pressed "Check for updates".
    #[serde(default)]
    pub check: bool,
    /// Builds the admin cancelled.
    #[serde(default)]
    pub cancel: Vec<String>,
}

/// Which builder takes new builds: `any`, `local`, or a remote builder's name.
pub const ROUTE_FILE: &str = "route.txt";

/// Whether a builder called `name` may take new builds under `route`.
pub fn route_allows(route: &str, name: &str) -> bool {
    let r = route.trim();
    r.is_empty() || r == "any" || r == name || (r == "remote" && name != "local")
}

/// File name of a builder's heartbeat in the builds folder.
pub fn builder_file(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if safe.is_empty() || safe == "local" {
        "builder.json".into()
    } else {
        format!("builder-{safe}.json")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Ref {
    pub name: String,
    pub commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpstreamInfo {
    pub checked_at: i64,
    /// Newest Raspberry Pi kernel branches (`rpi-X.Y.y`), newest first.
    pub kernel_branches: Vec<Ref>,
    pub mmdvmhost: Option<Ref>,
    pub dmrgateway: Option<Ref>,
    pub p25clients: Option<Ref>,
    pub mmdvmdisplay: Option<Ref>,
    pub dstargateway: Option<Ref>,
    pub nxdnclients: Option<Ref>,
    #[serde(default)]
    pub error: String,
}

/// A full 40-character commit hash.
pub fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Branch or tag names the builder may look up (no options, no paths).
pub fn is_ref_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && !s.starts_with('-')
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/'))
}

/// A pin field is valid when empty (default), a full commit, or a ref name.
pub fn valid_pin(s: &str) -> bool {
    s.is_empty() || is_commit(s) || is_ref_name(s)
}

/// Sorts `rpi-6.12.y`-style names newest first; other names go last.
pub fn sort_kernel_branches(refs: &mut [Ref]) {
    fn key(name: &str) -> (u32, u32) {
        let v = name.trim_start_matches("rpi-").trim_end_matches(".y");
        let mut it = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        (it.next().unwrap_or(0), it.next().unwrap_or(0))
    }
    refs.sort_by_key(|r| std::cmp::Reverse(key(&r.name)));
}

/// How far a running build is, worked out from its log. Rough: the kernel
/// and a few big packages count for more than small ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// 0 to 99 while running.
    pub percent: u32,
    pub stage: String,
    /// Seconds left, once enough of the main step is done to tell.
    pub eta_secs: Option<i64>,
}

fn package_weight(name: &str) -> u64 {
    match name {
        "linux" => 60,
        "python3" | "host-python3" | "libopenssl" | "host-libopenssl" => 6,
        "tcl" | "host-tcl" | "ncurses" | "host-ncurses" => 3,
        _ => 1,
    }
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Reads the markers the builder script prints: `=== N/4 title ===`,
/// `@@time <unix>` after each, `@@todo <package names>` before the main
/// step, and Buildroot's `>>> name version Installing ...` lines.
pub fn build_progress<'a>(lines: impl Iterator<Item = &'a str>, now: i64) -> Progress {
    let mut step = 0u32;
    let mut title = String::from("Starting");
    let mut step_time: Option<i64> = None;
    let mut todo: Vec<String> = Vec::new();
    let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
    for raw in lines {
        if !(raw.starts_with("===") || raw.starts_with("@@") || raw.contains(">>> ")) {
            continue;
        }
        let l = strip_ansi(raw);
        if let Some(rest) = l.strip_prefix("=== ") {
            if let Some((n, t)) = rest.split_once(' ') {
                if let Some((a, _)) = n.split_once('/') {
                    if let Ok(a) = a.parse::<u32>() {
                        step = a;
                        title = t.trim_end_matches(" ===").trim().to_string();
                        step_time = None;
                    }
                }
            }
        } else if let Some(t) = l.strip_prefix("@@time ") {
            if step > 0 {
                step_time = t.trim().parse().ok();
            }
        } else if let Some(t) = l.strip_prefix("@@todo") {
            todo = t.split_whitespace().map(str::to_string).collect();
        } else if let Some(rest) = l.trim_start().strip_prefix(">>> ") {
            let mut w = rest.split_whitespace();
            let name = w.next().unwrap_or("");
            if w.nth(1) == Some("Installing") {
                done.insert(name.to_string());
            }
        }
    }
    let (percent, eta) = match step {
        0 => (0, None),
        1 => (2, None),
        2 => (4, None),
        3 => {
            let total: u64 = todo.iter().map(|n| package_weight(n)).sum();
            let got: u64 = todo
                .iter()
                .filter(|n| done.contains(*n))
                .map(|n| package_weight(n))
                .sum();
            if total == 0 {
                (5, None)
            } else {
                let frac = got as f64 / total as f64;
                let eta = step_time.filter(|_| got > 0 && frac < 1.0).map(|t| {
                    let spent = (now - t).max(1) as f64;
                    (spent * (1.0 - frac) / frac) as i64
                });
                (5 + (frac * 92.0) as u32, eta)
            }
        }
        _ => (98, None),
    };
    Progress {
        percent: percent.min(99),
        stage: title,
        eta_secs: eta,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn routing_builds() {
        assert!(route_allows("any", "local") && route_allows("", "bigbox"));
        assert!(route_allows("local", "local") && !route_allows("local", "bigbox"));
        assert!(route_allows("remote", "bigbox") && !route_allows("remote", "local"));
        assert!(route_allows("bigbox", "bigbox") && !route_allows("bigbox", "other"));
        assert_eq!(builder_file("local"), "builder.json");
        assert_eq!(builder_file("big box"), "builder-big_box.json");
    }

    #[test]
    fn progress_from_a_log() {
        let log = "=== 1/4 agent ===\n@@time 1000\nnoise\n=== 3/4 Buildroot ===\n@@time 1100\n@@todo linux foo bar\n\x1b[7m>>> foo 1.0 Installing to target\x1b[27m\n\x1b[7m>>> foo 1.0 Building\x1b[27m\n";
        let p = build_progress(log.lines(), 1200);
        assert_eq!(p.stage, "Buildroot");
        // 1 of 62 weight done: a few percent, a long wait ahead.
        assert!(p.percent >= 5 && p.percent < 9, "{}", p.percent);
        assert!(p.eta_secs.unwrap() > 1000);
        let log2 =
            format!("{log}>>> linux 6 Installing to staging\n>>> bar 1 Installing to target\n");
        let q = build_progress(log2.lines(), 1300);
        assert_eq!(q.percent, 97);
        assert_eq!(q.eta_secs, None);
        assert_eq!(build_progress("".lines(), 5).percent, 0);
    }

    use super::*;

    #[test]
    fn pin_validation() {
        assert!(valid_pin(""));
        assert!(valid_pin("rpi-6.12.y"));
        assert!(valid_pin("21b410140c47ffab5668399f6f143c7d7b935c8b"));
        assert!(!valid_pin("--upload-pack=x"));
        assert!(!valid_pin("a b"));
        assert!(!valid_pin("../x"));
        assert!(is_commit("21b410140c47ffab5668399f6f143c7d7b935c8b"));
        assert!(!is_commit("21b4101"));
    }

    #[test]
    fn kernel_branch_order() {
        let mut v: Vec<Ref> = ["rpi-6.6.y", "rpi-6.12.y", "rpi-5.15.y", "rpi-6.18.y"]
            .iter()
            .map(|n| Ref {
                name: n.to_string(),
                commit: String::new(),
            })
            .collect();
        sort_kernel_branches(&mut v);
        let names: Vec<_> = v.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["rpi-6.18.y", "rpi-6.12.y", "rpi-6.6.y", "rpi-5.15.y"]
        );
    }
}
