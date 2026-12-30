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

/// Pure app-dir decision: macOS is ~/Library/Application
/// Support/Leveling Reality and Documents is never even
/// constructed (TCC-protected there); other platforms
/// keep the known-folder Documents location unchanged.
/// LEVELING_REALITY_DIR overrides everywhere.
pub fn app_dir_for(is_macos: bool,
                   override_dir: Option<&str>,
                   home: Option<&std::path::Path>,
                   documents: Option<&std::path::Path>)
    -> PathBuf {
    if let Some(d) = override_dir {
        if !d.trim().is_empty() { return PathBuf::from(d); }
    }
    if is_macos {
        return home.map(|h| h.join("Library")
                .join("Application Support")
                .join("Leveling Reality"))
            .unwrap_or_else(|| PathBuf::from("Library")
                .join("Application Support")
                .join("Leveling Reality"));
    }
    documents.map(|d| d.join("Leveling Reality"))
        .unwrap_or_else(|| PathBuf::from(".")
            .join("Leveling Reality"))
}

pub fn app_dir() -> PathBuf {
    let is_macos = cfg!(target_os = "macos");
    // Documents is only resolved off-Mac.
    let documents = if is_macos {
        None
    } else {
        dirs::document_dir()
            .or_else(|| std::env::var("USERPROFILE")
                .map(|p| PathBuf::from(p).join("Documents")).ok())
            .or_else(|| std::env::var("HOME")
                .map(|h| PathBuf::from(h).join("Documents")).ok())
    };
    let home = std::env::var_os("HOME").map(PathBuf::from)
        .filter(|h| !h.as_os_str().is_empty())
        .or_else(dirs::home_dir);
    app_dir_for(is_macos,
        std::env::var("LEVELING_REALITY_DIR").ok().as_deref(),
        home.as_deref(), documents.as_deref())
}

/// Source label for the chosen app dir (pure).
pub fn app_dir_source(path: &std::path::Path) -> &'static str {
    if path.components().any(|c| c.as_os_str() == "Documents") {
        "documents"
    } else if path.components().any(|c|
        c.as_os_str() == "Application Support") {
        "application_support"
    } else {
        "other"
    }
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
        log(&format!(
            "paths: source={} app_dir={} purpose=log/prefs/fingerprint{}",
            app_dir_source(&app_dir()),
            app_dir().display(),
            if cfg!(target_os = "macos") {
                " legacy=~/Documents/Leveling Reality purpose=pre-move log/prefs decision=never statted/read/written/scanned"
            } else { "" }));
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

/// Cap for Copy log: pasting a whole (up to 1 MB) log into a
/// chat/issue truncates at the paste end, which kept the
/// oldest lines and dropped the newest — the useful end.
/// Copy only the newest ~24k chars instead.
pub const COPY_LOG_MAX_CHARS: usize = 24_000;

/// Newest whole lines of `log_text` fitting COPY_LOG_MAX_CHARS
/// including the header, redacted the same way Send log is.
/// Returns (text, copied_lines, total_lines). Pure.
pub fn copy_log_text(log_text: &str, timestamp: &str)
    -> (String, usize, usize)
{
    let health = health_line("LevelingReality", VERSION);
    let redacted = redact_for_issue(log_text);
    let lines: Vec<&str> = redacted.lines().collect();
    let total = lines.len();
    // Reserve header space with the widest line counts, so
    // the finished text never exceeds the cap.
    let header_reserve = format!(
        "{health}\nLeveling Reality diagnostics (copied {timestamp}, newest {total} of {total} lines)\n").chars().count();
    let budget = COPY_LOG_MAX_CHARS.saturating_sub(header_reserve);
    let mut used = 0usize;
    let mut start = total;
    while start > 0 {
        let cost = lines[start - 1].chars().count() + 1; // + newline
        if used + cost > budget { break; }
        used += cost;
        start -= 1;
    }
    let mut tail: Vec<&str> = lines[start..].to_vec();
    if tail.is_empty() && total > 0 {
        // Newest line alone exceeds the budget (log lines are
        // capped at write time, so this is only defensive):
        // keep its newest chars rather than copying nothing.
        let last = lines[total - 1];
        let keep: String = last.chars().rev().take(budget)
            .collect::<String>().chars().rev().collect();
        let header = format!(
            "{health}\nLeveling Reality diagnostics (copied {timestamp}, newest 1 of {total} lines)\n");
        return (format!("{header}{keep}"), 1, total);
    }
    if tail.is_empty() { tail.push("(log was empty)"); }
    let copied = total - start;
    let header = format!(
        "{health}\nLeveling Reality diagnostics (copied {timestamp}, newest {copied} of {total} lines)");
    (format!("{header}\n{}", tail.join("\n")), copied, total)
}

