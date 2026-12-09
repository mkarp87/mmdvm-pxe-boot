//! The server's side of image builds: queue requests for the builder service
//! and read back its status, logs and upstream checks. See `dmrboot_core::build`.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use dmrboot_core::build::{
    builder_file, route_allows, valid_pin, BuildRequest, BuildState, BuildStatus, BuilderInfo,
    BuilderReply, Pins, UpstreamInfo, BUILDS_DIR, QUEUE_DIR, ROUTE_FILE,
};

use crate::db::now;
use crate::images::{valid_version, Images};

pub struct Builds {
    dir: PathBuf,
}

/// The builder rewrites builder.json every 2 s.
const ONLINE_SECS: i64 = 20;

fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

impl Builds {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join(BUILDS_DIR);
        let _ = fs::create_dir_all(dir.join(QUEUE_DIR));
        Builds { dir }
    }

    /// Every builder that has checked in (local and remote), newest first.
    pub fn builders(&self) -> Vec<BuilderInfo> {
        let mut v: Vec<BuilderInfo> = fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        n.starts_with("builder") && n.ends_with(".json")
                    })
                    .filter_map(|e| read_json::<BuilderInfo>(&e.path()))
                    .collect()
            })
            .unwrap_or_default();
        for b in v.iter_mut() {
            if b.name.is_empty() {
                b.name = "local".into();
            }
        }
        v.sort_by_key(|b| std::cmp::Reverse(b.at));
        v
    }

    /// Forgets an offline builder (deletes its heartbeat file). A builder
    /// seen in the last minute is kept. The local one comes back by itself
    /// if its container is started again.
    pub fn remove_builder(&self, name: &str) -> Result<()> {
        if name.is_empty() {
            bail!("Pick a builder.");
        }
        let Some(b) = self.builders().into_iter().find(|b| b.name == name) else {
            bail!("No builder named {name}.");
        };
        if now() - b.at < 60 {
            bail!("{name} is online. Stop its container first, then remove it.");
        }
        let _ = fs::remove_file(self.dir.join(builder_file(name)));
        if self.route() == name {
            self.set_route("any")?;
        }
        Ok(())
    }

    /// Builders seen in the last few seconds.
    pub fn online_builders(&self) -> Vec<BuilderInfo> {
        self.builders()
            .into_iter()
            .filter(|b| now() - b.at < ONLINE_SECS)
            .collect()
    }

    /// The builder whose defaults the build form shows: an online one that
    /// may take builds, else any online one, else the last seen.
    pub fn builder(&self) -> Option<BuilderInfo> {
        let route = self.route();
        let online = self.online_builders();
        online
            .iter()
            .find(|b| route_allows(&route, &b.name))
            .or(online.first())
            .cloned()
            .or_else(|| self.builders().into_iter().next())
    }

    /// An online builder may take new builds.
    pub fn builder_online(&self) -> bool {
        let route = self.route();
        self.online_builders()
            .iter()
            .any(|b| route_allows(&route, &b.name))
    }

    /// Which builder takes new builds (`any`, `local`, `remote` or a name).
    pub fn route(&self) -> String {
        fs::read_to_string(self.dir.join(ROUTE_FILE))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "any".into())
    }

    pub fn set_route(&self, route: &str) -> Result<()> {
        fs::write(self.dir.join(ROUTE_FILE), route.trim())?;
        Ok(())
    }

    /// Finished builds not announced yet; marks them announced. With
    /// `quiet`, only marks them (used at startup so old builds stay quiet).
    pub fn take_finished(&self, quiet: bool) -> Vec<BuildStatus> {
        let mut out = Vec::new();
        for b in self.list() {
            if !b.state.finished() || !valid_id(&b.id) {
                continue;
            }
            let mark = self.dir.join(format!("{}.notified", b.id));
            if mark.exists() {
                continue;
            }
            let _ = fs::write(&mark, now().to_string());
            if !quiet {
                out.push(b);
            }
        }
        out
    }

    // ---- remote builder API (see builder_api.rs) ----

    /// Stores a remote builder's heartbeat and answers with what it must do.
    pub fn remote_heartbeat(&self, mut info: BuilderInfo) -> Result<BuilderReply> {
        info.at = now();
        let path = self.dir.join(builder_file(&info.name));
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&info)?)?;
        fs::rename(tmp, path)?;
        let check_file = self.dir.join("check.request");
        // The local builder answers update checks when it is online.
        let local_online = self.online_builders().iter().any(|b| b.name == "local");
        let check = !local_online && check_file.exists();
        if check {
            let _ = fs::remove_file(&check_file);
        }
        let cancel = info
            .busy
            .iter()
            .filter(|id| valid_id(id) && self.dir.join(format!("{id}.cancel")).exists())
            .cloned()
            .collect();
        Ok(BuilderReply { check, cancel })
    }

    /// Hands the oldest queued request to the builder `name`, if the route
    /// allows it. Atomic: a rename, so two builders never take the same one.
    pub fn claim(&self, name: &str) -> Option<BuildRequest> {
        if !route_allows(&self.route(), name) {
            return None;
        }
        let queue = self.dir.join(QUEUE_DIR);
        let mut files: Vec<PathBuf> = fs::read_dir(&queue)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        for f in files {
            let claimed = f.with_extension("claimed");
            if fs::rename(&f, &claimed).is_err() {
                continue;
            }
            let req = read_json::<BuildRequest>(&claimed);
            let _ = fs::remove_file(&claimed);
            let Some(req) = req else { continue };
            let st = BuildStatus {
                id: req.id.clone(),
                version: req.version.clone(),
                state: BuildState::Running,
                pins: req.pins.clone(),
                started_at: Some(now()),
                finished_at: None,
                message: format!("taken by builder {name}"),
                requested_by: req.requested_by.clone(),
                builder: name.to_string(),
            };
            let _ = self.save_status(&st);
            return Some(req);
        }
        None
    }

    pub fn save_status(&self, st: &BuildStatus) -> Result<()> {
        if !valid_id(&st.id) {
            bail!("bad build id");
        }
        let path = self.dir.join(format!("{}.status.json", st.id));
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(st)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn append_log(&self, id: &str, data: &[u8]) -> Result<()> {
        use std::io::Write;
        if !valid_id(id) {
            bail!("bad build id");
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(format!("{id}.log")))?;
        f.write_all(data)?;
        Ok(())
    }

    pub fn save_upstream(&self, info: &UpstreamInfo) -> Result<()> {
        fs::write(
            self.dir.join("upstream.json"),
            serde_json::to_vec_pretty(info)?,
        )?;
        Ok(())
    }

    /// A remote builder restarted: builds it was running cannot resume.
    pub fn recover(&self, name: &str) {
        for mut s in self.list() {
            if s.builder == name && !s.state.finished() && s.state != BuildState::Queued {
                s.state = BuildState::Failed;
                s.finished_at = Some(now());
                s.message = format!("builder {name} restarted during this build");
                let _ = self.save_status(&s);
            }
        }
    }

    pub fn upstream(&self) -> Option<UpstreamInfo> {
        read_json(&self.dir.join("upstream.json"))
    }

    pub fn request_check(&self) -> Result<()> {
        fs::write(self.dir.join("check.request"), now().to_string())?;
        Ok(())
    }

    fn queued(&self) -> Vec<BuildRequest> {
        let mut v: Vec<BuildRequest> = fs::read_dir(self.dir.join(QUEUE_DIR))
            .map(|rd| rd.flatten().filter_map(|e| read_json(&e.path())).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// Queued requests first, then builds by start time, newest first.
    pub fn list(&self) -> Vec<BuildStatus> {
        let mut out: Vec<BuildStatus> = self
            .queued()
            .into_iter()
            .filter(|r| !self.dir.join(format!("{}.status.json", r.id)).exists())
            .map(|r| BuildStatus {
                id: r.id,
                version: r.version,
                state: BuildState::Queued,
                pins: r.pins,
                started_at: None,
                finished_at: None,
                message: String::new(),
                requested_by: r.requested_by,
                builder: String::new(),
            })
            .collect();
        let mut done: Vec<BuildStatus> = fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".status.json"))
                    .filter_map(|e| read_json(&e.path()))
                    .collect()
            })
            .unwrap_or_default();
        done.sort_by(|a: &BuildStatus, b| b.id.cmp(&a.id));
        out.extend(done);
        out
    }

    pub fn get(&self, id: &str) -> Option<BuildStatus> {
        if !valid_id(id) {
            return None;
        }
        self.list().into_iter().find(|b| b.id == id)
    }

    /// Deletes the logs and history entries of finished builds that ended
    /// before `cutoff` (unix seconds). Returns how many were removed.
    pub fn clear_finished(&self, cutoff: i64) -> usize {
        let mut n = 0;
        for b in self.list() {
            if !b.state.finished() || b.finished_at.unwrap_or(0) >= cutoff || !valid_id(&b.id) {
                continue;
            }
            for f in [
                format!("{}.status.json", b.id),
                format!("{}.log", b.id),
                format!("{}.cancel", b.id),
                format!("{}.notified", b.id),
                format!("{QUEUE_DIR}/{}.json", b.id),
            ] {
                let _ = fs::remove_file(self.dir.join(f));
            }
            n += 1;
        }
        n
    }

    pub fn active(&self) -> Option<BuildStatus> {
        self.list().into_iter().find(|b| !b.state.finished())
    }

    pub fn enqueue(
        &self,
        data_dir: &Path,
        version: &str,
        pins: Pins,
        user: &str,
    ) -> Result<String> {
        if !valid_version(version) {
            bail!("version must be letters, digits, dots, dashes or underscores (up to 40)");
        }
        if Images::new(data_dir).dir(version).is_some() {
            bail!("image {version} already exists");
        }
        if self.list().iter().any(|b| {
            b.version == version
                && b.state != BuildState::Failed
                && b.state != BuildState::Cancelled
        }) {
            bail!("a build of {version} is already queued, running or done");
        }
        for (name, p) in [
            ("kernel", &pins.kernel),
            ("MMDVM-Host", &pins.mmdvmhost),
            ("DMRGateway", &pins.dmrgateway),
            ("P25Gateway", &pins.p25clients),
            ("MMDVM-Display", &pins.mmdvmdisplay),
            ("DStarGateway", &pins.dstargateway),
            ("NXDNGateway", &pins.nxdnclients),
        ] {
            if !valid_pin(p.trim()) {
                bail!("{name}: use a full commit hash, a branch or tag name, or leave it empty");
            }
        }
        let id = format!(
            "{}-{}",
            crate::admin::layout::stamp(now()),
            crate::admin::auth::random_token(3)
        );
        let req = BuildRequest {
            id: id.clone(),
            version: version.to_string(),
            pins: Pins {
                kernel: pins.kernel.trim().into(),
                mmdvmhost: pins.mmdvmhost.trim().into(),
                dmrgateway: pins.dmrgateway.trim().into(),
                p25clients: pins.p25clients.trim().into(),
                mmdvmdisplay: pins.mmdvmdisplay.trim().into(),
                dstargateway: pins.dstargateway.trim().into(),
                nxdnclients: pins.nxdnclients.trim().into(),
                kind: pins.kind,
            },
            requested_by: user.to_string(),
            requested_at: now(),
            endpoint_token: String::new(),
        };
        let path = self.dir.join(QUEUE_DIR).join(format!("{id}.json"));
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&req)?)?;
        fs::rename(tmp, path)?;
        Ok(id)
    }

    pub fn cancel(&self, id: &str) -> Result<()> {
        if !valid_id(id) {
            bail!("bad build id");
        }
        fs::write(self.dir.join(format!("{id}.cancel")), now().to_string())?;
        // A running build whose builder is gone (container removed, machine
        // off) can never see the cancel: end it here.
        if let Some(mut st) = self.list().into_iter().find(|s| s.id == id) {
            if !st.state.finished() && st.state != BuildState::Queued {
                let name = if st.builder.is_empty() {
                    "local"
                } else {
                    st.builder.as_str()
                };
                let alive = self
                    .builders()
                    .iter()
                    .any(|b| b.name == name && now() - b.at < 60);
                if !alive {
                    st.state = BuildState::Cancelled;
                    st.finished_at = Some(now());
                    st.message = format!("cancelled; builder {name} was offline");
                    self.save_status(&st)?;
                    return Ok(());
                }
            }
        }
        // A request the builder has not picked up yet can just be removed.
        let queued = self.dir.join(QUEUE_DIR).join(format!("{id}.json"));
        if queued.exists() && !self.dir.join(format!("{id}.status.json")).exists() {
            if let Some(r) = read_json::<BuildRequest>(&queued) {
                let st = BuildStatus {
                    id: r.id,
                    version: r.version,
                    state: BuildState::Cancelled,
                    pins: r.pins,
                    started_at: None,
                    finished_at: Some(now()),
                    message: "cancelled before it started".into(),
                    requested_by: r.requested_by,
                    builder: String::new(),
                };
                let _ = fs::remove_file(&queued);
                fs::write(
                    self.dir.join(format!("{id}.status.json")),
                    serde_json::to_vec_pretty(&st)?,
                )?;
            }
        }
        Ok(())
    }

    /// The last `max` bytes of a build log (from a line start).
    pub fn log_tail(&self, id: &str, max: u64) -> String {
        if !valid_id(id) {
            return String::new();
        }
        let Ok(mut f) = fs::File::open(self.dir.join(format!("{id}.log"))) else {
            return String::new();
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let start = len.saturating_sub(max);
        let _ = f.seek(SeekFrom::Start(start));
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf).to_string();
        if start > 0 {
            text.split_once('\n')
                .map(|(_, rest)| rest.to_string())
                .unwrap_or(text)
        } else {
            text
        }
    }

    /// Progress of a running build, from its whole log.
    pub fn progress(&self, id: &str) -> Option<dmrboot_core::build::Progress> {
        use std::io::BufRead;
        if !valid_id(id) {
            return None;
        }
        let f = fs::File::open(self.dir.join(format!("{id}.log"))).ok()?;
        let mut keep = Vec::new();
        let mut r = std::io::BufReader::new(f);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if r.read_until(b'\n', &mut buf).ok()? == 0 {
                break;
            }
            // Only the marker lines matter; skip compiler output cheaply.
            if buf.starts_with(b"===")
                || buf.starts_with(b"@@")
                || buf.windows(4).any(|w| w == b">>> ")
            {
                keep.push(String::from_utf8_lossy(&buf).trim_end().to_string());
            }
        }
        Some(dmrboot_core::build::build_progress(
            keep.iter().map(|s| s.as_str()),
            now(),
        ))
    }

    pub fn log_path(&self, id: &str) -> Option<PathBuf> {
        valid_id(id)
            .then(|| self.dir.join(format!("{id}.log")))
            .filter(|p| p.exists())
    }
}

