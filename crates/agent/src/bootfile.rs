//! Writing a small file onto the SD card's boot partition, which is mounted
//! read-only the rest of the time.

use std::path::Path;

use crate::{sd, sys};

/// Writes `name` on the card, or with `None` removes it.
pub fn store(name: &str, data: Option<&[u8]>) -> Result<(), String> {
    let dir = sys::boot_dir();
    if sys::may_change_system() {
        // Nothing else may unmount or rewrite the card meanwhile.
        let _card = sd::card_lock();
        let mounted = std::fs::read_to_string("/proc/mounts")
            .map(|m| {
                m.lines()
                    .any(|l| l.split_whitespace().nth(1) == Some("/boot"))
            })
            .unwrap_or(false);
        if !mounted {
            return Err(
                "nothing to save to: this Pi did not start from its SD card. Write a card and \
                 start from it first"
                    .into(),
            );
        }
        sys::run("mount", &["-o", "remount,rw", "/boot"])?;
        let written = write(&dir, name, data);
        let _ = sys::run("sync", &[]);
        if let Err(e) = sys::run("mount", &["-o", "remount,ro", "/boot"]) {
            return Err(format!("saved, but the card stayed writable: {e}"));
        }
        written
    } else {
        write(&dir, name, data)
    }
}

/// Replaces the file in one step, so a power cut leaves old or new.
fn write(dir: &Path, name: &str, data: Option<&[u8]>) -> Result<(), String> {
    let file = dir.join(name);
    let result = match data {
        Some(data) => {
            let temp = file.with_extension("new");
            std::fs::write(&temp, data)
                .and_then(|()| std::fs::File::open(&temp)?.sync_all())
                .and_then(|()| std::fs::rename(&temp, &file))
        }
        None => match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    result.map_err(|e| format!("could not write the card: {e}"))
}