// ---- Health summary / update preflight / stall watchdog ----

static UPDATE_STATUS: Mutex<String> = Mutex::new(String::new());
static LAST_CLOCK_SKEW_SECS: Mutex<Option<i64>> = Mutex::new(None);
static OS_VERSION_CACHE: OnceLock<String> = OnceLock::new();

/// Latest updater status for the health line. The editor
/// mirrors its status text here; updater paths set it too, so
/// a copied/shared log says where the updater stood.
pub fn set_update_status(status: &str) {
    if let Ok(mut g) = UPDATE_STATUS.lock() {
        if *g != status {
            *g = status.to_string();
        }
    }
}

pub fn update_status() -> String {
    UPDATE_STATUS.lock().map(|g| g.clone()).unwrap_or_default()
}

/// One-line health summary: first line of every copied or
/// shared log (Copy log, Send log, Downloads export, crash
/// report), so a paste that loses its tail still identifies
/// the app, build, OS, uptime, and updater state.
pub fn health_line(app: &str, version: &str) -> String {
    mark_session_start();
    health_line_with(app, version, BUILD, &os_version(),
        session_elapsed_secs(), &update_status())
}

/// Pure form of [health_line] for tests.
pub fn health_line_with(app: &str, version: &str, build: &str,
                        os: &str, uptime_secs: u64,
                        update: &str) -> String {
    let app: String = app.chars().filter(|c| !c.is_whitespace()).collect();
    let update = sanitize(if update.trim().is_empty() {
        "not checked"
    } else {
        update.trim()
    });
    let update: String = update.chars().take(140).collect();
    format!(
        "health: app={app} version=v{version} build={build} \
         os={} ({}/{}) uptime={uptime_secs}s update={update}",
        sanitize(os), std::env::consts::OS, std::env::consts::ARCH)
}

/// Epoch seconds for an HTTP Date header
/// ("Wed, 30 Dec 2026 16:49:15 GMT"). Pure.
pub fn parse_http_date_epoch(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    // [weekday, day, month, year, hh:mm:ss, GMT]
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month: i64 = match parts[2] {
        "Jan" => 1, "Feb" => 2, "Mar" => 3, "Apr" => 4,
        "May" => 5, "Jun" => 6, "Jul" => 7, "Aug" => 8,
        "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[3].parse().ok()?;
    let mut hms = parts[4].split(':');
    let (h, m, s): (i64, i64, i64) = (
        hms.next()?.parse().ok()?,
        hms.next()?.parse().ok()?,
        hms.next()?.parse().ok()?);
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + m * 60 + s)
}

/// Record clock skew (local minus GitHub) from a response
/// Date header; returns the skew in seconds. Logging only:
/// a skewed clock never blocks an update.
pub fn record_clock_skew(date_header: Option<&str>) -> Option<i64> {
    let server = parse_http_date_epoch(date_header?)?;
    let local = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0);
    let skew = local - server;
    if let Ok(mut g) = LAST_CLOCK_SKEW_SECS.lock() {
        *g = Some(skew);
    }
    Some(skew)
}

pub fn last_clock_skew_secs() -> Option<i64> {
    LAST_CLOCK_SKEW_SECS.lock().ok().and_then(|g| *g)
}

/// Bytes an update wants free before it starts: the download
/// plus the installed copy, with headroom. Pure.
pub fn update_needed_bytes(asset_size: u64) -> u64 {
    asset_size.saturating_mul(2)
        .max(asset_size.saturating_add(64 * 1024 * 1024))
}

