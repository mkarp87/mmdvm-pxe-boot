//! The local login: one account (uid 0, full admin rights on the appliance)
//! for the console and SSH, plus a supervised Dropbear with the host key the
//! server keeps for this Pi. Everything lives in RAM like the rest of the OS.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use base64::Engine;
use dmrboot_core::wire::SshLogin;

use crate::state::Shared;
use crate::sys::env;

/// Marks the lines the agent adds to passwd/shadow.
const GECOS: &str = "dmrboot login";

struct Paths {
    etc: PathBuf,
    home: PathBuf,
    port: String,
    dropbear: String,
    /// Where the host key lives: always a real RAM directory, because
    /// /etc/dropbear can be a dangling link on a read-only root.
    keydir: PathBuf,
}

fn paths() -> &'static Paths {
    static P: OnceLock<Paths> = OnceLock::new();
    P.get_or_init(|| Paths {
        etc: PathBuf::from(env("DMRBOOT_ETC", "/etc")),
        home: PathBuf::from(env("DMRBOOT_HOME", "/home")),
        port: env("DMRBOOT_SSH_PORT", "22"),
        dropbear: env("DMRBOOT_DROPBEAR", "/usr/sbin/dropbear"),
        keydir: PathBuf::from(env("DMRBOOT_DROPBEAR_KEYDIR", "/run/dmrboot/dropbear")),
    })
}

