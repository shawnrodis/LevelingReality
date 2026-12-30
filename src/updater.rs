//! Automatic updates from GitHub releases: check on every opening
//! (no throttle), banner when a newer version or same-version
//! patch (asset fingerprint change) is found. Install verifies
//! size and, on Windows, the MZ header; failure installs nothing.
//! A failed install backs that exact asset fingerprint off for
//! 24h (update-backoff.txt: fingerprint + expiry, same pattern
//! as Mastering Reality) so auto-install cannot loop every
//! opening; a new fingerprint is never blocked, success clears
//! the backoff, and Reinstall / patch or Update now bypasses it.
//! The fingerprint baseline is only promoted after a successful
//! install (pending-fingerprint.txt until then), so a failed
//! install is offered again after the backoff instead of being
//! baselined away permanently.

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
            ureq::Error::Status(code, r) => {
                crate::diag::record_clock_skew(r.header("date"));
                format!("update check HTTP {code}")
            }
            other => format!("update check transport error: {other}"),
        })?;
    crate::diag::record_clock_skew(resp.header("date"));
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

/// Failed-install backoff: at most a day, per fingerprint.
pub const BACKOFF_SECS: u64 = 24 * 60 * 60;

fn backoff_path() -> PathBuf {
    crate::diag::app_dir().join("update-backoff.txt")
}
fn pending_path() -> PathBuf {
    crate::diag::app_dir().join("pending-fingerprint.txt")
}
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

/// Expiry from backoff file text (`fingerprint\nuntil_unix`)
/// when it blocks `fingerprint` at `now`. A different (new)
/// fingerprint, an expired entry, or a malformed file never
/// blocks. Pure.
pub fn parse_backoff(text: &str, fingerprint: &str, now: u64)
    -> Option<u64>
{
    let mut lines = text.lines();
    if lines.next()?.trim() != fingerprint { return None; }
    let until: u64 = lines.next()?.trim().parse().ok()?;
    (until > now).then_some(until)
}

/// Some(expiry) while auto-install of this exact asset is
/// backed off after a failed attempt.
pub fn backoff_until(rel: &Release) -> Option<u64> {
    let text = std::fs::read_to_string(backoff_path()).ok()?;
    parse_backoff(&text, &rel.fingerprint, now_secs())
}

pub fn record_backoff(fingerprint: &str) {
    let until = now_secs() + BACKOFF_SECS;
    let _ = std::fs::create_dir_all(crate::diag::app_dir());
    let _ = std::fs::write(backoff_path(),
        format!("{fingerprint}\n{until}\n"));
    crate::diag::log(format!(
        "auto-update: failed install backed off 24h for {}          (until unix {until}); a new fingerprint or Reinstall          / patch is not blocked",
        crate::diag::short_fingerprint(fingerprint)));
}

pub fn clear_backoff() {
    if std::fs::remove_file(backoff_path()).is_ok() {
        crate::diag::log("auto-update: install backoff cleared");
    }
}

/// Pending file: `fingerprint\nbuild-stamp-of-downloader`.
/// Promote to the installed baseline only when a different
/// build is running (the patched build itself) — the same
/// build reopening means the install never landed.
pub fn parse_pending(text: &str) -> Option<(&str, &str)> {
    let mut lines = text.lines();
    Some((lines.next()?.trim(), lines.next()?.trim()))
}

fn write_pending(fingerprint: &str) {
    let _ = std::fs::create_dir_all(crate::diag::app_dir());
    let _ = std::fs::write(pending_path(),
        format!("{fingerprint}\n{}\n", crate::diag::BUILD));
}
fn clear_pending() { let _ = std::fs::remove_file(pending_path()); }

