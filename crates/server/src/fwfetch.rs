//! Downloads modem firmware from the MMDVM_HS GitHub releases and keeps it in
//! the firmware store, so nobody has to find the files by hand.

use std::io::Read;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::db::{now, Db};

const API: &str = "https://api.github.com/repos/juribeparada/MMDVM_HS/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/juribeparada/MMDVM_HS/releases/download/";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

/// The release tag and its `.bin` firmware files, from the GitHub API JSON.
pub fn parse_release(json: &str) -> Result<(String, Vec<Asset>)> {
    let v: serde_json::Value = serde_json::from_str(json).context("bad release JSON")?;
    let tag = v["tag_name"].as_str().context("no tag_name")?.to_string();
    let mut out = Vec::new();
    for a in v["assets"].as_array().context("no assets")? {
        let (Some(name), Some(url)) = (a["name"].as_str(), a["browser_download_url"].as_str())
        else {
            continue;
        };
        if !name.ends_with(".bin") || !url.starts_with(DOWNLOAD_PREFIX) {
            continue;
        }
        let clean: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        out.push(Asset {
            name: clean,
            url: url.to_string(),
        });
    }
    if out.is_empty() {
        bail!("release {tag} has no .bin firmware files");
    }
    Ok((tag, out))
}

fn get(url: &str) -> Result<ureq::Body> {
    let resp = ureq::get(url)
        .header("User-Agent", "mmdvm-pxe-boot")
        .config()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .call()
        .with_context(|| format!("downloading {url}"))?;
    Ok(resp.into_body())
}

/// Fetches the newest MMDVM_HS release and stores every firmware file not
/// already present. Returns the tag and how many files were new. Blocking.
pub fn fetch_latest(db: &Db, data_dir: &std::path::Path, by: &str) -> Result<(String, usize)> {
    let res = (|| {
        let mut body = get(API)?;
        let json = body.read_to_string().context("reading the release")?;
        let (tag, assets) = parse_release(&json)?;
        let mut added = 0;
        for a in assets {
            let mut data = Vec::new();
            get(&a.url)?
                .as_reader()
                .take(MAX_BYTES + 1)
                .read_to_end(&mut data)?;
            if data.is_empty() || data.len() as u64 > MAX_BYTES {
                continue;
            }
            let sha = hex::encode(Sha256::digest(&data));
            let known = db.firmware()?.iter().any(|f| f.sha256 == sha);
            std::fs::write(data_dir.join("firmware").join(&sha), &data)?;
            db.add_firmware(&sha, &format!("{tag}-{}", a.name), data.len() as i64, by)?;
            if !known {
                added += 1;
            }
        }
        db.set_setting("firmware_fetched_tag", &tag)?;
        db.set_setting("firmware_fetched_at", &now().to_string())?;
        db.set_setting("firmware_fetch_error", "")?;
        Ok((tag, added))
    })();
    if let Err(e) = &res {
        let _ = db.set_setting("firmware_fetch_error", &format!("{e:#}"));
    }
    res
}

/// Weekly check while automatic download is on.
pub fn spawn_updater(db: Db, data_dir: std::path::PathBuf) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        loop {
            let last = db.setting_i64("firmware_fetched_at", 0);
            if db.setting_bool("firmware_auto", true) && now() - last > 7 * 86_400 {
                let (d, p) = (db.clone(), data_dir.clone());
                match tokio::task::spawn_blocking(move || fetch_latest(&d, &p, "auto")).await {
                    Ok(Ok((tag, n))) => tracing::info!(%tag, new = n, "modem firmware fetched"),
                    Ok(Err(e)) => tracing::warn!("firmware download failed: {e:#}"),
                    Err(_) => {}
                }
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_bin_files_from_the_project() {
        let j = r#"{"tag_name":"v1.5.2","assets":[
          {"name":"zumspot_rpi_fw.bin","browser_download_url":"https://github.com/juribeparada/MMDVM_HS/releases/download/v1.5.2/zumspot_rpi_fw.bin"},
          {"name":"install_fw_rpi.sh","browser_download_url":"https://github.com/juribeparada/MMDVM_HS/releases/download/v1.5.2/install_fw_rpi.sh"},
          {"name":"evil.bin","browser_download_url":"https://example.com/evil.bin"}]}"#;
        let (tag, a) = parse_release(j).unwrap();
        assert_eq!(tag, "v1.5.2");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "zumspot_rpi_fw.bin");
        assert!(parse_release(r#"{"tag_name":"x","assets":[]}"#).is_err());
    }
}