/// Removes our account lines, keeping everything else as it was.
fn strip_ours(text: &str, users: &[String]) -> String {
    text.lines()
        .filter(|l| {
            let name = l.split(':').next().unwrap_or("");
            !(l.contains(GECOS) || users.iter().any(|u| u == name))
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

fn write_mode(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    std::fs::write(path, content)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

fn ours_in_passwd(etc: &Path) -> Vec<String> {
    std::fs::read_to_string(etc.join("passwd"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(GECOS))
        .filter_map(|l| l.split(':').next().map(String::from))
        .collect()
}

/// Writes the account, keys and host key. `None` removes the account.
fn install(login: Option<&SshLogin>) -> Result<(), String> {
    let p = paths();
    let mut remove = ours_in_passwd(&p.etc);
    if let Some(l) = login {
        remove.push(l.user.clone());
    }
    let passwd =
        std::fs::read_to_string(p.etc.join("passwd")).map_err(|e| format!("passwd: {e}"))?;
    let shadow = std::fs::read_to_string(p.etc.join("shadow")).unwrap_or_default();
    let mut passwd = strip_ours(&passwd, &remove);
    let mut shadow = strip_ours(&shadow, &remove);
    if let Some(l) = login {
        let home = p.home.join(&l.user);
        passwd.push_str(&format!(
            "{}:x:0:0:{GECOS}:{}:/bin/sh\n",
            l.user,
            home.display()
        ));
        // "*" locks password login when only keys are set.
        let hash = if l.password_hash.starts_with('$') {
            l.password_hash.as_str()
        } else {
            "*"
        };
        shadow.push_str(&format!("{}:{hash}:20000:0:99999:7:::\n", l.user));
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).map_err(|e| format!("{}: {e}", ssh_dir.display()))?;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).ok();
        std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o700)).ok();
        let keys: String = l.authorized_keys.iter().map(|k| format!("{k}\n")).collect();
        write_mode(&ssh_dir.join("authorized_keys"), keys.as_bytes(), 0o600)
            .map_err(|e| format!("authorized_keys: {e}"))?;
        let key = base64::engine::general_purpose::STANDARD
            .decode(&l.host_key)
            .map_err(|_| "bad host key from the server".to_string())?;
        let dir = &p.keydir;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_mode(&dir.join("dropbear_ed25519_host_key"), &key, 0o600)
            .map_err(|e| format!("host key: {e}"))?;
    }
    write_mode(&p.etc.join("passwd"), passwd.as_bytes(), 0o644)
        .map_err(|e| format!("passwd: {e}"))?;
    write_mode(&p.etc.join("shadow"), shadow.as_bytes(), 0o600)
        .map_err(|e| format!("shadow: {e}"))?;
    Ok(())
}

fn start_dropbear(shared: &Shared, l: &SshLogin) -> Option<Child> {
    let p = paths();
    let key = p.keydir.join("dropbear_ed25519_host_key");
    let mut cmd = Command::new(&p.dropbear);
    cmd.args(["-F", "-E", "-p", &p.port, "-r"]).arg(&key);
    if l.password_hash.is_empty() {
        cmd.arg("-s"); // keys only
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    match cmd.spawn() {
        Ok(mut c) => {
            if let Some(err) = c.stderr.take() {
                let sh = shared.clone();
                thread::spawn(move || {
                    for line in BufReader::new(err).lines().map_while(Result::ok) {
                        sh.log(
                            "dropbear",
                            format!(
                                "S: {} dropbear: {}",
                                crate::state::clock(),
                                dropbear_msg(&line)
                            ),
                        );
                    }
                });
            }
            shared.agent_log(format!("SSH on port {} for user {}", p.port, l.user));
            Some(c)
        }
        Err(e) => {
            shared.agent_log(format!("could not start dropbear: {e}"));
            None
        }
    }
}

/// Strips Dropbear's "[pid] Mon dd hh:mm:ss " prefix.
fn dropbear_msg(line: &str) -> &str {
    let rest = match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((_, r)) => r,
        None => return line,
    };
    if rest.len() > 16 && rest.as_bytes()[15] == b' ' && rest.as_bytes()[9] == b':' {
        &rest[16..]
    } else {
        rest
    }
}

fn stop(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Applies the login whenever it changes and keeps Dropbear running.
pub fn run(shared: Shared) {
    if !crate::sys::may_change_system() && std::env::var("DMRBOOT_ETC").is_err() {
        return;
    }
    let mut applied: Option<Option<SshLogin>> = None;
    let mut installed_ok = true;
    let mut last_try: Option<std::time::Instant> = None;
    let mut child: Option<Child> = None;
    let mut last_start: Option<std::time::Instant> = None;
    loop {
        let want = shared.lock().ssh.clone();
        let retry = !installed_ok && last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if applied.as_ref() != Some(&want) || retry {
            stop(&mut child);
            last_start = None;
            last_try = Some(std::time::Instant::now());
            installed_ok = false;
            match install(want.as_ref()) {
                Ok(()) => {
                    installed_ok = true;
                    if want.is_none() && applied.as_ref().is_some_and(|a| a.is_some()) {
                        shared.agent_log("SSH turned off");
                    }
                }
                Err(e) => shared.agent_log(format!("setting up the login failed: {e}")),
            }
            applied = Some(want.clone());
        }
        if let (Some(l), true) = (&want, installed_ok) {
            let dead = match child.as_mut() {
                Some(c) => !matches!(c.try_wait(), Ok(None)),
                None => true,
            };
            // Don't spin if Dropbear keeps exiting (port taken, bad key).
            let may_start = last_start.is_none_or(|t| t.elapsed() > Duration::from_secs(30));
            if dead && may_start {
                if let Some(Ok(Some(st))) = child.as_mut().map(|c| c.try_wait()) {
                    shared.agent_log(format!("dropbear exited ({st}); restarting"));
                }
                child = start_dropbear(&shared, l);
                last_start = Some(std::time::Instant::now());
            }
        }
        thread::sleep(Duration::from_secs(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropbear_prefix() {
        assert_eq!(
            dropbear_msg("[5354] Dec 06 16:12:32 Not backgrounding"),
            "Not backgrounding"
        );
        assert_eq!(dropbear_msg("plain"), "plain");
    }

    #[test]
    fn strips_only_our_lines() {
        let passwd = "root:x:0:0:root:/root:/bin/sh\npi-admin:x:0:0:dmrboot login:/home/pi-admin:/bin/sh\nmosquitto:x:100:100::/:/bin/false\n";
        let out = strip_ours(passwd, &["pi-admin".into()]);
        assert_eq!(
            out,
            "root:x:0:0:root:/root:/bin/sh\nmosquitto:x:100:100::/:/bin/false\n"
        );
    }
}