/// Preflight log line (pure): free disk on the update volume
/// and clock skew vs GitHub, warning on either problem.
/// Warnings only — nothing here blocks the update.
pub fn update_preflight_line(free: Option<u64>, needed: u64,
                             skew_secs: Option<i64>) -> String {
    let disk = match free {
        Some(f) if f >= needed => format!(
            "free_disk_bytes={f} needed_bytes={needed} disk=ok"),
        Some(f) => format!(
            "free_disk_bytes={f} needed_bytes={needed} \
             WARNING: insufficient free disk space for update"),
        None => format!(
            "free_disk_bytes=unknown needed_bytes={needed} \
             disk=unknown"),
    };
    let clock = match skew_secs {
        Some(s) if s.abs() > 300 => format!(
            "clock_skew_s={s:+} WARNING: clock skew vs GitHub \
             exceeds 5min (logging only, update continues)"),
        Some(s) => format!("clock_skew_s={s:+} clock=ok"),
        None => "clock_skew_s=unknown clock=unknown".to_string(),
    };
    format!("update preflight: {disk} {clock}")
}

/// Log free disk + clock skew before an update download or
/// a staged install. `date_header` is the GitHub response
/// Date when one is in hand; otherwise the last skew seen
/// on an update check is reused.
pub fn log_update_preflight(dir: &std::path::Path, asset_size: u64,
                            date_header: Option<&str>) {
    let _ = std::fs::create_dir_all(dir);
    let free = fs2::available_space(dir).ok();
    let skew = record_clock_skew(date_header)
        .or_else(last_clock_skew_secs);
    log(update_preflight_line(
        free, update_needed_bytes(asset_size), skew));
}

/// UI freeze watchdog: a frame gap over 2s logs once;
/// further stalls inside 60s are counted, not repeated, and
/// the count rides the next logged stall. Pure decision —
/// the caller owns the frame clock and the logging.
#[derive(Clone, Default)]
pub struct FrameStallWatchdog {
    last_logged_at: Option<f64>,
    suppressed: u64,
}

impl FrameStallWatchdog {
    pub fn observe(&mut self, gap_secs: f64, now: f64)
        -> Option<String>
    {
        if gap_secs <= 2.0 {
            return None;
        }
        if let Some(at) = self.last_logged_at {
            if now - at < 60.0 {
                self.suppressed += 1;
                return None;
            }
        }
        self.last_logged_at = Some(now);
        let suppressed = std::mem::take(&mut self.suppressed);
        Some(if suppressed > 0 {
            format!(
                "WARNING: ui stall: frame gap {gap_secs:.1}s \
                 (>{}s; {suppressed} more stall(s) in the last \
                 minute suppressed; sleep/wake or a frozen UI)",
                2)
        } else {
            format!(
                "WARNING: ui stall: frame gap {gap_secs:.1}s \
                 (>2s; sleep/wake or a frozen UI)")
        })
    }
}

