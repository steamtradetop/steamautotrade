//! Self-update support for the local Windows client.
//!
//! "Latest version" is defined by the GitHub release tag (e.g. `v0.1.2`). Each build is
//! published under a new tag, and the client compares that tag with its own compiled
//! version (`CARGO_PKG_VERSION`).
//!
//! No GitHub API is used (unauthenticated API is rate-limited): the client follows the
//! `/releases/latest` redirect to read the tag, then downloads `Steamtop.exe.sha256`
//! from the same release to verify the EXE before replacing the running file.

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};

const LATEST_URL: &str = "https://github.com/steamtradetop/steamautotrade/releases/latest";
const DOWNLOAD_BASE: &str = "https://github.com/steamtradetop/steamautotrade/releases/download";
const ASSET_NAME: &str = "Steamtop.exe";
const CHECKSUM_NAME: &str = "Steamtop.exe.sha256";

/// Result of an update check, shown in the Settings page.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub available: bool,
    /// Version compiled into the running EXE, e.g. `v0.1.1`.
    pub local_version: String,
    /// Tag of the latest GitHub release, e.g. `v0.1.2`.
    pub remote_version: String,
    pub remote_url: String,
    pub remote_sha256: String,
    pub updated_at: String,
    pub asset_size: u64,
    pub reason: String,
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("Steamtop-self-update")
        .build()
        .map_err(|e| format!("failed to build update client: {}", e))
}

/// Path of the currently running executable.
pub fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot locate Steamtop.exe: {}", e))
}

/// Parse `v0.1.2` / `0.1.2` into comparable numbers.
fn version_parts(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(|c| c == 'v' || c == 'V')
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect()
}

/// True when `remote` is newer than `local`.
fn is_newer(local: &str, remote: &str) -> bool {
    let a = version_parts(local);
    let b = version_parts(remote);
    for i in 0..a.len().max(b.len()) {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        if y > x {
            return true;
        }
        if y < x {
            return false;
        }
    }
    false
}

/// Resolve the latest release tag via the `/releases/latest` redirect, then build the
/// asset URLs from that tag. No API call, no rate limit.
async fn remote_release(client: &reqwest::Client) -> Result<(String, String, String), String> {
    let response = client
        .get(LATEST_URL)
        .send()
        .await
        .map_err(|e| format!("cannot reach GitHub releases: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub releases returned HTTP {}", response.status()));
    }
    let final_url = response.url().to_string();
    let tag = final_url
        .rsplit("/tag/")
        .next()
        .ok_or_else(|| format!("unexpected latest-release URL: {}", final_url))?
        .trim_end_matches('/')
        .to_string();
    if tag.is_empty() || !tag.starts_with('v') {
        return Err(format!("unexpected release tag: {}", tag));
    }
    let exe_url = format!("{}/{}/{}", DOWNLOAD_BASE, tag, ASSET_NAME);
    let checksum_url = format!("{}/{}/{}", DOWNLOAD_BASE, tag, CHECKSUM_NAME);
    Ok((tag, exe_url, checksum_url))
}

/// Read and validate the published checksum file.
async fn published_sha256(client: &reqwest::Client, checksum_url: &str) -> Result<String, String> {
    let response = client
        .get(checksum_url)
        .send()
        .await
        .map_err(|e| format!("cannot download checksum file: {}", e))?;
    if !response.status().is_success() {
        return Err(format!(
            "release is missing {} (HTTP {})",
            CHECKSUM_NAME,
            response.status()
        ));
    }
    let text = response
        .text()
        .await
        .map_err(|e| format!("cannot read checksum file: {}", e))?;
    let hash = text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches("sha256:")
        .to_string();
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid published checksum: {}", hash));
    }
    Ok(hash)
}

/// Compare the compiled version with the latest GitHub release tag.
pub async fn check() -> Result<UpdateInfo, String> {
    let client = http_client()?;
    let local_version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (tag, exe_url, checksum_url) = remote_release(&client).await?;
    let sha = published_sha256(&client, &checksum_url).await?;
    let available = is_newer(&local_version, &tag);
    Ok(UpdateInfo {
        available,
        local_version,
        remote_version: tag,
        remote_url: exe_url,
        remote_sha256: sha,
        updated_at: String::new(),
        asset_size: 0,
        reason: if available {
            "a newer release tag is published".into()
        } else {
            "running the latest published version".into()
        },
    })
}

/// Download, verify, swap in the new EXE, then restart.
///
/// Windows cannot overwrite a running executable: rename it to `Steamtop.old.exe`, move
/// `Steamtop.new.exe` into place, spawn the new EXE with `--wait-for-exit <old pid>`
/// (it waits for this process before binding the port), then exit this process.
pub async fn install() -> Result<String, String> {
    let client = http_client()?;
    let local_version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (tag, exe_url, checksum_url) = remote_release(&client).await?;
    if !is_newer(&local_version, &tag) {
        return Err(format!("already running {} (latest is {})", local_version, tag));
    }
    let expected = published_sha256(&client, &checksum_url).await?;

    let exe = current_exe()?;
    let dir = exe.parent().ok_or_else(|| "cannot find exe directory".to_string())?;
    let new_path = dir.join("Steamtop.new.exe");
    let old_path = dir.join("Steamtop.old.exe");

    let response = client
        .get(&exe_url)
        .send()
        .await
        .map_err(|e| format!("download failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("download returned HTTP {}", response.status()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("failed to read download: {}", e))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let got = hex::encode(hasher.finalize());
    if got != expected {
        return Err(format!(
            "downloaded file hash mismatch (expected {}, got {})",
            &expected[..12], &got[..12]
        ));
    }
    std::fs::write(&new_path, &bytes)
        .map_err(|e| format!("cannot write update file: {}", e))?;

    let _ = std::fs::remove_file(&old_path);
    std::fs::rename(&exe, &old_path)
        .map_err(|e| format!("cannot rename running EXE (close other Steamtop windows?): {}", e))?;
    if let Err(e) = std::fs::rename(&new_path, &exe) {
        let _ = std::fs::rename(&old_path, &exe);
        return Err(format!("cannot install update: {}", e));
    }
    let _ = std::fs::remove_file(&old_path);

    let pid = std::process::id().to_string();
    let _ = std::process::Command::new(&exe)
        .arg("--wait-for-exit")
        .arg(pid)
        .spawn();

    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        std::process::exit(0);
    });

    Ok(format!("updated to {}; Steamtop is restarting", tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(is_newer("v0.1.0", "v0.1.1"));
        assert!(is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("v0.1.2", "v0.1.2"));
        assert!(!is_newer("v0.2.0", "v0.1.9"));
    }

    #[test]
    fn current_exe_is_found() {
        assert!(current_exe().is_ok());
    }
}
