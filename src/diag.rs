//! Diagnostics log: on by default, toggle + Copy in Settings.
//! Same pattern as Mastering Reality. No audio content logged.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub fn app_dir() -> PathBuf {
    if let Ok(d) = std::env::var("LEVELING_REALITY_DIR") {
        if !d.trim().is_empty() { return PathBuf::from(d); }
    }
    // Known Folder Documents (may be redirected, e.g. OneDrive),
    // not USERPROFILE\Documents.
    let docs = dirs::document_dir()
        .or_else(|| std::env::var("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Documents")).ok())
        .or_else(|| std::env::var("HOME")
            .map(|h| PathBuf::from(h).join("Documents")).ok())
        .unwrap_or_else(|| PathBuf::from("."));
    docs.join("Leveling Reality")
}
pub fn log_path() -> PathBuf { app_dir().join("leveling-reality.log") }
fn pref_path() -> PathBuf { app_dir().join("diagnostics-logging.txt") }
pub fn export_pref_path() -> PathBuf { app_dir().join("export-folder.txt") }
pub fn fingerprint_path() -> PathBuf { app_dir().join("installed-fingerprint.txt") }

static ENABLED: AtomicBool = AtomicBool::new(true);
static LOCK: Mutex<()> = Mutex::new(());

pub fn init() {
    let saved = std::fs::read_to_string(pref_path()).ok();
    ENABLED.store(!matches!(saved.as_deref().map(str::trim),
        Some(t) if t.eq_ignore_ascii_case("off")), Ordering::Relaxed);
}
pub fn enabled() -> bool { ENABLED.load(Ordering::Relaxed) }
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    let _ = std::fs::create_dir_all(app_dir());
    let _ = std::fs::write(pref_path(), if on { "on" } else { "off" });
}

pub fn log(msg: impl AsRef<str>) {
    if !enabled() { return; }
    let _guard = LOCK.lock();
    let _ = std::fs::create_dir_all(app_dir());
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1024 * 1024 {
        let _ = std::fs::rename(&path, app_dir().join("leveling-reality.log.old"));
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{secs}] {}", msg.as_ref());
    }
}

pub fn read_log() -> String {
    std::fs::read_to_string(log_path()).unwrap_or_else(|_| "(no log yet)".into())
}

/// Real Downloads folder via the OS Known Folder API
/// (SHGetKnownFolderPath FOLDERID_Downloads on Windows via
/// `dirs`), so a relocated/OneDrive Downloads matches
/// Explorer and the browser. USERPROFILE\Downloads was wrong
/// when Downloads is redirected (Shawn, 2026-12-25).
pub fn downloads_dir() -> PathBuf { downloads_dir_with_source().0 }
pub fn downloads_dir_with_source() -> (PathBuf, &'static str) {
    if let Some(d) = dirs::download_dir() {
        return (d, "known-folder");
    }
    if let Ok(p) = std::env::var("USERPROFILE") {
        return (PathBuf::from(p).join("Downloads"), "USERPROFILE fallback");
    }
    if let Ok(h) = std::env::var("HOME") {
        return (PathBuf::from(h).join("Downloads"), "HOME fallback");
    }
    (PathBuf::from("."), "cwd fallback")
}
/// Old (pre-fix) resolution, for migrating a remembered
/// export folder that pointed at the wrong Downloads.
pub fn legacy_downloads_dir() -> Option<PathBuf> {
    std::env::var("USERPROFILE").ok()
        .map(|p| PathBuf::from(p).join("Downloads"))
}
