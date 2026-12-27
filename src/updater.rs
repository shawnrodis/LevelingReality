//! Automatic updates from GitHub releases: check on every opening
//! (no throttle), banner when a newer version or same-version
//! patch (asset fingerprint change) is found. Install verifies
//! size and, on Windows, the MZ header; failure installs nothing.

use std::path::PathBuf;

pub const REPO: &str = "shawnrodis/LevelingReality";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub fingerprint: String,
}

fn asset_matches(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    { name.ends_with(".exe") && name.contains("Setup") }
    #[cfg(target_os = "macos")]
    { name.ends_with(".dmg") }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { let _ = name; false }
}

pub fn check_latest() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = ureq::get(&url)
        .set("User-Agent", "LevelingReality")
        .call().map_err(|e| match e {
            ureq::Error::Status(code, _) =>
                format!("update check HTTP {code}"),
            other => format!("update check transport error: {other}"),
        })?;
    let v: serde_json::Value = resp.into_json().map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
    for a in v["assets"].as_array().cloned().unwrap_or_default() {
        let name = a["name"].as_str().unwrap_or("").to_string();
        if asset_matches(&name) {
            let size = a["size"].as_u64().unwrap_or(0);
            let updated = a["updated_at"].as_str().unwrap_or("");
            let digest = a["digest"].as_str().unwrap_or("");
            return Ok(Some(Release {
                version: tag,
                asset_url: a["browser_download_url"].as_str().unwrap_or("").into(),
                fingerprint: format!("{name}|{size}|{updated}|{digest}"),
                asset_name: name,
                asset_size: size,
            }));
        }
    }
    Ok(None)
}

fn version_tuple(v: &str) -> (u64, u64, u64) {
    let mut p = v.split('.').map(|s| s.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

/// Some(release) when an update/patch should be offered.
/// First check at the current version baselines the fingerprint
/// so a fresh install is never nagged about itself.
pub fn update_available(rel: &Release) -> bool {
    let cur = version_tuple(VERSION);
    let new = version_tuple(&rel.version);
    if new > cur {
        crate::diag::log(format!(
            "update available: v{} is newer than v{VERSION}", rel.version));
        return true;
    }
    if new < cur {
        crate::diag::log(format!(
            "update check: latest v{} is older than v{VERSION}, ignoring",
            rel.version));
        return false;
    }
    // Same version: patch if fingerprint differs from baseline.
    let path = crate::diag::fingerprint_path();
    match std::fs::read_to_string(&path) {
        Ok(saved) => {
            let patch = saved.trim() != rel.fingerprint;
            crate::diag::log(if patch {
                format!("update available: same-version patch v{} (asset fingerprint changed; latest {}, baseline {})",
                    rel.version, crate::diag::short_fingerprint(&rel.fingerprint),
                    crate::diag::short_fingerprint(saved.trim()))
            } else {
                format!("update check: v{} fingerprint matches installed baseline ({})",
                    rel.version, crate::diag::short_fingerprint(&rel.fingerprint))
            });
            patch
        }
        Err(_) => {
            let _ = std::fs::create_dir_all(crate::diag::app_dir());
            let _ = std::fs::write(&path, &rel.fingerprint);
            crate::diag::log(format!(
                "update check: baselined v{} asset fingerprint (first check at this version; {})",
                rel.version, crate::diag::short_fingerprint(&rel.fingerprint)));
            false
        }
    }
}

/// Download + verify + install. Windows: silent NSIS via a delayed
/// script after this process exits. Mac: open the DMG to drag in.
/// Returns Ok(true) when the app should exit for the install.
pub fn download_and_install(rel: &Release) -> Result<bool, String> {
    let resp = ureq::get(&rel.asset_url)
        .set("User-Agent", "LevelingReality")
        .call().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    use std::io::Read;
    resp.into_reader().take(rel.asset_size + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("download read failed [{}]: {e}",
            crate::diag::io_error_code(&e)))?;
    if bytes.len() as u64 != rel.asset_size || bytes.is_empty() {
        return Err("Download failed (size mismatch)".into());
    }
    #[cfg(target_os = "windows")]
    if !(bytes.len() > 2 && &bytes[0..2] == b"MZ") {
        return Err("Download failed (not an installer)".into());
    }
    let dir = std::env::temp_dir().join("leveling-reality-update");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("update staging dir failed [{}]: {e}",
            crate::diag::io_error_code(&e)))?;
    let file: PathBuf = dir.join(&rel.asset_name);
    std::fs::write(&file, &bytes)
        .map_err(|e| format!("update staging write failed [{}]: {e}",
            crate::diag::io_error_code(&e)))?;
    // Remember fingerprint so the patched build baselines itself.
    let _ = std::fs::create_dir_all(crate::diag::app_dir());
    let _ = std::fs::write(crate::diag::fingerprint_path(), &rel.fingerprint);
    crate::diag::log(format!("update downloaded and size-verified {} ({} bytes)", rel.asset_name, bytes.len()));
    #[cfg(target_os = "windows")]
    {
        // Delayed silent install after exit; relaunch after.
        let exe = std::env::current_exe().unwrap_or_default();
        let script = dir.join("install.cmd");
        let body = format!(
            "@echo off\r\ntimeout /t 2 /nobreak >nul\r\n\"{}\" /S\r\nstart \"\" \"{}\"\r\n",
            file.display(), exe.display());
        std::fs::write(&script, body).map_err(|e| e.to_string())?;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", "/min", &script.to_string_lossy()])
            .spawn().map_err(|e| e.to_string())?;
        Ok(true)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(&file)
            .spawn().map_err(|e| e.to_string())?;
        Ok(false) // DMG opens; drag to Applications, app stays open
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { Ok(false) }
}