/// Copy-log payload for the current log file.
pub fn copy_log() -> (String, usize, usize) {
    copy_log_text(&read_log(), &timestamp_now())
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
        "{}\n\
         Leveling Reality crash report\n\
         time: {}\n\
         version: v{VERSION} build {BUILD} ({}/{})\n\
         format: standalone\n\
         thread: {thread}\n\
         diagnostics logging: {}\n\n\
         panic: {panic_msg}\n\
         location: {location}\n\n\
         backtrace:\n{backtrace}\n\n\
         recent log (last lines):\n{tail}\n",
        health_line("LevelingReality", VERSION),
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

// ---- Spawn instrumentation ----
//
// Every child-process spawn logs one line so a stray console
// window can be traced to its origin: app, child pid, exe
// basename, redacted args, creation flags, and what triggered
// it. The log line itself carries the timestamp; it is also
// repeated in the line so a copied fragment stands alone.

fn flags_label(flags: Option<u32>) -> String {
    match flags {
        None => "n/a".into(),
        Some(f) => {
            let mut names = Vec::new();
            if f & 0x0800_0000 != 0 { names.push("CREATE_NO_WINDOW"); }
            if f & 0x0000_0008 != 0 { names.push("DETACHED_PROCESS"); }
            if names.is_empty() { names.push("none"); }
            format!("0x{f:08x} ({})", names.join("|"))
        }
    }
}

fn spawn_line(context: &str, program: &str, args: &[String],
              pid: Option<u32>, flags: Option<u32>) -> String {
    // Basename splitting on both separators: a Windows path
    // logged from any platform still reads as just the exe.
    let exe = program.rsplit(['\\', '/']).next()
        .filter(|n| !n.is_empty()).unwrap_or(program);
    let args: Vec<String> = args.iter().map(|a| {
        redact_for_issue(a).chars().take(200).collect()
    }).collect();
    format!(
        "spawn: app=LevelingReality time={} pid={} exe={exe} args={args:?} flags={} context={context} parent_pid={}",
        timestamp_now(),
        pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
        flags_label(flags), std::process::id())
}

pub fn log_spawn(context: &str, program: &str, args: &[String],
                 pid: u32, flags: Option<u32>) {
    log(spawn_line(context, program, args, Some(pid), flags));
}

pub fn log_spawn_failed(context: &str, program: &str,
                        args: &[String], flags: Option<u32>,
                        e: &std::io::Error) {
    log(format!("{} FAILED: {e} os_error={:?}",
        spawn_line(context, program, args, None, flags),
        e.raw_os_error()));
}

// ---- Session / environment instrumentation ----

static SESSION_START: OnceLock<std::time::Instant> = OnceLock::new();

/// Mark session start (first call wins) for duration logging.
pub fn mark_session_start() {
    let _ = SESSION_START.get_or_init(std::time::Instant::now);
}

pub fn session_elapsed_secs() -> u64 {
    SESSION_START.get().map(|t| t.elapsed().as_secs()).unwrap_or(0)
}

/// OS version string for the startup line and health line
/// (best-effort; "unknown" when unavailable). Cached: the
/// Windows/macOS probes spawn a query and must not repeat
/// per share.
pub fn os_version() -> String {
    OS_VERSION_CACHE.get_or_init(os_version_uncached).clone()
}

fn os_version_uncached() -> String {
    #[cfg(windows)]
    {
        // `ver` prints e.g. "Microsoft Windows [Version 10.0.26100.1]".
        // cmd is a console program: CREATE_NO_WINDOW or a
        // console flashes at every startup.
        use std::os::windows::process::CommandExt;
        let spawned = std::process::Command::new("cmd")
            .args(["/c", "ver"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdout(std::process::Stdio::piped())
            .spawn();
        match &spawned {
            Ok(child) => log_spawn("startup OS-version query",
                "cmd", &["/c".into(), "ver".into()],
                child.id(), Some(0x0800_0000)),
            Err(e) => log_spawn_failed("startup OS-version query",
                "cmd", &["/c".into(), "ver".into()],
                Some(0x0800_0000), e),
        }
        if let Ok(out) = spawned.and_then(|c| c.wait_with_output()) {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(v) = text.split_whitespace()
                .find(|w| w.chars().next().map(|c| c.is_ascii_digit())
                    .unwrap_or(false)) {
                return format!("Windows {}", v.trim_matches(|c| c == ']' || c == '['));
            }
        }
        "Windows (version unknown)".into()
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("sw_vers")
            .arg("-productVersion").output() {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !v.is_empty() { return format!("macOS {v}"); }
        }
        "macOS (version unknown)".into()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::fs::read_to_string("/etc/os-release").ok()
            .and_then(|text| text.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string()))
            .unwrap_or_else(|| "unknown OS".into())
    }
}

/// Short form of an update asset fingerprint
/// (`name|size|updated|sha256:digest`) for log lines: enough
/// to tell two patched builds apart without the full digest.
pub fn short_fingerprint(fingerprint: &str) -> String {
    let digest = fingerprint.rsplit('|').next().unwrap_or(fingerprint);
    let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
    let size = fingerprint.split('|').nth(1).unwrap_or("?");
    format!("fp={} size={size}", &digest[..digest.len().min(12)])
}

/// Structured code for an io error: kind + raw OS error, so
/// "permission denied (5)" vs "(32) sharing violation" is
/// visible without parsing the message text.
pub fn io_error_code(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("kind={:?} os_error={code}", e.kind()),
        None => format!("kind={:?}", e.kind()),
    }
}

// ---- Send log (prefilled GitHub issue) ----
//
// "Send log" opens this app's own GitHub repo issue form in
// the browser, prefilled with the recent log tail. Nothing is
// sent by the app: no token, no API call — the user reads the
// prefilled text, edits it, and submits (or closes the tab).
// The tail is redacted again here (paths, usernames, hosts,
// emails, IPs, token-shaped strings) and truncated so the
// whole URL stays well under browser/GitHub limits.

/// Hard cap for the prefilled issue URL.
pub const ISSUE_URL_MAX: usize = 7000;
const ISSUE_LOG_MAX_LINES: usize = 120;

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Replace the segment after each `marker` (e.g. `\Users\`)
/// with `replacement`, keeping the rest of the path.
fn redact_segment_after(text: &str, marker: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(marker) {
        let after = pos + marker.len();
        out.push_str(&rest[..after]);
        let tail = &rest[after..];
        let seg_len = tail
            .find(|c: char| matches!(c, '\\' | '/' | ' ' | '\t' | '"' | '\''))
            .unwrap_or(tail.len());
        if seg_len == 0 {
            rest = tail;
            continue;
        }
        out.push_str(replacement);
        rest = &tail[seg_len..];
    }
    out.push_str(rest);
    out
}

/// Redact a log tail for a public GitHub issue. Pure apart
/// from reading the home/profile env vars for exact matches.
pub fn redact_for_issue(text: &str) -> String {
    let mut out = text.to_string();
    for var in ["USERPROFILE", "HOME"] {
        if let Ok(home) = std::env::var(var) {
            if home.len() > 3 {
                out = out.replace(&home, "~");
                out = out.replace(&home.replace('\\', "/"), "~");
            }
        }
    }
    out = redact_segment_after(&out, "\\Users\\", "<user>");
    out = redact_segment_after(&out, "/Users/", "<user>");
    out = redact_segment_after(&out, "/home/", "<user>");
    // UNC host: \\host\share -> \\<host>\share
    out = redact_segment_after(&out, "\\\\", "<host>");
    // Token-shaped strings and bearer tokens.
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_",
                   "github_pat_", "sk-", "xoxb-", "xoxp-"] {
        let mut cleaned = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(pos) = rest.find(prefix) {
            cleaned.push_str(&rest[..pos]);
            cleaned.push_str("<redacted>");
            let tail = &rest[pos + prefix.len()..];
            let skip = tail.find(|c: char| !is_token_char(c))
                .unwrap_or(tail.len());
            rest = &tail[skip..];
        }
        cleaned.push_str(rest);
        out = cleaned;
    }
    // Emails and non-localhost IPv4 addresses, word by word.
    let mut cleaned = String::with_capacity(out.len());
    for (i, word) in out.split(' ').enumerate() {
        if i > 0 { cleaned.push(' '); }
        let core = word.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'));
        let is_email = core.contains('@')
            && core.rsplit('@').next().map(|d| d.contains('.')).unwrap_or(false);
        let is_ip = {
            let parts: Vec<&str> = core.split('.').collect();
            parts.len() == 4 && core != "127.0.0.1"
                && parts.iter().all(|p| !p.is_empty() && p.len() <= 3
                    && p.chars().all(|c| c.is_ascii_digit()))
        };
        if is_email {
            cleaned.push_str("<email>");
        } else if is_ip {
            cleaned.push_str("<ip>");
        } else {
            cleaned.push_str(word);
        }
    }
    // Backticks would break the code fence in the issue body;
    // control chars have no place in it either.
    cleaned.chars()
        .map(|c| if c == '`' { '\'' } else { c })
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Prefilled new-issue URL for `repo` ("owner/name") carrying
/// the redacted, truncated tail of `log_text`. Pure.
pub fn issue_url(repo: &str, app: &str, version: &str, log_text: &str) -> String {
    let redacted = redact_for_issue(log_text);
    let lines: Vec<&str> = redacted.lines().collect();
    let start = lines.len().saturating_sub(ISSUE_LOG_MAX_LINES);
    let mut tail = lines[start..].join("\n");
    if tail.trim().is_empty() {
        tail = "(log was empty — diagnostics logging may be off)".into();
    }
    let truncated_note = if start > 0 {
        format!(" (last {} of {} lines)", lines.len() - start, lines.len())
    } else {
        String::new()
    };
    let title = format!("Bug report ({app} v{version})");
    loop {
        let body = format!(
            "{}\nDescribe what happened:\n\n\n---\n\
             App: {app} v{version} ({}/{})\n\
             Diagnostics log{truncated_note}, redacted and truncated to fit this form. \
             Please review it before submitting and delete anything you do not want to share.\n\n\
             ```\n{tail}\n```\n",
            health_line(app, version),
            std::env::consts::OS, std::env::consts::ARCH);
        let url = format!(
            "https://github.com/{repo}/issues/new?title={}&body={}",
            percent_encode(&title), percent_encode(&body));
        if url.len() <= ISSUE_URL_MAX {
            return url;
        }
        // Drop the oldest half of the tail and retry; the
        // header/footer alone always fits.
        match tail.find('\n') {
            Some(_) => {
                let cut = tail.len() / 2;
                let nl = tail[cut..].find('\n').map(|i| cut + i + 1)
                    .unwrap_or(tail.len());
                tail = format!("(truncated)\n{}", &tail[nl..]);
            }
            None => {
                tail = "(log truncated to fit)".into();
            }
        }
    }
}