/// Helper-side success: promote pending to baseline and clear
/// any backoff. Returns the promoted fingerprint, if any.
fn promote_pending() -> Option<String> {
    let text = std::fs::read_to_string(pending_path()).ok()?;
    let (fp, _) = parse_pending(&text)?;
    let fp = fp.to_string();
    let _ = std::fs::create_dir_all(crate::diag::app_dir());
    let _ = std::fs::write(crate::diag::fingerprint_path(), &fp);
    clear_pending();
    clear_backoff();
    Some(fp)
}

/// Helper-side failure: back the pending fingerprint off and
/// drop pending, leaving the old baseline untouched so the
/// patch is offered again once the backoff expires.
fn fail_pending() {
    if let Ok(text) = std::fs::read_to_string(pending_path()) {
        if let Some((fp, _)) = parse_pending(&text) {
            record_backoff(&fp.to_string());
        }
    }
    clear_pending();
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
    // Same version: a pending fingerprint matching the latest
    // asset, seen by a different build than the one that
    // downloaded it, means the patched build is now running:
    // promote it to the baseline and clear any backoff.
    if let Ok(text) = std::fs::read_to_string(pending_path()) {
        if let Some((fp, build)) = parse_pending(&text) {
            if fp == rel.fingerprint && build != crate::diag::BUILD {
                promote_pending();
                crate::diag::log(format!(
                    "update check: pending fingerprint promoted                      to installed baseline ({})",
                    crate::diag::short_fingerprint(fp)));
                return false;
            }
        }
    }
    // Patch if fingerprint differs from baseline.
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

/// Download + verify + install. Windows: silent NSIS via a hidden
/// helper copy after this process exits. Mac: open the DMG to drag in.
/// Returns Ok(true) when the app should exit for the install.
pub fn download_and_install(rel: &Release) -> Result<bool, String> {
    match download_and_install_inner(rel) {
        Ok(done) => Ok(done),
        Err(e) => {
            // Never loop auto-install on a failing asset, and
            // never leave it baselined/pending as if installed.
            clear_pending();
            record_backoff(&rel.fingerprint);
            Err(e)
        }
    }
}

fn download_and_install_inner(rel: &Release) -> Result<bool, String> {
    let dir = std::env::temp_dir().join("leveling-reality-update");
    let resp = ureq::get(&rel.asset_url)
        .set("User-Agent", "LevelingReality")
        .call().map_err(|e| e.to_string())?;
    // Before the body downloads: free disk on the staging
    // volume + clock skew vs GitHub's Date header.
    crate::diag::log_update_preflight(&dir, rel.asset_size,
        resp.header("date"));
    crate::diag::set_update_status(&format!(
        "downloading update v{}", rel.version));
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
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("update staging dir failed [{}]: {e}",
            crate::diag::io_error_code(&e)))?;
    let file: PathBuf = dir.join(&rel.asset_name);
    std::fs::write(&file, &bytes)
        .map_err(|e| format!("update staging write failed [{}]: {e}",
            crate::diag::io_error_code(&e)))?;
    // Pending, not baseline: promoted only after the install
    // succeeds (helper on Windows; the patched build's first
    // check on Mac), so a failure stays offerable.
    write_pending(&rel.fingerprint);
    crate::diag::log(format!("update downloaded and size-verified {} ({} bytes)", rel.asset_name, bytes.len()));
    #[cfg(target_os = "windows")]
    {
        // Hidden helper copy installs silently after this
        // process exits, then relaunches — no console.
        let _ = std::fs::remove_file(dir.join("install.cmd"));
        spawn_apply_update_helper(&file, &[])?;
        Ok(true)
    }
    #[cfg(target_os = "macos")]
    {
        let child = std::process::Command::new("open").arg(&file)
            .spawn().map_err(|e| e.to_string())?;
        crate::diag::log_spawn("auto-update: open DMG for drag-install",
            "open", &[file.to_string_lossy().into_owned()],
            child.id(), None);
        // Manual drag-install: if it never lands, don't nag
        // every opening — back this fingerprint off a day
        // (Reinstall / patch bypasses). If it lands, the new
        // build promotes pending and clears the backoff.
        record_backoff(&rel.fingerprint);
        Ok(false) // DMG opens; drag to Applications, app stays open
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { Ok(false) }
}

// ---- self-update helper (no cmd.exe, no batch file) ----
// The old flow wrote install.cmd and ran it via
// `cmd /C start "" /min`: CREATE_NO_WINDOW covered only the
// outer cmd, and `start` spawned a fresh console for the batch
// that stayed open as an empty C:\Windows\System32 window
// (field report 2026-12-28). Same fix as Picket (2026-12-19):
// copy this exe to the update temp dir — a copy, because
// Windows locks the running installed exe and the installer
// could not overwrite it — and spawn the copy hidden in
// --apply-update mode. It waits for this process to exit,
// runs the installer silently, relaunches, and exits. No
// console is ever created.
pub const APPLY_UPDATE_FLAG: &str = "--apply-update";
/// CREATE_NO_WINDOW | DETACHED_PROCESS for the helper spawn.
const HELPER_CREATION_FLAGS: u32 = 0x0800_0000 | 0x0000_0008;

#[derive(Debug, PartialEq)]
struct ApplyUpdate {
    installer: PathBuf,
    relaunch: PathBuf,
    parent_pid: u32,
    relaunch_args: Vec<String>,
}

/// `--apply-update <installer> <relaunch-exe> <parent-pid>
/// [relaunch args...]`. None when not helper mode; Some(Err)
/// when the flag is present but malformed (never fall through
/// to the GUI from a broken helper invocation).
fn parse_apply_update(args: &[String])
    -> Option<Result<ApplyUpdate, String>> {
    if args.first().map(|a| a.as_str()) != Some(APPLY_UPDATE_FLAG) {
        return None;
    }
    let (Some(installer), Some(relaunch), Some(pid)) =
        (args.get(1), args.get(2), args.get(3)) else {
        return Some(Err(format!(
            "usage: {APPLY_UPDATE_FLAG} <installer> <relaunch-exe> \
             <parent-pid> [relaunch args...]")));
    };
    match pid.parse::<u32>() {
        Ok(parent_pid) => Some(Ok(ApplyUpdate {
            installer: PathBuf::from(installer),
            relaunch: PathBuf::from(relaunch),
            parent_pid,
            relaunch_args: args[4..].to_vec(),
        })),
        Err(_) => Some(Err(format!("bad parent pid {pid:?}"))),
    }
}

fn apply_update_args(installer: &std::path::Path,
                     relaunch: &std::path::Path, parent_pid: u32,
                     relaunch_args: &[&str]) -> Vec<String> {
    let mut v = vec![APPLY_UPDATE_FLAG.to_string(),
        installer.to_string_lossy().into_owned(),
        relaunch.to_string_lossy().into_owned(),
        parent_pid.to_string()];
    v.extend(relaunch_args.iter().map(|a| a.to_string()));
    v
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() { return false; }
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys.process(sysinfo::Pid::from_u32(pid)).is_some()
}

/// Entry point checked in main() before the GUI and before
/// single-instance: true when this process is the update
/// helper (handled, exit now), false for a normal launch.
pub fn run_apply_update_helper_if_requested() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_apply_update(&args) {
        None => false,
        Some(Err(e)) => {
            crate::diag::log(format!(
                "apply-update helper: app=LevelingReality pid={} start (malformed invocation: {e}); exit",
                std::process::id()));
            true
        }
        Some(Ok(job)) => { run_apply_update(&job); true }
    }
}

