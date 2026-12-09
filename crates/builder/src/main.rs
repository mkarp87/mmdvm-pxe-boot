//! dmrboot-builder: runs image builds requested from the admin UI.
//!
//!   dmrboot-builder serve           watch <data>/builds/ and run requests
//!   dmrboot-builder build VERSION   one build now (same as the script)
//!   dmrboot-builder check           print the newest upstream commits
//!
//! Local mode (default): the server and this service share the data folder;
//! see `dmrboot_core::build` for the files they exchange.
//!
//! Remote mode (`DMRBOOT_SERVER_URL` and `DMRBOOT_BUILDER_TOKEN` set): the
//! builder runs on another machine and talks to the server's
//! `/builder-api/` over HTTP. It keeps a local copy of status and log under
//! the cache and uploads the finished image.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dmrboot_core::build::{
    builder_file, is_commit, is_ref_name, route_allows, sort_kernel_branches, BuildRequest,
    BuildState, BuildStatus, BuilderInfo, BuilderReply, Pins, Ref, UpstreamInfo, BUILDS_DIR,
    DMRGATEWAY_REPO, DSTARGATEWAY_REPO, KERNEL_REPO, MMDVMDISPLAY_REPO, MMDVMHOST_REPO,
    NXDNCLIENTS_REPO, P25CLIENTS_REPO, QUEUE_DIR, ROUTE_FILE,
};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

/// Writes JSON atomically (temp file then rename), readable by the server.
fn write_json<T: serde::Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    fs::rename(tmp, path)
}

// ---------------- default pins ----------------

/// Default commits from the external tree: the kernel tarball in the
/// defconfig and the `default` of each package's version option.
pub fn read_defaults(external: &Path) -> Pins {
    let defconfig =
        fs::read_to_string(external.join("configs/dmrboot_rpi_defconfig")).unwrap_or_default();
    let kernel = defconfig
        .lines()
        .find(|l| l.starts_with("BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION="))
        .and_then(|l| l.split("linux,").nth(1))
        .map(|s| {
            s.chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>()
        })
        .unwrap_or_default();
    let pkg_default = |dir: &str, option: &str| -> String {
        let text = fs::read_to_string(external.join("package").join(dir).join("Config.in"))
            .unwrap_or_default();
        let mut lines = text
            .lines()
            .skip_while(|l| l.trim() != format!("config {option}"));
        lines
            .find_map(|l| {
                l.trim()
                    .strip_prefix("default \"")
                    .map(|r| r.trim_end_matches('"').to_string())
            })
            .unwrap_or_default()
    };
    Pins {
        kernel,
        mmdvmhost: pkg_default("mmdvm-host", "BR2_PACKAGE_MMDVM_HOST_VERSION"),
        dmrgateway: pkg_default("dmrgateway", "BR2_PACKAGE_DMRGATEWAY_VERSION"),
        p25clients: pkg_default("p25gateway", "BR2_PACKAGE_P25GATEWAY_VERSION"),
        mmdvmdisplay: pkg_default("mmdvm-display", "BR2_PACKAGE_MMDVM_DISPLAY_VERSION"),
        dstargateway: pkg_default("dstargateway", "BR2_PACKAGE_DSTARGATEWAY_VERSION"),
        nxdnclients: pkg_default("nxdngateway", "BR2_PACKAGE_NXDNGATEWAY_VERSION"),
        kind: Default::default(),
    }
}

// ---------------- upstream lookups ----------------

/// `git ls-remote` output lines: "<sha>\t<ref>".
pub fn parse_ls_remote(out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| {
            let (sha, r) = l.split_once('\t')?;
            is_commit(sha).then(|| (sha.to_string(), r.to_string()))
        })
        .collect()
}