/// Sends a Telegram message when an image build finishes (site setting
/// `alert_builds`, on by default), since builds take a long time.
pub fn spawn_notifier(state: crate::AppState) {
    tokio::spawn(async move {
        let builds = Builds::new(&state.data_dir);
        builds.take_finished(true);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            for b in builds.take_finished(false) {
                if !state.db.setting_bool("alert_builds", true) || b.state == BuildState::Cancelled
                {
                    continue;
                }
                let took = match (b.started_at, b.finished_at) {
                    (Some(s), Some(f)) if f >= s => {
                        format!(" in {} h {} min", (f - s) / 3600, ((f - s) % 3600) / 60)
                    }
                    _ => String::new(),
                };
                let kind = b.pins.kind.label();
                let text = if b.state == BuildState::Succeeded {
                    format!(
                        "Boot image {} ({kind}) built{took}. Pin a test device to it, then make it active on Boot images.",
                        b.version
                    )
                } else {
                    format!(
                        "Boot image build {} ({kind}) failed{took}: {}",
                        b.version,
                        b.message.chars().take(300).collect::<String>()
                    )
                };
                crate::alerts::telegram(&state, text);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_builder_claims_and_reports() {
        let data = tmp();
        let b = Builds::new(&data);
        let id = b.enqueue(&data, "0.5.0", Pins::default(), "admin").unwrap();
        // Routed to the local builder only: a remote one gets nothing.
        b.set_route("local").unwrap();
        assert!(b.claim("bigbox").is_none());
        b.set_route("remote").unwrap();
        let req = b.claim("bigbox").unwrap();
        assert_eq!(req.id, id);
        assert!(b.claim("other").is_none(), "taken once only");
        let st = b.get(&id).unwrap();
        assert_eq!(
            (st.state, st.builder.as_str()),
            (BuildState::Running, "bigbox")
        );
        b.append_log(&id, b"hello\n").unwrap();
        assert_eq!(b.log_tail(&id, 100), "hello\n");
        // A cancel reaches an online remote builder in its heartbeat reply.
        b.remote_heartbeat(BuilderInfo {
            name: "bigbox".into(),
            busy: Some(id.clone()),
            ..Default::default()
        })
        .unwrap();
        b.cancel(&id).unwrap();
        assert_eq!(b.get(&id).unwrap().state, BuildState::Running);
        let reply = b
            .remote_heartbeat(BuilderInfo {
                name: "bigbox".into(),
                busy: Some(id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(reply.cancel, vec![id.clone()]);
        assert!(b.builder_online());
        assert_eq!(b.online_builders()[0].name, "bigbox");
        // It restarted mid-build.
        b.recover("bigbox");
        assert_eq!(b.get(&id).unwrap().state, BuildState::Failed);
        // Announced once.
        assert_eq!(b.take_finished(false).len(), 1);
        assert!(b.take_finished(false).is_empty());
        fs::remove_dir_all(data).unwrap();
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "dmrboot-builds-{}-{}",
            std::process::id(),
            crate::admin::auth::random_token(3)
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn queue_and_cancel() {
        let data = tmp();
        let b = Builds::new(&data);
        let id = b
            .enqueue(
                &data,
                "0.2.0",
                Pins {
                    kernel: "rpi-7.4.y".into(),
                    ..Default::default()
                },
                "admin",
            )
            .unwrap();
        assert_eq!(b.list()[0].state, BuildState::Queued);
        assert!(
            b.enqueue(&data, "0.2.0", Pins::default(), "admin").is_err(),
            "duplicate version"
        );
        assert!(b
            .enqueue(&data, "bad version", Pins::default(), "admin")
            .is_err());
        assert!(b
            .enqueue(
                &data,
                "0.3.0",
                Pins {
                    kernel: "--upload-pack=x".into(),
                    ..Default::default()
                },
                "admin"
            )
            .is_err());
        b.cancel(&id).unwrap();
        assert_eq!(b.get(&id).unwrap().state, BuildState::Cancelled);
        assert!(b.active().is_none());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn cancel_ends_a_build_whose_builder_is_gone() {
        let data = tmp();
        let b = Builds::new(&data);
        let id = b.enqueue(&data, "0.6.0", Pins::default(), "admin").unwrap();
        b.set_route("remote").unwrap();
        b.claim("gone-box").unwrap();
        assert_eq!(b.get(&id).unwrap().state, BuildState::Running);
        // No heartbeat from "gone-box": nothing can act on a cancel marker.
        b.cancel(&id).unwrap();
        let st = b.get(&id).unwrap();
        assert_eq!(st.state, BuildState::Cancelled);
        assert!(st.message.contains("offline"), "{}", st.message);
        assert!(b.active().is_none());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn log_tail_starts_on_a_line() {
        let data = tmp();
        let b = Builds::new(&data);
        fs::write(
            data.join("builds/abc.log"),
            "first line\nsecond line\nthird line\n",
        )
        .unwrap();
        assert_eq!(b.log_tail("abc", 15), "third line\n");
        assert_eq!(b.log_tail("../x", 15), "");
        fs::remove_dir_all(data).unwrap();
    }
}
