//! Diagnostics log: on by default, toggle + Copy in Settings.
//! Same pattern as Mastering Reality. No audio content logged.
//! A panic also writes a timestamped crash report to the real
//! Downloads folder, best-effort, never overwriting an earlier
//! one, chaining to the previous panic hook.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Short commit this binary was built from (build.rs).
pub const BUILD: &str = env!("LR_BUILD");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_LINE_CHARS: usize = 600;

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
static INIT: OnceLock<()> = OnceLock::new();

/// Default ON: only an explicit saved "off" disables logging.
pub fn parse_pref(saved: Option<&str>) -> bool {
    !matches!(saved.map(str::trim), Some(t) if t.eq_ignore_ascii_case("off"))
}

pub fn init() {
    INIT.get_or_init(|| {
        let saved = std::fs::read_to_string(pref_path()).ok();
        ENABLED.store(parse_pref(saved.as_deref()), Ordering::Relaxed);
        install_panic_hook();
    });
}
pub fn enabled() -> bool { ENABLED.load(Ordering::Relaxed) }
pub fn set_enabled(on: bool) {
    if on {
        ENABLED.store(true, Ordering::Relaxed);
        log("diagnostics logging enabled");
    } else {
        // Record the switch-off itself, then go quiet.
        log("diagnostics logging disabled");
        ENABLED.store(false, Ordering::Relaxed);
    }
    let _ = std::fs::create_dir_all(app_dir());
    let _ = std::fs::write(pref_path(), if on { "on" } else { "off" });
}

/// Collapse to a single bounded line: log entries are events,
/// not documents.
pub fn sanitize(msg: &str) -> String {
    let mut out: String = msg
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(MAX_LINE_CHARS)
        .collect();
    if msg.chars().count() > MAX_LINE_CHARS {
        out.push_str("...");
    }
    out
}

fn timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_timestamp(secs)
}

/// UTC "YYYY-MM-DD HH:MM:SS" from Unix seconds (no date crate).
pub fn format_timestamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

pub fn log(msg: impl AsRef<str>) {
    if !enabled() { return; }
    let _guard = LOCK.lock();
    write_line(&sanitize(msg.as_ref()));
}

pub fn error(msg: impl AsRef<str>) {
    log(format!("ERROR: {}", msg.as_ref()));
}

