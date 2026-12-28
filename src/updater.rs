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

/// Download + verify + install. Windows: silent NSIS via a hidden
/// helper copy after this process exits. Mac: open the DMG to drag in.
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
        // Hidden helper copy installs silently after this
        // process exits, then relaunches — no console.
        let _ = std::fs::remove_file(dir.join("install.cmd"));
        spawn_apply_update_helper(&file, &[])?;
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
            crate::diag::log(format!("apply-update helper: {e}"));
            true
        }
        Some(Ok(job)) => { run_apply_update(&job); true }
    }
}

fn run_apply_update(job: &ApplyUpdate) {
    crate::diag::log(format!(
        "apply-update helper start: pid={} parent_pid={} \
         installer={} relaunch={} relaunch_args={:?}",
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
    match cmd.output() {
        Ok(out) => crate::diag::log(format!(
            "apply-update helper: installer exit {} code={:?} \
             stdout={:?} stderr={:?}",
            out.status, out.status.code(),
            String::from_utf8_lossy(&out.stdout).trim()
                .chars().take(500).collect::<String>(),
            String::from_utf8_lossy(&out.stderr).trim()
                .chars().take(500).collect::<String>())),
        Err(e) => crate::diag::log(format!(
            "apply-update helper: installer spawn failed: {e} \
             os_error={:?}", e.raw_os_error())),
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
    match cmd.spawn() {
        Ok(child) => crate::diag::log(format!(
            "apply-update helper: relaunched pid={} args={:?}, \
             helper exiting", child.id(), job.relaunch_args)),
        Err(e) => crate::diag::log(format!(
            "apply-update helper: relaunch failed: {e} \
             os_error={:?}", e.raw_os_error())),
    }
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
    crate::diag::log(format!(
        "apply-update helper spawned: pid={} flags=0x{:08x} \
         (CREATE_NO_WINDOW|DETACHED_PROCESS) helper={} args={:?}",
        child.id(), HELPER_CREATION_FLAGS, helper.display(), args));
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
