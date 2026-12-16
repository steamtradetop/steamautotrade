//! Self-update support for the local Windows client.
//!
//! "Latest version" is defined by the GitHub release tag (e.g. `v0.1.2`). Each build is
//! published under a new tag, and the client compares that tag with its own compiled
//! version (`CARGO_PKG_VERSION`). The published EXE's SHA256 is still verified after
//! download so a corrupted or tampered asset is never installed.

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const RELEASES_API: &str = "https://api.github.com/repos/steamtradetop/steamautotrade/releases/latest";
const ASSET_NAME: &str = "Steamtop.exe";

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

/// Fetch the latest release tag and its `Steamtop.exe` asset metadata.
async fn remote_asset(client: &reqwest::Client) -> Result<(String, String, String, String, u64), String> {
    let response = client
        .get(RELEASES_API)
        .send()
        .await
        .map_err(|e| format!("cannot reach GitHub releases: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub releases returned HTTP {}", response.status()));
    }
    let json: Value = response
        .json()
        .await
        .map_err(|e| format!("invalid GitHub response: {}", e))?;
    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "GitHub response has no tag_name".to_string())?
        .to_string();
    let assets = json
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "GitHub response has no assets".to_string())?;
    let asset = assets
        .iter()
        .find(|a| a.get("name").and_then(|v| v.as_str()) == Some(ASSET_NAME))
        .ok_or_else(|| format!("latest release has no {} asset", ASSET_NAME))?;
    let digest = asset
        .get("digest")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "release asset has no sha256 digest".to_string())?;
    let remote_sha = digest
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("unexpected digest format: {}", digest))?
        .to_string();
    if remote_sha.len() != 64 {
        return Err(format!("invalid sha256 digest length: {}", remote_sha.len()));
    }
    let url = asset
        .get("browser_download_url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "release asset has no download URL".to_string())?
        .to_string();
    let updated_at = asset
        .get("updated_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    Ok((tag, remote_sha, url, updated_at, size))
}

/// Compare the compiled version with the latest GitHub release tag.
pub async fn check() -> Result<UpdateInfo, String> {
    let client = http_client()?;
    let local_version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (tag, remote_sha, url, updated_at, size) = remote_asset(&client).await?;
    let available = is_newer(&local_version, &tag);
    Ok(UpdateInfo {
        available,
        local_version,
        remote_version: tag,
        remote_url: url,
        remote_sha256: remote_sha,
        updated_at,
        asset_size: size,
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
    let (tag, remote_sha, url, _, _) = remote_asset(&client).await?;
    if !is_newer(&local_version, &tag) {
        return Err(format!("already running {} (latest is {})", local_version, tag));
    }

    let exe = current_exe()?;
    let dir = exe.parent().ok_or_else(|| "cannot find exe directory".to_string())?;
    let new_path = dir.join("Steamtop.new.exe");
    let old_path = dir.join("Steamtop.old.exe");

    let response = client
        .get(&url)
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
    if got != remote_sha {
        return Err(format!(
            "downloaded file hash mismatch (expected {}, got {})",
            &remote_sha[..12], &got[..12]
        ));
    }
    std::fs::write(&new_path, &bytes)
        .map_err(|e| format!("cannot write update file: {}", e))?;

    // Remove a stale backup from a previous failed attempt.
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