fn run_apply_update(job: &ApplyUpdate) {
    crate::diag::log(format!(
        "apply-update helper start: app=LevelingReality pid={} parent_pid={} installer={} relaunch={} relaunch_args={:?}",
        std::process::id(), job.parent_pid,
        job.installer.display(), job.relaunch.display(),
        job.relaunch_args));
    // Wait for the old process to exit so the installer can
    // overwrite its exe (max 60s, Picket's cap).
    let mut parent_gone = false;
    for _ in 0..120 {
        if !process_alive(job.parent_pid) {
            parent_gone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if !parent_gone {
        // Never overwrite a running exe, and never relaunch a
        // second copy beside the stuck one. The next update
        // check / Reinstall retries.
        crate::diag::log(format!(
            "apply-update helper: parent pid={} still running \
             after 60s, aborting install (no relaunch)",
            job.parent_pid));
        fail_pending();
        crate::diag::log(format!(
            "apply-update helper exit: pid={} reason=parent-still-running",
            std::process::id()));
        return;
    }
    crate::diag::log(format!(
        "apply-update helper: parent pid={} exited, settling 1s",
        job.parent_pid));
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut cmd = std::process::Command::new(&job.installer);
    cmd.arg("/S")
        .stdin(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let installer_ok = match cmd.spawn() {
        Ok(child) => {
            crate::diag::log_spawn(
                "apply-update helper: silent installer",
                &job.installer.to_string_lossy(),
                &["/S".to_string()], child.id(),
                if cfg!(target_os = "windows") {
                    Some(0x0800_0000)
                } else { None });
            match child.wait_with_output() {
                Ok(out) => {
                    crate::diag::log(format!(
                        "apply-update helper: installer exit {} \
                         code={:?} stdout={:?} stderr={:?}",
                        out.status, out.status.code(),
                        String::from_utf8_lossy(&out.stdout).trim()
                            .chars().take(500).collect::<String>(),
                        String::from_utf8_lossy(&out.stderr).trim()
                            .chars().take(500).collect::<String>()));
                    out.status.success()
                }
                Err(e) => {
                    crate::diag::log(format!(
                        "apply-update helper: installer wait \
                         failed: {e} os_error={:?}",
                        e.raw_os_error()));
                    false
                }
            }
        }
        Err(e) => {
            crate::diag::log_spawn_failed(
                "apply-update helper: silent installer",
                &job.installer.to_string_lossy(),
                &["/S".to_string()],
                if cfg!(target_os = "windows") {
                    Some(0x0800_0000)
                } else { None }, &e);
            false
        }
    };
    if installer_ok {
        match promote_pending() {
            Some(fp) => crate::diag::log(format!(
                "apply-update helper: installer succeeded, \
                 fingerprint baselined ({})",
                crate::diag::short_fingerprint(&fp))),
            None => crate::diag::log(
                "apply-update helper: installer succeeded, no \
                 pending fingerprint to baseline"),
        }
    } else {
        crate::diag::log(
            "apply-update helper: installer failed, backing \
             this fingerprint off");
        fail_pending();
    }
    // Relaunch either way: on installer failure this brings
    // the previous build back instead of leaving nothing.
    let mut cmd = std::process::Command::new(&job.relaunch);
    cmd.args(&job.relaunch_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = job.relaunch.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.spawn() {
        Ok(child) => crate::diag::log_spawn(
            "apply-update helper: relaunch app",
            &job.relaunch.to_string_lossy(), &job.relaunch_args,
            child.id(),
            if cfg!(target_os = "windows") {
                Some(0x0800_0000)
            } else { None }),
        Err(e) => crate::diag::log_spawn_failed(
            "apply-update helper: relaunch app",
            &job.relaunch.to_string_lossy(), &job.relaunch_args,
            if cfg!(target_os = "windows") {
                Some(0x0800_0000)
            } else { None }, &e),
    }
    crate::diag::log(format!(
        "apply-update helper exit: pid={} installer_ok={installer_ok}",
        std::process::id()));
}

/// Stage a copy of this exe beside the installer and spawn it
/// hidden as the --apply-update helper. Caller exits after Ok.
#[cfg(target_os = "windows")]
fn spawn_apply_update_helper(installer: &std::path::Path,
                             relaunch_args: &[&str])
    -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("{e} (os_error={:?})", e.raw_os_error()))?;
    let dir = installer.parent()
        .ok_or("installer has no parent dir")?.to_path_buf();
    // Sweep helpers left by earlier updates (a still-running
    // one just fails to delete and is skipped).
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("apply-update-helper-")
                && name.ends_with(".exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let helper = dir.join(format!(
        "apply-update-helper-{}.exe", std::process::id()));
    std::fs::copy(&exe, &helper).map_err(|e| format!("{e} (os_error={:?})", e.raw_os_error()))?;
    let args = apply_update_args(
        installer, &exe, std::process::id(), relaunch_args);
    let child = std::process::Command::new(&helper)
        .args(&args)
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(HELPER_CREATION_FLAGS)
        .spawn().map_err(|e| format!("{e} (os_error={:?})", e.raw_os_error()))?;
    crate::diag::log_spawn("auto-update: spawn apply-update helper",
        &helper.to_string_lossy(), &args, child.id(),
        Some(HELPER_CREATION_FLAGS));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_update_args_roundtrip() {
        let args = apply_update_args(
            std::path::Path::new(r"C:\Temp\Setup.exe"),
            std::path::Path::new(r"C:\Apps\Leveling Reality.exe"),
            4242, &[]);
        // No cmd/batch anywhere in the helper invocation.
        assert!(!args.iter().any(|a| a.contains(".cmd")
            || a == "cmd" || a == "start"));
        let job = parse_apply_update(&args).unwrap().unwrap();
        assert_eq!(job.installer,
            PathBuf::from(r"C:\Temp\Setup.exe"));
        assert_eq!(job.relaunch,
            PathBuf::from(r"C:\Apps\Leveling Reality.exe"));
        assert_eq!(job.parent_pid, 4242);
        assert!(job.relaunch_args.is_empty());
        // Helper spawn must never create a console.
        assert_eq!(HELPER_CREATION_FLAGS, 0x0800_0008);
    }
    #[test]
    fn backoff_is_per_fingerprint_with_expiry() {
        let now = 1_800_000_000u64;
        let text = format!("fp-a\n{}\n", now + BACKOFF_SECS);
        // Same fingerprint inside the window: blocked.
        assert_eq!(parse_backoff(&text, "fp-a", now),
                   Some(now + BACKOFF_SECS));
        // A new fingerprint is never blocked.
        assert_eq!(parse_backoff(&text, "fp-b", now), None);
        // Expired (at/after expiry): not blocked.
        assert_eq!(parse_backoff(&text, "fp-a",
                   now + BACKOFF_SECS), None);
        assert_eq!(parse_backoff(&text, "fp-a",
                   now + BACKOFF_SECS + 1), None);
        // Malformed files never block.
        assert_eq!(parse_backoff("", "fp-a", now), None);
        assert_eq!(parse_backoff("fp-a", "fp-a", now), None);
        assert_eq!(parse_backoff("fp-a\nsoon", "fp-a", now), None);
        assert!(BACKOFF_SECS <= 24 * 60 * 60);
        assert_eq!(parse_pending("fp-a\nabc123\n"),
                   Some(("fp-a", "abc123")));
        assert_eq!(parse_pending("fp-a"), None);
    }
    #[test]
    fn apply_update_parse_rejects_malformed() {
        // Normal launch: not helper mode.
        assert_eq!(parse_apply_update(&[]), None);
        assert_eq!(parse_apply_update(
            &["--anything".to_string()]), None);
        // Flag present but broken: handled error, no GUI fallthrough.
        assert!(parse_apply_update(
            &["--apply-update".to_string()]).unwrap().is_err());
        assert!(parse_apply_update(&[
            "--apply-update".into(), "i.exe".into(),
            "r.exe".into(), "not-a-pid".into()]).unwrap().is_err());
    }
}