/// Open `url` in the default browser. Shell-free on Windows
/// (rundll32), so `&` in the query cannot split the command.
pub fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    let spawned = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
    };
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(url).spawn();
    // Args logged with the URL redacted: it carries the log tail.
    #[cfg(windows)]
    let (program, args) = ("rundll32", vec![
        "url.dll,FileProtocolHandler".to_string(),
        "<url redacted>".to_string()]);
    #[cfg(target_os = "macos")]
    let (program, args) = ("open", vec!["<url redacted>".to_string()]);
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let (program, args) = ("xdg-open", vec!["<url redacted>".to_string()]);
    let flags = if cfg!(windows) { Some(0x0800_0000) } else { None };
    match &spawned {
        Ok(child) => log_spawn("open browser (Send log)",
            program, &args, child.id(), flags),
        Err(e) => log_spawn_failed("open browser (Send log)",
            program, &args, flags, e),
    }
    spawned.map(|_| ()).map_err(|e| format!("could not open the browser: {e}"))
}

/// Open the prefilled GitHub issue form with the log tail.
pub fn send_log() -> Result<(), String> {
    let url = issue_url("shawnrodis/LevelingReality",
        "Leveling Reality", VERSION, &read_log());
    open_browser(&url)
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
    #[test]
    fn issue_url_redacts_and_caps() {
        let log = "open C:\\Users\\someone\\Music\\track.wav failed\n\
                   mail me at person@example.com from 192.168.1.20 token ghp_abc123XYZ\n\
                   unc \\\\fileserver\\share\\x.wav and /Users/someone/y.wav\n";
        let url = issue_url("shawnrodis/Example", "Example", "1.2.3", log);
        assert!(url.starts_with(
            "https://github.com/shawnrodis/Example/issues/new?title="));
        for leaked in ["someone", "person@example.com", "192.168.1.20",
                       "ghp_abc123XYZ", "fileserver"] {
            assert!(!url.contains(leaked), "leaked {leaked}: {url}");
        }
        assert!(url.len() <= ISSUE_URL_MAX);
        // Huge log: tail is truncated, URL still fits, newest kept.
        let big: String = (0..5000)
            .map(|i| format!("line {i} some diagnostics text here\n"))
            .collect();
        let url = issue_url("shawnrodis/Example", "Example", "1.2.3", &big);
        assert!(url.len() <= ISSUE_URL_MAX, "url {} chars", url.len());
        assert!(url.contains("line%204999"));
        assert!(!url.contains("line%200%20"));
        // Empty log still opens a usable form.
        let url = issue_url("shawnrodis/Example", "Example", "1.2.3", "");
        assert!(url.contains("log%20was%20empty"));
    }

    #[test]
    fn copy_log_keeps_newest_whole_lines_within_cap() {
        let big: String = (0..5000)
            .map(|i| format!("2026-12-28 00:00:00 UTC line {i} diagnostics text\n"))
            .collect();
        let (text, copied, total) =
            copy_log_text(&big, "2026-12-28 01:02:03 UTC");
        assert_eq!(total, 5000);
        assert!(copied < total && copied > 100);
        assert!(text.chars().count() <= COPY_LOG_MAX_CHARS,
            "{} chars", text.chars().count());
        assert!(text.starts_with(
            "health: app=LevelingReality version=v"), "{text}");
        assert!(text.contains(
            "\nLeveling Reality diagnostics (copied 2026-12-28 01:02:03 UTC, newest "));
        assert!(text.contains(&format!("of {total} lines)")));
        // Newest kept, oldest dropped, no partial first line.
        assert!(text.ends_with("line 4999 diagnostics text"));
        assert!(!text.contains("line 0 diagnostics"));
        let first = text.lines().nth(2).unwrap();
        assert!(first.starts_with("2026-12-28 00:00:00 UTC line "),
            "partial line: {first}");
        // Small log copies whole; redaction still applies.
        let (text, copied, total) = copy_log_text(
            "open C:\\Users\\someone\\x.wav\nsecond\n",
            "2026-12-28 01:02:03 UTC");
        assert_eq!((copied, total), (2, 2));
        assert!(!text.contains("someone"));
        assert!(text.ends_with("second"));
        // Empty log still copies a header.
        let (text, copied, total) = copy_log_text("", "t");
        assert_eq!((copied, total), (0, 0));
        assert!(text.contains("newest 0 of 0 lines"));
    }

    #[test]
    fn spawn_line_names_origin_and_redacts_args() {
        let line = spawn_line("startup OS-version query",
            r"C:\Windows\System32\cmd.exe",
            &["/c".into(), r"ver C:\Users\someone\x".into()],
            Some(4242), Some(0x0800_0008));
        assert!(line.contains("app=LevelingReality"), "{line}");
        assert!(line.contains("pid=4242"), "{line}");
        assert!(line.contains("exe=cmd.exe"), "{line}");
        assert!(line.contains("flags=0x08000008 (CREATE_NO_WINDOW|DETACHED_PROCESS)"), "{line}");
        assert!(line.contains("context=startup OS-version query"), "{line}");
        assert!(!line.contains("someone"), "{line}");
        assert!(spawn_line("x", "open", &[], Some(1), None)
            .contains("flags=n/a"));
    }

    #[test]
    fn instrumentation_helpers() {
        assert_eq!(
            short_fingerprint("App-Setup-1.0.exe|12345|2026-12-27T00:00:00Z|sha256:abcdef0123456789"),
            "fp=abcdef012345 size=12345");
        assert_eq!(short_fingerprint(""), "fp= size=?");
        let e = std::io::Error::from_raw_os_error(5);
        assert!(io_error_code(&e).contains("os_error=5"));
        mark_session_start();
        assert!(session_elapsed_secs() < 60);
        assert!(!os_version().is_empty());
    }

    #[test]
    fn health_preflight_and_stall_watchdog() {
        let h = health_line_with("Leveling Reality", "0.1.0",
            "abc123", "macOS 26.1", 95, "You're up to date.");
        assert!(h.starts_with(
            "health: app=LevelingReality version=v0.1.0 \
             build=abc123 os=macOS 26.1 ("), "{h}");
        assert!(h.contains("uptime=95s"), "{h}");
        assert!(h.ends_with("update=You're up to date."), "{h}");
        assert_eq!(parse_http_date_epoch(
            "Wed, 30 Dec 2026 16:49:15 GMT"),
            Some(1_798_649_355));
        assert_eq!(parse_http_date_epoch("nope"), None);
        let ok = update_preflight_line(
            Some(10_000_000_000), update_needed_bytes(5_000_000),
            Some(42));
        assert!(ok.contains("disk=ok"), "{ok}");
        assert!(ok.contains("clock_skew_s=+42 clock=ok"), "{ok}");
        let bad = update_preflight_line(
            Some(1_000), update_needed_bytes(5_000_000),
            Some(900));
        assert!(bad.contains(
            "WARNING: insufficient free disk space"), "{bad}");
        assert!(bad.contains(
            "WARNING: clock skew vs GitHub exceeds 5min"), "{bad}");
        let mut w = FrameStallWatchdog::default();
        assert!(w.observe(1.5, 10.0).is_none());
        assert!(w.observe(3.0, 13.0).unwrap()
            .contains("ui stall: frame gap 3.0s"));
        assert!(w.observe(4.0, 17.0).is_none());
        assert!(w.observe(2.5, 80.0).unwrap()
            .contains("1 more stall(s)"));
    }
    #[test]
    fn macos_app_dir_never_documents() {
        let home = std::path::Path::new("/home/example");
        let docs = std::path::Path::new("/home/example/Documents");
        let mac = app_dir_for(true, None, Some(home), Some(docs));
        assert_eq!(mac, PathBuf::from(
            "/home/example/Library/Application Support/Leveling Reality"));
        assert!(!mac.components().any(|c|
            c.as_os_str() == "Documents"));
        assert_eq!(app_dir_source(&mac), "application_support");
        assert_eq!(app_dir_for(false, None, Some(home), Some(docs)),
            PathBuf::from("/home/example/Documents/Leveling Reality"));
        assert!(!app_dir_for(true, None, None, Some(docs))
            .components().any(|c| c.as_os_str() == "Documents"));
    }

}