/// Append one already-sanitized line; caller holds LOCK (or is
/// the crash path, which try_locks first).
fn write_line(msg: &str) {
    let _ = std::fs::create_dir_all(app_dir());
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1024 * 1024 {
        let _ = std::fs::rename(&path, app_dir().join("leveling-reality.log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {}", timestamp_now(), msg);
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
/// LEVELING_REALITY_DOWNLOADS_DIR overrides (tests, support).
pub fn downloads_dir() -> PathBuf { downloads_dir_with_source().0 }
pub fn downloads_dir_with_source() -> (PathBuf, &'static str) {
    if let Ok(d) = std::env::var("LEVELING_REALITY_DOWNLOADS_DIR") {
        if !d.trim().is_empty() {
            return (PathBuf::from(d), "override");
        }
    }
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

// ---- Crash reports (Downloads) ----

static CRASH_HOOK: OnceLock<()> = OnceLock::new();
static CRASH_WRITING: AtomicBool = AtomicBool::new(false);

pub fn crash_filename(secs: i64, pid: u32, attempt: u32) -> String {
    // "2026-12-27 01:38:23 UTC" -> 20261227-013823
    let ts = format_timestamp(secs);
    let stamp: String = ts.chars().filter(|c| c.is_ascii_digit()).take(14).collect();
    let (date, time) = stamp.split_at(8.min(stamp.len()));
    if attempt == 0 {
        format!("LevelingReality-crash-{date}-{time}.log")
    } else {
        format!("LevelingReality-crash-{date}-{time}-{pid}-{attempt}.log")
    }
}

fn recent_log_tail(max_lines: usize) -> String {
    let text = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

pub fn crash_report_text(panic_msg: &str, location: &str,
                         thread: &str, backtrace: &str, tail: &str) -> String {
    format!(
        "Leveling Reality crash report\n\
         time: {}\n\
         version: v{VERSION} build {BUILD} ({}/{})\n\
         format: standalone\n\
         thread: {thread}\n\
         diagnostics logging: {}\n\n\
         panic: {panic_msg}\n\
         location: {location}\n\n\
         backtrace:\n{backtrace}\n\n\
         recent log (last lines):\n{tail}\n",
        timestamp_now(), std::env::consts::OS, std::env::consts::ARCH,
        if enabled() { "on" } else { "off" })
}

/// Write `text` as a new crash file in `dir`; never overwrites
/// (create_new, suffixing on collision). Returns the file name.
pub fn write_crash_report(dir: &std::path::Path, text: &str)
    -> std::io::Result<String>
{
    std::fs::create_dir_all(dir)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0);
    for attempt in 0..100u32 {
        let name = crash_filename(secs, std::process::id(), attempt);
        match std::fs::OpenOptions::new().write(true).create_new(true)
            .open(dir.join(&name)) {
            Ok(mut f) => {
                f.write_all(text.as_bytes())?;
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists,
        "crash report name collision"))
}

/// Install the crash-report panic hook once per process. The
/// previous hook is chained after our best-effort write; the
/// hook itself never panics and a re-entrant panic while
/// writing is ignored.
pub fn install_panic_hook() {
    CRASH_HOOK.get_or_init(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !CRASH_WRITING.swap(true, Ordering::SeqCst) {
                let _ = std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| {
                        let msg = info.payload().downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| info.payload()
                                .downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "unknown panic payload".into());
                        let location = info.location()
                            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                            .unwrap_or_else(|| "unknown".into());
                        let thread = std::thread::current().name()
                            .unwrap_or("unnamed").to_string();
                        let bt = std::backtrace::Backtrace::force_capture();
                        let backtrace = format!("{bt}");
                        let tail = recent_log_tail(120);
                        let text = crash_report_text(&msg, &location,
                            &thread, &backtrace, &tail);
                        // Log line via try_lock: a panic while
                        // the log lock was held must not deadlock.
                        let line = match write_crash_report(&downloads_dir(), &text) {
                            Ok(name) => format!(
                                "ERROR: panic: {msg} ({location}); crash report saved to Downloads/{name}"),
                            Err(e) => format!(
                                "ERROR: panic: {msg} ({location}); crash report to Downloads failed: {e}"),
                        };
                        if enabled() {
                            if let Ok(_guard) = LOCK.try_lock() {
                                write_line(&sanitize(&line));
                            }
                        }
                    }));
                CRASH_WRITING.store(false, Ordering::SeqCst);
            }
            previous(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_defaults_on_only_explicit_off_disables() {
        assert!(parse_pref(None));
        assert!(parse_pref(Some("on")));
        assert!(parse_pref(Some("")));
        assert!(!parse_pref(Some("off")));
        assert!(!parse_pref(Some(" OFF\n")));
    }

    #[test]
    fn timestamps_and_sanitize() {
        assert_eq!(format_timestamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_timestamp(1_797_698_815), "2026-12-19 16:46:55 UTC");
        assert_eq!(sanitize("a\nb\rc"), "a b c");
        let long = "x".repeat(MAX_LINE_CHARS + 50);
        assert_eq!(sanitize(&long).chars().count(), MAX_LINE_CHARS + 3);
    }

    #[test]
    fn crash_report_never_overwrites_and_names_timestamp() {
        assert_eq!(crash_filename(1_797_698_815, 42, 0),
                   "LevelingReality-crash-20261219-164655.log");
        let dir = std::env::temp_dir()
            .join(format!("lr-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = write_crash_report(&dir, "first\n").unwrap();
        let second = write_crash_report(&dir, "second\n").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(dir.join(&first)).unwrap(), "first\n");
        assert_eq!(std::fs::read_to_string(dir.join(&second)).unwrap(), "second\n");
        let text = crash_report_text("boom", "src/x.rs:1:1", "main", "bt", "tail-line");
        assert!(text.contains("version: v"));
        assert!(text.contains("panic: boom"));
        assert!(text.contains("tail-line"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