fn ls_remote(repo: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("ls-remote")
        .args(args)
        .arg(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-remote {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Resolves a pin: empty -> default, commit -> itself, branch/tag -> commit.
fn resolve(repo: &str, pin: &str, default: &str) -> Result<String, String> {
    let pin = pin.trim();
    if pin.is_empty() {
        return Ok(default.to_string());
    }
    if is_commit(pin) {
        return Ok(pin.to_ascii_lowercase());
    }
    if !is_ref_name(pin) {
        return Err(format!("{pin:?} is not a commit, branch or tag name"));
    }
    let refs = parse_ls_remote(&ls_remote(repo, &["--heads", "--tags"])?);
    // Prefer the dereferenced commit of an annotated tag.
    for want in [
        format!("refs/tags/{pin}^{{}}"),
        format!("refs/heads/{pin}"),
        format!("refs/tags/{pin}"),
    ] {
        if let Some((sha, _)) = refs.iter().find(|(_, r)| *r == want) {
            return Ok(sha.clone());
        }
    }
    Err(format!("{pin} not found in {repo}"))
}

pub fn kernel_branches(out: &str) -> Vec<Ref> {
    let mut v: Vec<Ref> = parse_ls_remote(out)
        .into_iter()
        .filter_map(|(sha, r)| {
            let name = r.strip_prefix("refs/heads/")?.to_string();
            let mid = name.strip_prefix("rpi-")?.strip_suffix(".y")?;
            let ok = mid.split('.').count() == 2
                && mid
                    .split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
            ok.then_some(Ref { name, commit: sha })
        })
        .collect();
    sort_kernel_branches(&mut v);
    v.truncate(4);
    v
}

fn head(repo: &str) -> Result<Ref, String> {
    let out = ls_remote(repo, &["--symref"])?;
    let branch = out
        .lines()
        .find_map(|l| {
            l.strip_prefix("ref: refs/heads/")
                .and_then(|r| r.split('\t').next())
        })
        .unwrap_or("HEAD")
        .to_string();
    let sha = parse_ls_remote(&out)
        .into_iter()
        .find(|(_, r)| r == "HEAD")
        .map(|(s, _)| s)
        .ok_or_else(|| format!("no HEAD in {repo}"))?;
    Ok(Ref {
        name: branch,
        commit: sha,
    })
}

fn check_upstream() -> UpstreamInfo {
    let mut info = UpstreamInfo {
        checked_at: now(),
        ..Default::default()
    };
    let mut errors = Vec::new();
    match ls_remote(KERNEL_REPO, &["--heads"]) {
        Ok(out) => info.kernel_branches = kernel_branches(&out),
        Err(e) => errors.push(e),
    }
    for (repo, slot) in [
        (MMDVMHOST_REPO, &mut info.mmdvmhost),
        (DMRGATEWAY_REPO, &mut info.dmrgateway),
        (P25CLIENTS_REPO, &mut info.p25clients),
        (MMDVMDISPLAY_REPO, &mut info.mmdvmdisplay),
        (DSTARGATEWAY_REPO, &mut info.dstargateway),
        (NXDNCLIENTS_REPO, &mut info.nxdnclients),
    ] {
        match head(repo) {
            Ok(r) => *slot = Some(r),
            Err(e) => errors.push(e),
        }
    }
    info.error = errors.join("; ");
    info
}

// ---------------- the service ----------------

struct Running {
    child: Child,
    status: BuildStatus,
    cancel_sent: bool,
}

/// The server, for a builder on another machine.
struct Remote {
    url: String,
    token: String,
    agent: ureq::Agent,
    upload: ureq::Agent,
}

impl Remote {
    fn new(url: &str, token: &str) -> Self {
        let agent = |secs: u64| -> ureq::Agent {
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(secs)))
                .build()
                .into()
        };
        Remote {
            url: url.trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
            agent: agent(20),
            upload: agent(3600),
        }
    }

    fn post_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
    ) -> Result<R, String> {
        let mut resp = self
            .agent
            .post(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(body)
            .map_err(|e| e.to_string())?;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        if text.trim().is_empty() {
            serde_json::from_str("null").map_err(|e| e.to_string())
        } else {
            serde_json::from_str(&text).map_err(|e| e.to_string())
        }
    }

    fn post_bytes(&self, path: &str, body: &[u8]) -> Result<(), String> {
        self.agent
            .post(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .send(body)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn upload_file(&self, path: &str, file: &Path) -> Result<String, String> {
        let mut f = File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut resp = self
            .upload
            .post(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .send(ureq::SendBody::from_reader(&mut f))
            .map_err(|e| e.to_string())?;
        resp.body_mut().read_to_string().map_err(|e| e.to_string())
    }
}

struct Service {
    builds: PathBuf,
    script: String,
    defaults: Pins,
    running: Option<Running>,
    /// "local", or this remote builder's name.
    name: String,
    remote: Option<Remote>,
    /// Remote: how much of each log has reached the server.
    shipped: HashMap<String, u64>,
    /// Remote: a status the server has not taken yet.
    unsent: Option<BuildStatus>,
    /// Remote: where Buildroot leaves the finished image set.
    images_out: PathBuf,
}

impl Service {
    fn status_path(&self, id: &str) -> PathBuf {
        self.builds.join(format!("{id}.status.json"))
    }
    fn log_path(&self, id: &str) -> PathBuf {
        self.builds.join(format!("{id}.log"))
    }

    fn save(&mut self, s: &BuildStatus) {
        if let Err(e) = write_json(&self.status_path(&s.id), s) {
            eprintln!("cannot write status for {}: {e}", s.id);
        }
        if let Some(r) = &self.remote {
            if let Err(e) = r.post_json::<_, ()>("/builder-api/status", s) {
                eprintln!("server did not take the status of {} yet: {e}", s.id);
                self.unsent = Some(s.clone());
            } else {
                self.unsent = None;
            }
        }
    }

    /// Remote: send new log bytes of a build to the server.
    fn ship_log(&mut self, id: &str) {
        let Some(r) = &self.remote else { return };
        let Ok(mut f) = File::open(self.log_path(id)) else {
            return;
        };
        let from = *self.shipped.get(id).unwrap_or(&0);
        if f.seek(SeekFrom::Start(from)).is_err() {
            return;
        }
        let mut buf = Vec::new();
        if f.take(4 * 1024 * 1024).read_to_end(&mut buf).is_err() || buf.is_empty() {
            return;
        }
        match r.post_bytes(&format!("/builder-api/log/{id}"), &buf) {
            Ok(()) => {
                self.shipped.insert(id.to_string(), from + buf.len() as u64);
            }
            Err(e) => eprintln!("log upload for {id} failed, retrying: {e}"),
        }
    }

    fn log_line(&self, id: &str, line: &str) {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path(id))
        {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Builds left "running" by a previous instance cannot be resumed.
    fn recover(&mut self) {
        if let Some(r) = &self.remote {
            let who = serde_json::json!({ "name": self.name });
            if let Err(e) = r.post_json::<_, ()>("/builder-api/recover", &who) {
                eprintln!("cannot reach the server at {}: {e}", r.url);
            }
            return;
        }
        if let Ok(rd) = fs::read_dir(&self.builds) {
            for e in rd.flatten() {
                let p = e.path();
                if !p.to_string_lossy().ends_with(".status.json") {
                    continue;
                }
                if let Ok(mut s) =
                    serde_json::from_slice::<BuildStatus>(&fs::read(&p).unwrap_or_default())
                {
                    if !s.state.finished()
                        && s.state != BuildState::Queued
                        && (s.builder.is_empty() || s.builder == "local")
                    {
                        s.state = BuildState::Failed;
                        s.finished_at = Some(now());
                        s.message = "the builder restarted during this build".into();
                        self.save(&s);
                    }
                }
            }
        }
    }

    fn heartbeat(&mut self) {
        let info = BuilderInfo {
            at: now(),
            version: env!("CARGO_PKG_VERSION").into(),
            buildroot: env("BUILDROOT_VERSION", "unknown"),
            defaults: self.defaults.clone(),
            busy: self.running.as_ref().map(|r| r.status.id.clone()),
            name: self.name.clone(),
        };
        let Some(r) = &self.remote else {
            let _ = write_json(&self.builds.join(builder_file("local")), &info);
            return;
        };
        match r.post_json::<_, BuilderReply>("/builder-api/heartbeat", &info) {
            Ok(reply) => {
                for id in reply.cancel {
                    let _ = fs::write(self.builds.join(format!("{id}.cancel")), "");
                }
                if reply.check {
                    let up = check_upstream();
                    if let Err(e) = r.post_json::<_, ()>("/builder-api/upstream", &up) {
                        eprintln!("cannot send update check: {e}");
                    }
                }
            }
            Err(e) => eprintln!("heartbeat to {} failed: {e}", r.url),
        }
        if let Some(s) = self.unsent.clone() {
            self.save(&s);
        }
    }

    fn next_request(&self) -> Option<(Option<PathBuf>, BuildRequest)> {
        if let Some(r) = &self.remote {
            let who = serde_json::json!({ "name": self.name });
            return match r.post_json::<_, Option<BuildRequest>>("/builder-api/claim", &who) {
                Ok(req) => req.map(|q| (None, q)),
                Err(e) => {
                    eprintln!("cannot ask for work: {e}");
                    None
                }
            };
        }
        let route = fs::read_to_string(self.builds.join(ROUTE_FILE)).unwrap_or_default();
        if !route_allows(&route, "local") {
            return None;
        }
        let mut files: Vec<PathBuf> = fs::read_dir(self.builds.join(QUEUE_DIR))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        for f in files {
            // A rename claims it: a remote builder may be asking at the same time.
            let claimed = f.with_extension("claimed");
            if fs::rename(&f, &claimed).is_err() {
                continue;
            }
            match serde_json::from_slice::<BuildRequest>(&fs::read(&claimed).unwrap_or_default()) {
                Ok(r) => return Some((Some(claimed), r)),
                Err(e) => {
                    eprintln!("ignoring unreadable request {}: {e}", f.display());
                    let _ = fs::remove_file(&claimed);
                }
            }
        }
        None
    }

    fn start(&mut self, file: Option<PathBuf>, req: BuildRequest) {
        if let Some(f) = file {
            let _ = fs::remove_file(f);
        }
        let mut status = BuildStatus {
            id: req.id.clone(),
            version: req.version.clone(),
            state: BuildState::Running,
            pins: req.pins.clone(),
            started_at: Some(now()),
            finished_at: None,
            message: String::new(),
            requested_by: req.requested_by.clone(),
            builder: self.name.clone(),
        };
        if self.builds.join(format!("{}.cancel", req.id)).exists() {
            status.state = BuildState::Cancelled;
            status.finished_at = Some(now());
            status.message = "cancelled before it started".into();
            self.save(&status);
            return;
        }
        self.save(&status);
        self.log_line(
            &req.id,
            &format!("build {} requested by {}", req.version, req.requested_by),
        );

        let d = &self.defaults;
        let resolved = (|| -> Result<Pins, String> {
            Ok(Pins {
                kernel: resolve(KERNEL_REPO, &req.pins.kernel, &d.kernel)?,
                mmdvmhost: resolve(MMDVMHOST_REPO, &req.pins.mmdvmhost, &d.mmdvmhost)?,
                dmrgateway: resolve(DMRGATEWAY_REPO, &req.pins.dmrgateway, &d.dmrgateway)?,
                p25clients: resolve(P25CLIENTS_REPO, &req.pins.p25clients, &d.p25clients)?,
                mmdvmdisplay: resolve(MMDVMDISPLAY_REPO, &req.pins.mmdvmdisplay, &d.mmdvmdisplay)?,
                dstargateway: resolve(DSTARGATEWAY_REPO, &req.pins.dstargateway, &d.dstargateway)?,
                nxdnclients: resolve(NXDNCLIENTS_REPO, &req.pins.nxdnclients, &d.nxdnclients)?,
                kind: req.pins.kind,
            })
        })();
        let pins = match resolved {
            Ok(p) => p,
            Err(e) => {
                self.log_line(
                    &req.id,
                    &format!("cannot resolve the requested versions: {e}"),
                );
                status.state = BuildState::Failed;
                status.finished_at = Some(now());
                status.message = e;
                self.save(&status);
                return;
            }
        };
        status.pins = pins.clone();
        self.save(&status);
        for (name, v) in [
            ("kernel", &pins.kernel),
            ("MMDVM-Host", &pins.mmdvmhost),
            ("DMRGateway", &pins.dmrgateway),
            ("P25Gateway", &pins.p25clients),
            ("MMDVM-Display", &pins.mmdvmdisplay),
            ("DStarGateway", &pins.dstargateway),
            ("NXDNGateway", &pins.nxdnclients),
        ] {
            self.log_line(&req.id, &format!("{name:<11} {v}"));
        }

        let log = match OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path(&req.id))
        {
            Ok(f) => f,
            Err(e) => {
                status.state = BuildState::Failed;
                status.finished_at = Some(now());
                status.message = format!("cannot open the log: {e}");
                self.save(&status);
                return;
            }
        };
        let err = log.try_clone().ok();
        // The token comes with the request (remote) or from the shared data
        // folder (local); it is never written to the queue or the log.
        let endpoint_token = if self.remote.is_some() {
            req.endpoint_token.clone()
        } else {
            fs::read_to_string(PathBuf::from(env("DMRBOOT_DATA", "/data")).join("endpoint-token"))
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let mut cmd = Command::new("sh");
        if !endpoint_token.is_empty() {
            cmd.env("DMRBOOT_ENDPOINT_TOKEN", endpoint_token);
        }
        cmd.arg(&self.script)
            .arg(&req.version)
            .env("DMRBOOT_KERNEL_COMMIT", &pins.kernel)
            .env("DMRBOOT_MMDVMHOST_COMMIT", &pins.mmdvmhost)
            .env("DMRBOOT_DMRGATEWAY_COMMIT", &pins.dmrgateway)
            .env("DMRBOOT_P25CLIENTS_COMMIT", &pins.p25clients)
            .env("DMRBOOT_MMDVMDISPLAY_COMMIT", &pins.mmdvmdisplay)
            .env("DMRBOOT_DSTARGATEWAY_COMMIT", &pins.dstargateway)
            .env("DMRBOOT_NXDNCLIENTS_COMMIT", &pins.nxdnclients)
            .env("DMRBOOT_IMAGE_KIND", pins.kind.as_str())
            // Remote: no data folder here; the image is uploaded afterwards.
            .env(
                "DMRBOOT_NO_INSTALL",
                if self.remote.is_some() { "1" } else { "" },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(err.map(Stdio::from).unwrap_or_else(Stdio::null))
            .process_group(0);
        match cmd.spawn() {
            Ok(child) => {
                eprintln!("build {} ({}) started", req.id, req.version);
                self.running = Some(Running {
                    child,
                    status,
                    cancel_sent: false,
                });
            }
            Err(e) => {
                status.state = BuildState::Failed;
                status.finished_at = Some(now());
                status.message = format!("cannot start {}: {e}", self.script);
                self.save(&status);
            }
        }
    }

    fn poll_running(&mut self) {
        let Some(r) = self.running.as_mut() else {
            return;
        };
        let id = r.status.id.clone();
        if !r.cancel_sent && self.builds.join(format!("{id}.cancel")).exists() {
            let pgid = format!("-{}", r.child.id());
            let _ = Command::new("kill").args(["-TERM", "--", &pgid]).status();
            r.cancel_sent = true;
        }
        let Ok(Some(exit)) = r.child.try_wait() else {
            return;
        };
        let mut status = r.status.clone();
        let cancelled = r.cancel_sent;
        self.running = None;
        status.finished_at = Some(now());
        if cancelled {
            status.state = BuildState::Cancelled;
            status.message = "cancelled from the admin UI".into();
        } else if exit.success() && self.remote.is_some() {
            let set = self
                .images_out
                .join(format!("dmrboot-{}.tar.gz", status.version));
            self.log_line(&id, "uploading the image to the server");
            self.ship_log(&id);
            let up = self
                .remote
                .as_ref()
                .map(|r| r.upload_file("/builder-api/image", &set))
                .unwrap_or_else(|| Err("no server".into()));
            match up {
                Ok(_) => {
                    status.state = BuildState::Succeeded;
                    status.message = format!(
                        "image {} built on {} and installed; activate it on Boot images",
                        status.version, self.name
                    );
                }
                Err(e) => {
                    status.state = BuildState::Failed;
                    status.message = format!("built, but the upload failed: {e}");
                }
            }
        } else if exit.success() {
            status.state = BuildState::Succeeded;
            status.message = format!(
                "image {} installed; activate it on Boot images",
                status.version
            );
        } else {
            status.state = BuildState::Failed;
            let tail = fs::read_to_string(self.log_path(&id)).unwrap_or_default();
            let last = tail
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .to_string();
            status.message = format!("{exit}: {}", last.chars().take(300).collect::<String>());
        }
        self.log_line(&id, &format!("=== {} ===", status.state.label()));
        eprintln!("build {id} {}", status.state.label());
        self.ship_log(&id);
        self.save(&status);
        self.shipped.remove(&id);
    }

    fn tick(&mut self) {
        if self.remote.is_none() && self.builds.join("check.request").exists() {
            let _ = fs::remove_file(self.builds.join("check.request"));
            let info = check_upstream();
            let _ = write_json(&self.builds.join("upstream.json"), &info);
        }
        if let Some(id) = self.running.as_ref().map(|r| r.status.id.clone()) {
            self.ship_log(&id);
        }
        self.poll_running();
        if self.running.is_none() {
            if let Some((file, req)) = self.next_request() {
                self.start(file, req);
            }
        }
        self.heartbeat();
    }
}

fn serve() -> ExitCode {
    let external = PathBuf::from(env("DMRBOOT_EXTERNAL", "/src/os/external"));
    let server = env("DMRBOOT_SERVER_URL", "");
    let cache = PathBuf::from(env("DMRBOOT_CACHE", "/cache"));
    let (builds, remote, name) = if server.is_empty() {
        // Local: share the boot server's data folder.
        let data = PathBuf::from(env("DMRBOOT_DATA", "/data"));
        let builds = data.join(BUILDS_DIR);
        if let Err(e) = fs::create_dir_all(builds.join(QUEUE_DIR))
            .and_then(|_| fs::create_dir_all(data.join("images")))
        {
            eprintln!("cannot use {}: {e}", data.display());
            return ExitCode::FAILURE;
        }
        (builds, None, "local".to_string())
    } else {
        let token = env("DMRBOOT_BUILDER_TOKEN", "");
        if token.is_empty() {
            eprintln!("DMRBOOT_SERVER_URL is set but DMRBOOT_BUILDER_TOKEN is not; create a token on the server's Boot images page");
            return ExitCode::FAILURE;
        }
        let host = fs::read_to_string("/etc/hostname").unwrap_or_default();
        let name: String = env("DMRBOOT_BUILDER_NAME", host.trim())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(40)
            .collect();
        let name = if name.is_empty() || name == "local" {
            "remote".to_string()
        } else {
            name
        };
        let builds = cache.join("remote-builds");
        if let Err(e) = fs::create_dir_all(&builds) {
            eprintln!("cannot use {}: {e}", builds.display());
            return ExitCode::FAILURE;
        }
        (builds, Some(Remote::new(&server, &token)), name)
    };
    let mut svc = Service {
        builds,
        script: env("DMRBOOT_BUILD_SCRIPT", "/src/os/builder-entrypoint.sh"),
        defaults: read_defaults(&external),
        running: None,
        name,
        remote,
        shipped: HashMap::new(),
        unsent: None,
        images_out: cache.join("output/images"),
    };
    svc.recover();
    eprintln!(
        "dmrboot-builder {} as {} ({}), kernel {} by default",
        env!("CARGO_PKG_VERSION"),
        svc.name,
        svc.remote
            .as_ref()
            .map(|r| format!("server {}", r.url))
            .unwrap_or_else(|| format!("watching {}", svc.builds.display())),
        svc.defaults.kernel
    );
    loop {
        svc.tick();
        thread::sleep(Duration::from_secs(2));
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        None | Some("serve") => serve(),
        Some("build") => {
            let script = env("DMRBOOT_BUILD_SCRIPT", "/src/os/builder-entrypoint.sh");
            let err = Command::new("sh").arg(script).args(&args[2..]).exec();
            eprintln!("cannot run the build script: {err}");
            ExitCode::FAILURE
        }
        Some("check") => {
            let info = check_upstream();
            println!(
                "{}",
                serde_json::to_string_pretty(&info).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("usage: dmrboot-builder [serve | build VERSION | check] (got {other})");
            let _ = File::open("/dev/null");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_from_external_tree() {
        let ext = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../os/external");
        let d = read_defaults(&ext);
        assert!(is_commit(&d.kernel), "{d:?}");
        assert!(is_commit(&d.mmdvmhost), "{d:?}");
        assert!(is_commit(&d.dmrgateway), "{d:?}");
        assert!(is_commit(&d.p25clients), "{d:?}");
        assert!(is_commit(&d.dstargateway), "{d:?}");
        assert!(is_commit(&d.nxdnclients), "{d:?}");
        assert!(is_commit(&d.mmdvmdisplay), "{d:?}");
    }

    #[test]
    fn kernel_branch_listing() {
        let out = "21b410140c47ffab5668399f6f143c7d7b935c8b\trefs/heads/rpi-6.12.y\n\
                   1111111111111111111111111111111111111111\trefs/heads/rpi-6.6.y\n\
                   2222222222222222222222222222222222222222\trefs/heads/rpi-6.18.y\n\
                   3333333333333333333333333333333333333333\trefs/heads/rpi-6.12.y-test\n\
                   4444444444444444444444444444444444444444\trefs/heads/master\n";
        let b = kernel_branches(out);
        let names: Vec<_> = b.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["rpi-6.18.y", "rpi-6.12.y", "rpi-6.6.y"]);
    }
}
