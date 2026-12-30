//! Leveling Reality: standalone album LUFS leveler. No playback,
//! no plugin — drop tracks in, measure, gain, export copies.

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;
use leveling_reality::audio::{self, Mode, Plan, Track};
use leveling_reality::{diag, parallel, updater};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

const LUFS_DETENTS: [f32; 6] = [-19.0, -16.0, -15.0, -14.0, -11.0, -9.0];
fn platform_label(t: f32) -> &'static str {
    match t.round() as i32 {
        -19 => "Spotify Quiet",
        -16 => "Apple Music",
        -15 => "Deezer",
        -14 => "Spotify / YouTube / Amazon / Tidal",
        -11 => "Spotify Loud",
        -9 => "CD / club",
        _ => "",
    }
}
/// Controls row fixed widths: Target 190 + gap 12 + Output
/// 150 + gap 12 + Ceiling 132. Must fit min window inner
/// width (860 - panel margins 32 - card margins 28 = 800).
const CONTROLS_ROW_W: f32 = 496.0;
const MUTED: egui::Color32 = egui::Color32::from_rgb(0x8a, 0x99, 0xad);
const CYAN: egui::Color32 = egui::Color32::from_rgb(0x2d, 0xc8, 0xdc);
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(0x0c, 0x12, 0x1e))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x1e, 0x2a, 0x3d)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(14))
        .show(ui, add);
}

/// Aggregated knob-gesture diagnostics (one summary per drag,
/// not per frame, so the log stays sane).
#[derive(Default, Clone)]
struct Gesture {
    active: bool,
    start_val: f32,
    start_time: f64,
    last_time: f64,
    frames: u32,
    sum_dy: f32,
    max_frame_ms: f64,
    scroll_accum: f32,
}

/// Batch progress for import/measure and export: overall bar
/// with elapsed + ETA from audio-minutes processed rate.
/// (Per-file decode/measure has no callback, so per-file is
/// shown as current file name; overall is exact.)
struct Progress {
    kind: &'static str, // "Measuring" | "Exporting"
    total: usize,
    done: usize,
    current: String,
    started: std::time::Instant,
    audio_done: f64,
    audio_total: f64, // 0 = unknown yet (import)
    logged_pct: u32,
}
impl Progress {
    fn new(kind: &'static str, total: usize, audio_total: f64) -> Self {
        Self { kind, total, done: 0, current: String::new(),
            started: std::time::Instant::now(),
            audio_done: 0.0, audio_total, logged_pct: 0 }
    }
    fn fraction(&self) -> f32 {
        if self.audio_total > 0.0 {
            (self.audio_done / self.audio_total).clamp(0.0, 1.0) as f32
        } else if self.total > 0 {
            self.done as f32 / self.total as f32
        } else { 0.0 }
    }
    fn eta_secs(&self) -> Option<f64> {
        eta_from_fraction(self.started.elapsed().as_secs_f64(),
            self.fraction() as f64)
    }
}
fn eta_from_fraction(elapsed: f64, frac: f64) -> Option<f64> {
    if frac <= 0.01 || frac >= 1.0 { return None; }
    Some(elapsed * (1.0 - frac) / frac)
}
fn fmt_clock(secs: f64) -> String {
    let s = secs.round().max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s/3600, (s%3600)/60, s%60) }
    else { format!("{}:{:02}", s/60, s%60) }
}

/// One measure batch's aggregate for the summary log line:
/// per-track lines exist, this is the scan-friendly total.
#[derive(Default)]
struct MeasureStats {
    ok: usize, failed: usize, silent: usize,
    decode_health: usize, clipped: usize,
    lufs_min: f32, lufs_max: f32,
}
impl MeasureStats {
    fn note(&mut self, t: &Track) {
        if self.ok == 0 { self.lufs_min = t.lufs; self.lufs_max = t.lufs; }
        self.ok += 1;
        self.lufs_min = self.lufs_min.min(t.lufs);
        self.lufs_max = self.lufs_max.max(t.lufs);
        if t.lufs <= -69.0 { self.silent += 1; }
        if t.skipped_packets > 0 || t.decode_errors > 0
            || t.nonfinite_samples > 0 { self.decode_health += 1; }
        if t.clipped_samples > 0 { self.clipped += 1; }
    }
}

enum Msg {
    // Sequence number keeps the track list in album order
    // even though measuring finishes out of order.
    Measured(u64, Result<(Track, u128, u128), String>),
    Exported(Result<Vec<String>, String>),
    ExportProgress(usize, usize, String, f64, f64), // done,total,current,audio_done,audio_total
    Cpu(f32), // app process CPU %, 100 = one core
    UpdateCheck(Result<Option<updater::Release>, String>, bool, u128), // force offer, check ms
    Installed(Result<bool, String>),
    Screenshot(Arc<egui::ColorImage>),
}

struct App {
    tracks: Vec<Track>,
    // Album-order sequence per track, parallel to `tracks`.
    track_seqs: Vec<u64>,
    next_track_seq: u64,
    // Caps total tracks decoding/processing at once across
    // overlapping measure batches and exports.
    work_sem: Arc<parallel::Semaphore>,
    target: f32,
    ceiling: f32,
    // Raw (unsnapped) knob positions. BUG FIX 2026-12-25: the
    // knob used to start each frame from the snapped/rounded
    // value, so slow drags never accumulated and the knob felt
    // dead until a fast flick. Raw values persist across frames.
    target_raw: f32,
    ceiling_raw: f32,
    gestures: [Gesture; 2],
    startup_logged: bool,
    screenshot_arm: bool,
    mode: Mode,
    status: String,
    busy: usize,
    progress: Option<Progress>,
    measure_stats: MeasureStats,
    cpu_pct: f32,
    cpu_peak: f32,
    cpu_sum: f64,
    cpu_samples: u64,
    just_exported: bool,
    soft_clip: bool,
    export_dir: PathBuf,
    show_settings: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    update: Option<updater::Release>,
    update_status: String,
    update_installing: bool,
    update_deferred: bool,
    target_changed_at: f64,
    screenshot_pending: Option<&'static str>, // "main" then "settings"
    screenshot_main: Option<Arc<egui::ColorImage>>,
    // Frames to let the Settings window finish its fade-in
    // before capturing it. Capturing on the very next frame
    // photographed it mid-fade: a ghosted transparent overlay
    // over the main window (Shawn's capture, 2026-12-25).
    screenshot_wait_frames: u32,
    // Settings window rect (points) + scale at capture time, so
    // the settings shot can be cropped to the panel itself
    // instead of stitching the whole window a second time.
    settings_rect: Option<egui::Rect>,
    screenshot_ppp: f32,
    // Diagnostics state-change watcher (scale/focus/resize/wake).
    diag_last_frame: f64,
    diag_stall_watchdog: diag::FrameStallWatchdog,
    diag_last_scale: f32,
    diag_last_focused: Option<bool>,
    diag_pending_size: Option<(f32, f32, f64)>,
    diag_logged_size: (f32, f32),
    gpu_info: String,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        diag::init();
        diag::mark_session_start();
        // GPU adapter from the wgpu render state (name/backend/
        // type/driver) — the first question in any rendering
        // or drag-lag report.
        let gpu_info = cc.wgpu_render_state.as_ref()
            .map(|rs| {
                let info = rs.adapter.get_info();
                format!("{} backend={:?} type={:?} driver={} {}",
                    info.name, info.backend, info.device_type,
                    info.driver, info.driver_info)
            })
            .unwrap_or_else(|| "not-exposed (no wgpu render state)".into());
        diag::log(format!("Leveling Reality {} build {} started, logging {}",
            updater::VERSION, diag::BUILD,
            if diag::enabled() { "on" } else { "off" }));
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.visuals = egui::Visuals::dark();
        // Mastering Reality Normal theme: OLED near-black,
        // charcoal-navy cards, blue dominant, muted purple.
        style.visuals.panel_fill = egui::Color32::from_rgb(0x05, 0x07, 0x0b);
        style.visuals.window_fill = egui::Color32::from_rgb(0x12, 0x1a, 0x2a);
        style.visuals.extreme_bg_color = egui::Color32::from_rgb(0x12, 0x1a, 0x2a);
        style.visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x12, 0x1a, 0x2a);
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x1a, 0x26, 0x3d);
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(0x1d, 0x4e, 0x89);
        register_title_font(&cc.egui_ctx);
        cc.egui_ctx.set_global_style(style);
        let (tx, rx) = std::sync::mpsc::channel();
        // Export folder: remembered choice, else real Downloads.
        let (known_downloads, dl_source) = diag::downloads_dir_with_source();
        diag::log(format!("downloads folder: {} (source: {dl_source})",
            known_downloads.display()));
        let remembered = std::fs::read_to_string(diag::export_pref_path()).ok()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| p.is_dir());
        let export_dir = match remembered {
            // Migrate remembered old USERPROFILE\Downloads to the
            // real (possibly redirected) Known Folder Downloads.
            Some(p) if Some(&p) == diag::legacy_downloads_dir().as_ref()
                && p != known_downloads => {
                diag::log(format!(
                    "export folder migrated {} -> {} (known folder)",
                    p.display(), known_downloads.display()));
                let _ = std::fs::create_dir_all(diag::app_dir());
                let _ = std::fs::write(diag::export_pref_path(),
                    known_downloads.to_string_lossy().as_bytes());
                known_downloads
            }
            Some(p) => p,
            None => known_downloads,
        };
        let app = Self {
            tracks: Vec::new(), track_seqs: Vec::new(), next_track_seq: 0,
            work_sem: Arc::new(parallel::Semaphore::new(parallel::max_workers())),
            target: -14.0, ceiling: -1.0,
            target_raw: -14.0, ceiling_raw: -1.0,
            gestures: [Gesture::default(), Gesture::default()],
            startup_logged: false, screenshot_arm: false,
            mode: Mode::PerTrack, status: "Drop album tracks here, or add them below.".into(),
            busy: 0, progress: None, measure_stats: MeasureStats::default(), cpu_pct: 0.0, cpu_peak: 0.0, cpu_sum: 0.0, cpu_samples: 0, just_exported: false, soft_clip: false, export_dir, show_settings: false, tx, rx,
            update: None, update_status: String::new(), update_installing: false, update_deferred: false,
            target_changed_at: -10.0, screenshot_pending: None, screenshot_main: None, screenshot_wait_frames: 0, settings_rect: None, screenshot_ppp: 1.0,
            diag_last_frame: 0.0,
            diag_stall_watchdog: diag::FrameStallWatchdog::default(),
            diag_last_scale: 0.0, diag_last_focused: None,
            diag_pending_size: None, diag_logged_size: (0.0, 0.0),
            gpu_info,
        };
        // CPU sampler thread: app-process %, ~3x/sec, off UI.
        {
            let tx = app.tx.clone();
            std::thread::spawn(move || {
                let pid = sysinfo::get_current_pid()
                    .unwrap_or(sysinfo::Pid::from_u32(0));
                let mut sys = sysinfo::System::new();
                loop {
                    sys.refresh_processes(
                        sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                    if let Some(proc_) = sys.process(pid) {
                        if tx.send(Msg::Cpu(proc_.cpu_usage())).is_err() {
                            break;
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            });
        }
        app.spawn_update_check(false);
        app
    }

    fn spawn_update_check(&self, force: bool) {
        diag::log(format!("update check started (force={force})"));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let r = updater::check_latest();
            let _ = tx.send(Msg::UpdateCheck(r, force, t0.elapsed().as_millis()));
        });
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let total = paths.len();
        let mut accepted: Vec<PathBuf> = Vec::new();
        for p in paths {
            let ext = p.extension().and_then(|e| e.to_str())
                .unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "wav" | "wave" | "aif" | "aiff" | "flac" | "mp3" | "mp2" | "mp1" | "m4a" | "aac" | "mp4" | "ogg" | "oga" | "caf" | "mka" | "mkv") {
                self.status = format!("Skipped {} (not a supported audio file)",
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                diag::log(format!("rejected {}: unsupported extension .{ext}",
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                continue;
            }
            if self.tracks.iter().any(|t| t.path == p) {
                diag::log(format!("skipped duplicate {}",
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                continue;
            }
            accepted.push(p);
        }
        let n = accepted.len();
        diag::log(format!("add_paths: {total} file(s) offered, {n} accepted"));
        if n == 0 { return; }
        // Bounded workers (was one thread per file, so a big
        // album decoded everything at once and tracks landed
        // in completion order). Sequence numbers are assigned
        // in drop order; results are inserted by sequence, so
        // the list and report keep album order.
        let workers = parallel::worker_count(n);
        let seq_base = self.next_track_seq;
        self.next_track_seq += n as u64;
        self.busy += n;
        diag::log(format!(
            "measure batch: {n} track(s), {workers} worker(s)"));
        match &mut self.progress {
            Some(pr) if pr.kind == "Measuring" => { pr.total += n; }
            _ => { self.progress = Some(Progress::new("Measuring", n, 0.0));
                   self.measure_stats = MeasureStats::default();
                   self.cpu_peak = 0.0; self.cpu_sum = 0.0; self.cpu_samples = 0; }
        }
        let tx = self.tx.clone();
        let sem = self.work_sem.clone();
        std::thread::spawn(move || {
            parallel::run_bounded(n, workers, |i| {
                let p = &accepted[i];
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let _permit = sem.acquire();
                let t0 = std::time::Instant::now();
                // A panicking decode must still report back,
                // or busy never reaches zero and the deferred
                // auto-update waits forever.
                let r = std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| {
                        audio::decode(p).map(|d| {
                            let decode_ms = t0.elapsed().as_millis();
                            let t1 = std::time::Instant::now();
                            let track = audio::measure_decoded(p, &d);
                            (track, decode_ms, t1.elapsed().as_millis())
                        }).map_err(|e| format!("{name}: {e}"))
                    }))
                    .unwrap_or_else(|_| Err(format!("{name}: measuring failed")));
                let _ = tx.send(Msg::Measured(seq_base + i as u64, r));
            });
        });
    }

    fn plans(&self) -> Vec<Plan> {
        audio::plan_gains(&self.tracks, self.mode, self.target, self.ceiling)
    }

    fn export(&mut self) {
        if self.tracks.is_empty() { return; }
        self.just_exported = false;
        if self.mode == Mode::Analyze {
            // Analyze only: write the analysis report, no audio.
            let tracks = self.tracks.clone();
            let dir = self.export_dir.clone();
            self.busy += 1;
            self.status = "Saving analysis report…".into();
            diag::log(format!("analyze report: {} track(s) -> {}",
                tracks.len(), dir.display()));
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let r = write_analysis_report(&tracks, &dir)
                    .map(|p| vec![format!("Analysis report: {}", p.display())]);
                let _ = tx.send(Msg::Exported(r));
            });
            return;
        }
        let plans = self.plans();
        let tracks = self.tracks.clone();
        let dir = self.export_dir.clone();
        let (target, ceiling, mode, soft_clip) =
            (self.target, self.ceiling, self.mode, self.soft_clip);
        self.cpu_peak = 0.0; self.cpu_sum = 0.0; self.cpu_samples = 0;
        self.progress = Some(Progress::new("Exporting", tracks.len(),
            tracks.iter().map(|t| t.duration_secs).sum()));
        self.busy += 1;
        diag::log(format!("export start: {} track(s), {} worker(s), target {:.0} LUFS ({}), ceiling {:.1} dBTP, mode {:?}, soft_clip={}, ceiling_limited={} silent={}, folder {}",
            tracks.len(), parallel::worker_count(tracks.len()),
            target, platform_label(target), ceiling, mode, soft_clip,
            plans.iter().filter(|p| p.limited).count(),
            plans.iter().filter(|p| p.silent).count(), dir.display()));
        self.status = "Exporting leveled copies…".into();
        let tx = self.tx.clone();
        let sem = self.work_sem.clone();
        std::thread::spawn(move || {
            let r = export_all(&tracks, &plans, &dir, target, ceiling, mode, soft_clip, &tx, &sem);
            let _ = tx.send(Msg::Exported(r));
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Measured(seq, r) => {
                    self.busy = self.busy.saturating_sub(1);
                    if let Ok((t, _, _)) = &r {
                        if let Some(pr) = &mut self.progress {
                            if pr.kind == "Measuring" {
                                pr.done += 1;
                                pr.audio_done += t.duration_secs;
                                pr.current = t.name.clone();
                            }
                        }
                    } else if let Some(pr) = &mut self.progress {
                        if pr.kind == "Measuring" { pr.done += 1; }
                    }
                    match &r {
                        Ok((t, _, _)) => self.measure_stats.note(t),
                        Err(_) => self.measure_stats.failed += 1,
                    }
                    self.log_progress_milestone();
                    match r {
                        Ok((t, decode_ms, measure_ms)) => {
                            diag::log(format!(
                                "measured {} fmt={} sr={} bits={} ch={} dur={:.1}s decode={}ms measure={}ms {:.2} LUFS TP {:.2} mono_corr={:+.2}",
                                t.name, t.ext, t.sample_rate,
                                t.bits_per_sample.map(|b| b.to_string())
                                    .unwrap_or_else(|| "-".into()),
                                t.channels, t.duration_secs, decode_ms,
                                measure_ms, t.lufs, t.true_peak_db, t.mono_corr));
                            if t.skipped_packets > 0 || t.decode_errors > 0
                                || t.clipped_samples > 0 || t.nonfinite_samples > 0 {
                                diag::log(format!(
                                    "decode health {}: {} skipped packet(s), {} decode error(s), {} clipped sample(s), {} non-finite sample(s)",
                                    t.name, t.skipped_packets, t.decode_errors,
                                    t.clipped_samples, t.nonfinite_samples));
                            }
                            self.status = format!("{} tracks loaded.", self.tracks.len() + 1);
                            // Insert by album-order sequence:
                            // measuring finishes out of order,
                            // the list (and report) must not.
                            let at = self.track_seqs
                                .partition_point(|s| *s < seq);
                            self.track_seqs.insert(at, seq);
                            self.tracks.insert(at, t);
                        }
                        Err(e) => { self.status = e.clone(); diag::log(e); }
                    }
                    // After insert, so the measure summary's
                    // loaded/ceiling counts include this track.
                    if self.busy == 0 { self.finish_progress(); }
                }
                Msg::ExportProgress(done, total, current, ad, at) => {
                    if let Some(pr) = &mut self.progress {
                        pr.done = done; pr.total = total;
                        pr.current = current;
                        pr.audio_done = ad; pr.audio_total = at;
                    }
                    self.log_progress_milestone();
                }
                Msg::Exported(r) => {
                    self.busy = self.busy.saturating_sub(1);
                    if self.busy == 0 { self.finish_progress(); }
                    match r {
                        Ok(lines) => {
                            self.just_exported = true;
                            self.status = lines.join("\n");
                            diag::log(self.status.clone());
                        }
                        Err(e) => { self.status = format!("Export failed: {e}"); diag::log(&self.status); }
                    }
                }
                Msg::UpdateCheck(r, force, check_ms) => match r {
                    Ok(Some(rel)) => {
                        diag::log(format!("update check: latest v{}, current v{}, force={force}, {}ms, {}",
                            rel.version, updater::VERSION, check_ms,
                            diag::short_fingerprint(&rel.fingerprint)));
                        // Failed-install backoff (per
                        // fingerprint, 24h): auto-install waits,
                        // manual Reinstall / patch (force) and
                        // Update now bypass it.
                        let backed_off = if force {
                            None
                        } else {
                            updater::backoff_until(&rel)
                        };
                        if let Some(until) = backed_off {
                            if updater::update_available(&rel) {
                                self.update = Some(rel.clone());
                                self.update_deferred = false;
                                diag::log(format!(
                                    "auto-update: v{} ({}) backed off after a failed install until unix {until}; not auto-installing (Update now / Reinstall retries)",
                                    rel.version,
                                    diag::short_fingerprint(&rel.fingerprint)));
                                self.update_status = format!(
                                    "Version {} failed to install recently — will retry automatically later. Update now retries immediately.",
                                    rel.version);
                            } else {
                                self.update_status = "You're up to date.".into();
                            }
                        } else if force || updater::update_available(&rel) {
                            // Fleet standard (Homestead/Picket):
                            // detected update/patch installs
                            // itself, no click needed.
                            self.update = Some(rel.clone());
                            if self.busy > 0 || !self.tracks.is_empty() {
                                // Never interrupt work or lose
                                // loaded tracks: banner + button,
                                // auto-install when idle+empty.
                                self.update_deferred = true;
                                diag::log(format!(
                                    "auto-update: v{} detected (force={force}) but deferred: busy={} tracks_loaded={}",
                                    rel.version, self.busy, self.tracks.len()));
                                self.update_status = format!(
                                    "Version {} is available — will install when idle.", rel.version);
                            } else {
                                diag::log(format!(
                                    "auto-update: v{} detected (force={force}), installing automatically",
                                    rel.version));
                                self.update_status = format!(
                                    "Updating to version {}…", rel.version);
                                self.install_update();
                            }
                        } else {
                            self.update_status = "You're up to date.".into();
                        }
                    }
                    Ok(None) => {
                        diag::log(format!("update check: no release found, {check_ms}ms"));
                        self.update_status = "You're up to date.".into();
                    }
                    Err(e) => {
                        self.update_status = format!("Update check failed: {e}");
                        diag::error(format!("{} ({check_ms}ms)", self.update_status));
                    }
                },
                Msg::Cpu(pct) => {
                    self.cpu_pct = pct;
                    if self.progress.is_some() {
                        if pct > self.cpu_peak { self.cpu_peak = pct; }
                        self.cpu_sum += pct as f64;
                        self.cpu_samples += 1;
                    }
                }
                Msg::Screenshot(img) => self.on_screenshot(img, ctx),
                Msg::Installed(r) => {
                    self.update_installing = false;
                    match r {
                        Ok(true) => {
                            diag::log("auto-update: verified, silent install launched, restarting");
                            self.update_status = "Update downloaded — installing and restarting…".into();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Ok(false) => {
                            diag::log("auto-update: installer image downloaded and opened; drag into Applications to finish");
                            self.update_status =
                                "Downloaded. Drag the app into Applications to finish.".into();
                        }
                        Err(e) => {
                            // Failure reported, app stays open;
                            // manual retry via banner/Reinstall.
                            self.update_status = format!("Update failed: {e}");
                            diag::log(format!("auto-update failed: {e}"));
                        }
                    }
                }
            }
        }
        if self.busy > 0 { ctx.request_repaint_after(std::time::Duration::from_millis(100)); }
        if self.update_deferred && !self.update_installing
            && self.busy == 0 && self.tracks.is_empty()
            && self.update.is_some() {
            self.update_deferred = false;
            diag::log("auto-update: idle and no tracks loaded, installing deferred update");
            self.update_status = "Updating…".into();
            self.install_update();
        }
    }

    fn on_screenshot(&mut self, img: Arc<egui::ColorImage>, ctx: &egui::Context) {
        match self.screenshot_pending {
            Some("main") => {
                self.screenshot_main = Some(img);
                self.show_settings = true;
                self.screenshot_pending = Some("settings");
                // Wait out the window fade-in (egui animates new
                // windows in); capturing immediately gave a
                // ghosted, transparent Settings overlay.
                self.screenshot_wait_frames = 45;
                diag::log("screenshot: main captured, waiting for settings fade-in");
                ctx.request_repaint();
            }
            Some("settings") => {
                self.screenshot_pending = None;
                if let Some(main) = self.screenshot_main.take() {
                    // Crop the second shot to the Settings panel
                    // only; stitching the full window again gave
                    // a tall duplicate with Settings floating in
                    // it (Shawn's capture, 2026-12-25).
                    let panel = self.settings_rect
                        .and_then(|r| crop_image(&img, r, self.screenshot_ppp));
                    diag::log(format!(
                        "screenshot: main {}x{}, settings panel {}",
                        main.size[0], main.size[1],
                        panel.as_ref().map(|p| format!("{}x{}", p.size[0], p.size[1]))
                            .unwrap_or_else(|| "rect unknown, full frame".into())));
                    let tall = match &panel {
                        Some(panel) => concat_images(&main, panel),
                        None => concat_images(&main, &img),
                    };
                    match save_png(&tall, &diag::downloads_dir()
                        .join("leveling-reality-screenshot.png")) {
                        Ok(p) => {
                            diag::log("screenshot: saved leveling-reality-screenshot.png to Downloads");
                            self.status = format!("Screenshot saved: {}", p.display());
                        }
                        Err(e) => {
                            diag::error(format!("screenshot save failed: {e}"));
                            self.status = format!("Screenshot failed: {e}");
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn finish_progress(&mut self) {
        if let Some(pr) = self.progress.take() {
            let avg = if self.cpu_samples > 0 {
                self.cpu_sum / self.cpu_samples as f64 } else { 0.0 };
            diag::log(format!(
                "batch {} done: {}/{} tracks, elapsed {}, CPU (this app) avg {:.0}% peak {:.0}% ({:.1} cores peak)",
                pr.kind, pr.done, pr.total,
                fmt_clock(pr.started.elapsed().as_secs_f64()),
                avg, self.cpu_peak, self.cpu_peak / 100.0));
            if pr.kind == "Measuring" {
                let st = &self.measure_stats;
                let plans = self.plans();
                diag::log(format!(
                    "measure summary: {} ok, {} failed, LUFS {:.1}..{:.1}, silent={}, clipped={}, decode_health={}, ceiling_limited={} of {} loaded at target {:.0} LUFS / ceiling {:.1} dBTP (mode {:?})",
                    st.ok, st.failed,
                    if st.ok > 0 { st.lufs_min } else { 0.0 },
                    if st.ok > 0 { st.lufs_max } else { 0.0 },
                    st.silent, st.clipped, st.decode_health,
                    plans.iter().filter(|p| p.limited).count(),
                    self.tracks.len(), self.target, self.ceiling,
                    self.mode));
            }
        }
    }

    fn log_progress_milestone(&mut self) {
        if let Some(pr) = &mut self.progress {
            let pct = (pr.fraction() * 100.0) as u32;
            for m in [25u32, 50, 75, 100] {
                if pct >= m && pr.logged_pct < m {
                    pr.logged_pct = m;
                    diag::log(format!(
                        "progress {}: {}% ({}/{} tracks, {:.1}/{:.1} audio-min, elapsed {}, ETA {})",
                        pr.kind, m, pr.done, pr.total,
                        pr.audio_done / 60.0, pr.audio_total / 60.0,
                        fmt_clock(pr.started.elapsed().as_secs_f64()),
                        pr.eta_secs().map(fmt_clock)
                            .unwrap_or_else(|| "-".into())));
                }
            }
        }
    }

    fn install_update(&mut self) {
        if self.update_installing { return; }
        if let Some(rel) = self.update.clone() {
            self.update_installing = true;
            diag::log(format!("auto-update: downloading {} ({} bytes)",
                rel.asset_name, rel.asset_size));
            self.update_status = "Downloading update…".into();
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Installed(updater::download_and_install(&rel)));
            });
        }
    }
}

fn open_folder(dir: &PathBuf) {
    #[cfg(target_os = "windows")]
    let r = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer").arg(dir)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
    };
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(dir).spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(dir).spawn();
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let program = "xdg-open";
    let flags = if cfg!(target_os = "windows") {
        Some(0x0800_0000)
    } else { None };
    let args = vec![dir.to_string_lossy().into_owned()];
    match r {
        Ok(child) => diag::log_spawn(
            "open export folder button", program, &args,
            child.id(), flags),
        Err(e) => diag::log_spawn_failed(
            "open export folder button", program, &args, flags, &e),
    }
}

fn fmt_dur(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn export_all(tracks: &[Track], plans: &[Plan], dir: &PathBuf,
              target: f32, ceiling: f32, mode: Mode, soft_clip: bool,
              tx: &Sender<Msg>, sem: &parallel::Semaphore)
    -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let batch_t0 = std::time::Instant::now();
    let audio_total: f64 = tracks.iter().map(|t| t.duration_secs).sum();
    // Desired LUFS per track (before ceiling clamp).
    let offset = match mode {
        Mode::AlbumAverage => audio::album_average_lufs(tracks)
            .map(|avg| target - avg).unwrap_or(0.0),
        _ => 0.0,
    };
    let want_gain: Vec<f32> = tracks.iter().map(|t| match mode {
        Mode::PerTrack => target - t.lufs,
        Mode::AlbumAverage => offset,
        Mode::Analyze => 0.0,
    }).collect();
    // Reserve every output path up front, in album order:
    // same-named tracks from different folders get their
    // suffixes deterministically and can never race onto
    // the same file and overwrite each other.
    let mut reserved: Vec<PathBuf> = Vec::with_capacity(tracks.len());
    for t in tracks {
        let out = audio::reserve_export_path(t, dir, &reserved);
        reserved.push(out);
    }
    // Bounded workers (was one thread per track, every track
    // decoding at once). Results come back in album order,
    // so the report and status lines are unchanged.
    let workers = parallel::worker_count(tracks.len());
    let done = std::sync::atomic::AtomicUsize::new(0);
    let audio_done = std::sync::Mutex::new(0.0f64);
    let indices: Vec<usize> = (0..tracks.len()).collect();
    let results: Vec<Result<(Track, Plan, Track, PathBuf, f32), String>> =
        parallel::map_ordered(&indices, workers, |_, &i| {
            let (t, p, want) = (&tracks[i], &plans[i], want_gain[i]);
            let _permit = sem.acquire();
            let _ = tx.send(Msg::ExportProgress(
                done.load(std::sync::atomic::Ordering::Relaxed),
                tracks.len(), t.name.clone(),
                *audio_done.lock().unwrap(), audio_total));
            let t0 = std::time::Instant::now();
            let info = match audio::export_leveled_to(
                t, p.gain_db, want, ceiling, soft_clip, dir, &reserved[i]) {
                Ok(info) => info,
                Err(e) => {
                    diag::error(format!("export failed {}: {e}", t.name));
                    return Err(format!("{}: {e}", t.name));
                }
            };
            let write_ms = t0.elapsed().as_millis();
            let mut after = t.clone();
            after.lufs = info.achieved_lufs;
            after.true_peak_db = info.true_peak_db;
            let desired = t.lufs + want;
            diag::log(format!(
                "exported {} gain={:+.2}dB clamped={} soft_clip_drive={:+.2}dB write={}ms achieved {:.2} LUFS (delta vs desired {:+.2}) TP {:.2}",
                info.path.file_name().unwrap_or_default().to_string_lossy(),
                p.gain_db, p.limited, info.drive_db, write_ms,
                info.achieved_lufs, info.achieved_lufs - desired,
                info.true_peak_db));
            let mut ad = audio_done.lock().unwrap();
            *ad += t.duration_secs;
            let ad_now = *ad;
            drop(ad);
            let n = done.fetch_add(1,
                std::sync::atomic::Ordering::Relaxed) + 1;
            let _ = tx.send(Msg::ExportProgress(n, tracks.len(),
                t.name.clone(), ad_now, audio_total));
            Ok((t.clone(), *p, after, info.path, info.drive_db))
        }).into_iter()
        .map(|r| r.unwrap_or_else(|| Err("export thread panicked".into())))
        .collect();
    let failed = results.iter().filter(|r| r.is_err()).count();
    if failed > 0 {
        diag::log(format!(
            "export batch: {} of {} track(s) failed, wall {:.2}s; first error follows in status",
            failed, results.len(),
            batch_t0.elapsed().as_secs_f64()));
    }
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    for r in results {
        let (t, p, after, out, drive) = r?;
        lines.push(format!("{} → {:.1} LUFS (gain {:+.1} dB{})",
            out.file_name().unwrap_or_default().to_string_lossy(),
            after.lufs, p.gain_db,
            if drive > 0.0 { format!(", soft clip +{drive:.1} dB") }
            else if p.limited { ", ceiling-limited".into() }
            else { String::new() }));
        rows.push((t, p, after, out, drive));
    }
    let report = write_report(&rows, dir, target, ceiling, mode, soft_clip)?;
    let wall = batch_t0.elapsed().as_secs_f64();
    let audio_secs = audio_total;
    diag::log(format!(
        "export batch done: {} track(s), {} worker(s), ceiling_limited={} soft_clipped={} silent={}, {:.1} audio-min, wall {:.2}s, {:.1}x realtime, report {}",
        rows.len(), workers,
        rows.iter().filter(|r| r.1.limited).count(),
        rows.iter().filter(|r| r.4 > 0.0).count(),
        rows.iter().filter(|r| r.1.silent).count(),
        audio_secs / 60.0, wall,
        if wall > 0.0 { audio_secs / wall } else { 0.0 },
        report.display()));
    lines.push(format!("Report: {}", report.display()));
    lines.insert(0, format!("Exported {} track(s) to {}", rows.len(), dir.display()));
    Ok(lines)
}

fn write_report(rows: &[(Track, Plan, Track, PathBuf, f32)], dir: &PathBuf,
                target: f32, ceiling: f32, mode: Mode, soft_clip: bool) -> Result<PathBuf, String> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut path = dir.join("leveling-report.txt");
    if path.exists() {
        path = dir.join(format!("leveling-report-{secs}.txt"));
    }
    let mode_name = match mode {
        Mode::PerTrack => "every track to target",
        Mode::AlbumAverage => "album average to target (balance kept)",
        Mode::Analyze => "analyze only",
    };
    let mut s = String::new();
    s.push_str("Output format: WAV (lossless; lossy inputs are not re-encoded).\n");
    s.push_str(&format!("Leveling Reality report\nTarget: {} ({} LUFS)\nCeiling: {:.1} dBTP\nMode: {}\nSoft clip: {}\nDate (unix): {}\n\n",
        platform_label(target), target as i32, ceiling, mode_name,
        if soft_clip { "on" } else { "off" }, secs));
    s.push_str(&format!("{:<40} {:>6} {:>9} {:>9} {:>9} {:>9} {:>8}  {}\n",
        "Track", "Length", "LUFS bef", "LUFS aft", "TP bef", "TP aft", "Gain", "Notes"));
    for (t, p, after, _, drive) in rows {
        s.push_str(&format!("{:<40} {:>6} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>+8.1}  {}\n",
            truncate(&t.name, 40), fmt_dur(t.duration_secs),
            t.lufs, after.lufs, t.true_peak_db, after.true_peak_db, p.gain_db,
            if p.silent { "silent, untouched".to_string() }
            else if *drive > 0.0 {
                format!("soft clip +{drive:.1} dB, delta {:+.2} LU",
                    after.lufs - target)
            }
            else if p.limited { "ceiling-clamped".to_string() }
            else { String::new() }));
    }
    let spread = |vals: &[f32]| -> f32 {
        let v: Vec<f32> = vals.iter().cloned().filter(|x| *x > -69.0).collect();
        if v.len() < 2 { 0.0 } else {
            v.iter().cloned().fold(f32::MIN, f32::max)
                - v.iter().cloned().fold(f32::MAX, f32::min)
        }
    };
    let before: Vec<f32> = rows.iter().map(|r| r.0.lufs).collect();
    let after: Vec<f32> = rows.iter().map(|r| r.2.lufs).collect();
    s.push_str(&format!("\nAlbum LUFS spread: {:.1} LU before, {:.1} LU after.\n",
        spread(&before), spread(&after)));
    std::fs::write(&path, s).map_err(|e| e.to_string())?;
    Ok(path)
}

fn write_analysis_report(tracks: &[Track], dir: &PathBuf) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut path = dir.join("leveling-analysis.txt");
    if path.exists() {
        path = dir.join(format!("leveling-analysis-{secs}.txt"));
    }
    let mut s = String::new();
    s.push_str(&format!("Leveling Reality analysis (no audio written)\nDate (unix): {secs}\n\n"));
    s.push_str(&format!("{:<40} {:>6} {:>9} {:>9} {:>9}  {}\n",
        "Track", "Length", "LUFS", "True peak", "Mono corr", "Format"));
    for t in tracks {
        s.push_str(&format!("{:<40} {:>6} {:>9.1} {:>9.1} {:>+9.2}  {} {} Hz {}ch\n",
            truncate(&t.name, 40), fmt_dur(t.duration_secs), t.lufs,
            t.true_peak_db, t.mono_corr, t.ext, t.sample_rate, t.channels));
    }
    if let Some(avg) = audio::album_average_lufs(tracks) {
        let vals: Vec<f32> = tracks.iter().map(|t| t.lufs)
            .filter(|v| *v > -69.0).collect();
        let spread = if vals.len() < 2 { 0.0 } else {
            vals.iter().cloned().fold(f32::MIN, f32::max)
                - vals.iter().cloned().fold(f32::MAX, f32::min)
        };
        s.push_str(&format!("\nAlbum average: {avg:.1} LUFS, spread {spread:.1} LU across {} track(s).\n",
            tracks.len()));
    }
    std::fs::write(&path, s).map_err(|e| e.to_string())?;
    diag::log(format!("analysis report written: {}", path.display()));
    Ok(path)
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() }
    else { s.chars().take(n - 1).collect::<String>() + "…" }
}

/// Knob with Mastering Reality's proven feel: vertical drag at
/// 0.004 normalized/px (full range in 250 px), Shift = fine
/// (0.0008), double-click resets, scroll wheel steps.
/// `raw` is the persistent unsnapped position (see App fields);
/// returns the display value (snapped to detents, or 0.1 steps).
#[allow(clippy::too_many_arguments)]
fn knob(ui: &mut egui::Ui, label: &str, raw: &mut f32, min: f32, max: f32,
        default: f32, detents: Option<&[f32]>, gesture: &mut Gesture,
        fmt: &dyn Fn(f32) -> String) -> f32 {
    let display_of = |v: f32| -> f32 {
        match detents {
            Some(ds) => *ds.iter()
                .min_by(|a, b| (v - **a).abs()
                    .partial_cmp(&(v - **b).abs())
                    .unwrap_or(std::cmp::Ordering::Equal))
                .unwrap_or(&default),
            None => (v * 10.0).round() / 10.0,
        }
    };
    let prev_display = display_of(*raw);
    let mut display = prev_display;
    // Fixed-width column: vertical_centered alone expands to all
    // remaining width in a horizontal row, pushing siblings off
    // the right edge (Shawn's 1020pt screenshot, 2026-12-25).
    ui.allocate_ui_with_layout(egui::vec2(132.0, 132.0),
        egui::Layout::top_down(egui::Align::Center), |ui| {
        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(84.0, 84.0), egui::Sense::click_and_drag());
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        if resp.hovered() || resp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if resp.drag_started() {
            *gesture = Gesture { active: true, start_val: display,
                start_time: now, last_time: now, ..Default::default() };
            let win = ctx.content_rect();
            diag::log(format!(
                "knob {label} drag start: value={display:.1} scale={:.2} window={:.0}x{:.0}pt",
                ctx.pixels_per_point(), win.width(), win.height()));
        }
        if resp.dragged() {
            let dy = resp.drag_delta().y;
            let fine = ctx.input(|i| i.modifiers.shift);
            let speed = if fine { 0.0008 } else { 0.004 }; // MR values
            *raw = (*raw - dy * speed * (max - min)).clamp(min, max);
            gesture.frames += 1;
            gesture.sum_dy += dy;
            let dt_ms = (now - gesture.last_time) * 1000.0;
            if dt_ms > gesture.max_frame_ms { gesture.max_frame_ms = dt_ms; }
            gesture.last_time = now;
            display = display_of(*raw);
            if (display - prev_display).abs() > 0.001 {
                diag::log(format!("knob {label} step: {prev_display:.1} -> {display:.1}"));
            }
        }
        if resp.drag_stopped() && gesture.active {
            gesture.active = false;
            let dur = (now - gesture.start_time).max(0.001);
            diag::log(format!(
                "knob {label} drag end: {:.1} -> {:.1}, {:.2}s, {} frames, sum_dy={:.0}px, avg frame {:.1}ms, max frame {:.1}ms, scale={:.2}",
                gesture.start_val, display, dur, gesture.frames,
                gesture.sum_dy, dur * 1000.0 / gesture.frames.max(1) as f64,
                gesture.max_frame_ms, ctx.pixels_per_point()));
        }
        if resp.double_clicked() {
            *raw = default;
            display = display_of(*raw);
            diag::log(format!("knob {label} double-click reset -> {display:.1}"));
        }
        if resp.hovered() {
            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.0 {
                gesture.scroll_accum += scroll;
                if gesture.scroll_accum.abs() >= 24.0 {
                    let dir = gesture.scroll_accum.signum();
                    gesture.scroll_accum = 0.0;
                    match detents {
                        Some(ds) => {
                            let idx = ds.iter().position(|d| (*d - display).abs() < 0.01)
                                .unwrap_or(3);
                            let next = (idx as i32 + dir as i32)
                                .clamp(0, ds.len() as i32 - 1) as usize;
                            *raw = ds[next];
                        }
                        None => {
                            let step = if ctx.input(|i| i.modifiers.shift) { 0.1 } else { 0.5 };
                            *raw = (*raw + dir * step).clamp(min, max);
                        }
                    }
                    display = display_of(*raw);
                    diag::log(format!("knob {label} scroll -> {display:.1}"));
                }
            }
        }
        // Draw: MR-style arc + ticks + pointer.
        let c = rect.center();
        let r = 32.0;
        let painter = ui.painter();
        let frac = ((display - min) / (max - min)).clamp(0.0, 1.0);
        let start = std::f32::consts::FRAC_PI_4 * 3.0;
        let sweep = std::f32::consts::FRAC_PI_2 * 3.0;
        for i in 0..=10 {
            let a = start + sweep * i as f32 / 10.0;
            let d = egui::vec2(a.cos(), a.sin());
            painter.line_segment([c + d * (r + 3.0), c + d * (r + 6.0)],
                egui::Stroke::new(1.0, MUTED.gamma_multiply(0.6)));
        }
        painter.circle_filled(c, r, egui::Color32::from_rgb(0x16, 0x1e, 0x2c));
        painter.circle_stroke(c, r, egui::Stroke::new(1.0,
            CYAN.gamma_multiply(if resp.hovered() || resp.dragged() { 0.9 } else { 0.55 })));
        let steps = 48;
        for i in 0..steps {
            let a0 = start + sweep * i as f32 / steps as f32;
            let a1 = start + sweep * (i + 1) as f32 / steps as f32;
            let lit = (i as f32 / steps as f32) <= frac;
            painter.line_segment(
                [c + egui::vec2(a0.cos(), a0.sin()) * (r - 3.0),
                 c + egui::vec2(a1.cos(), a1.sin()) * (r - 3.0)],
                egui::Stroke::new(3.0, if lit { CYAN }
                    else { egui::Color32::from_rgb(0x24, 0x30, 0x42) }));
        }
        let ang = start + sweep * frac;
        let d = egui::vec2(ang.cos(), ang.sin());
        painter.line_segment([c + d * r * 0.30, c + d * r * 0.68],
            egui::Stroke::new(2.5, egui::Color32::WHITE));
        painter.circle_filled(c, 2.5, CYAN);
        ui.label(egui::RichText::new(label).color(MUTED).size(11.0));
        ui.label(egui::RichText::new(fmt(display)).strong().size(14.0));
    });
    display
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        // Reason is window close unless an update install is
        // in flight (that path closes the viewport itself).
        diag::log(format!(
            "session end: reason={} duration={}s {} track(s) loaded, busy={}",
            if self.update_installing { "update-install" } else { "window-close" },
            diag::session_elapsed_secs(), self.tracks.len(), self.busy));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        // Diagnostics state changes only (no per-frame logging):
        // wake/stall frame gaps, DPI scale, focus, settled resize.
        {
            let now = ctx.input(|i| i.time);
            // UI freeze watchdog: frame gap over 2s logs
            // once, repeats inside a minute are counted.
            // The 1s heartbeat repaint below keeps frames
            // coming while idle so a gap means a stall (or
            // sleep), not just an untouched window.
            if self.diag_last_frame > 0.0 {
                if let Some(line) = self.diag_stall_watchdog
                    .observe(now - self.diag_last_frame, now)
                {
                    diag::log(line);
                }
            }
            self.diag_last_frame = now;
            diag::set_update_status(&self.update_status);
            ctx.request_repaint_after(
                std::time::Duration::from_secs(1));
            let scale = ctx.pixels_per_point();
            if self.diag_last_scale > 0.0 && (scale - self.diag_last_scale).abs() > 0.01 {
                let win = ctx.content_rect();
                diag::log(format!(
                    "display scale {:.2} -> {:.2}, window {:.0}x{:.0}pt",
                    self.diag_last_scale, scale, win.width(), win.height()));
            }
            if scale > 0.0 { self.diag_last_scale = scale; }
            let focused = ctx.input(|i| i.viewport().focused);
            if focused.is_some() && self.diag_last_focused.is_some()
                && focused != self.diag_last_focused {
                diag::log(format!("window focus {}",
                    if focused == Some(true) { "gained" } else { "lost" }));
            }
            if focused.is_some() { self.diag_last_focused = focused; }
            let win = ctx.content_rect();
            let size = (win.width(), win.height());
            if self.diag_logged_size == (0.0, 0.0) {
                self.diag_logged_size = size;
            } else if (size.0 - self.diag_logged_size.0).abs() > 2.0
                || (size.1 - self.diag_logged_size.1).abs() > 2.0 {
                match self.diag_pending_size {
                    Some((pw, ph, since))
                        if (pw - size.0).abs() <= 2.0 && (ph - size.1).abs() <= 2.0 => {
                        if now - since >= 1.0 {
                            diag::log(format!(
                                "window resized {:.0}x{:.0}pt -> {:.0}x{:.0}pt (scale {:.2})",
                                self.diag_logged_size.0, self.diag_logged_size.1,
                                size.0, size.1, scale));
                            self.diag_logged_size = size;
                            self.diag_pending_size = None;
                        }
                    }
                    _ => self.diag_pending_size = Some((size.0, size.1, now)),
                }
            } else {
                self.diag_pending_size = None;
            }
        }

        // Drag and drop
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter()
            .map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            diag::log(format!("drag/drop: {} file(s) dropped", dropped.len()));
            self.add_paths(dropped);
        }

        // Startup diagnostics once (first frame has real scale).
        if !self.startup_logged {
            self.startup_logged = true;
            let win = ctx.content_rect();
            diag::log(format!(
                "startup: v{} build={} os={} os_version={} arch={} cpu_cores={} gpu={} scale={:.2} native_scale={} zoom={:.2} window={:.0}x{:.0}pt monitor={} refresh=not-exposed-by-egui export_folder={}",
                updater::VERSION, diag::BUILD, std::env::consts::OS,
                diag::os_version(), std::env::consts::ARCH,
                std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
                self.gpu_info,
                ctx.pixels_per_point(),
                ctx.native_pixels_per_point().map(|v| format!("{v:.2}"))
                    .unwrap_or_else(|| "?".into()),
                ctx.zoom_factor(), win.width(), win.height(),
                ctx.input(|i| i.viewport().monitor_size)
                    .map(|m| format!("{:.0}x{:.0}", m.x, m.y))
                    .unwrap_or_else(|| "?".into()),
                self.export_dir.display()));
        }
        // Settings capture: count down the fade-in wait, then
        // capture a fully opaque, settled Settings window.
        if self.screenshot_pending == Some("settings")
            && self.screenshot_wait_frames > 0 {
            self.screenshot_wait_frames -= 1;
            ctx.request_repaint();
            if self.screenshot_wait_frames == 0 {
                diag::log("screenshot: capturing settings");
                let tx = self.tx.clone();
                ctx.request_screenshot(move |image| {
                    let _ = tx.send(Msg::Screenshot(image));
                });
            }
        }
        // Screenshot arm: settings closed for one frame, then capture.
        if self.screenshot_arm {
            self.screenshot_arm = false;
            self.screenshot_pending = Some("main");
            let tx = self.tx.clone();
            ctx.request_screenshot(move |image| {
                let _ = tx.send(Msg::Screenshot(image));
            });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new()
                .fill(egui::Color32::from_rgb(0x05, 0x07, 0x0b))
                .inner_margin(egui::Margin::same(16)))
            .show(ui, |ui| {
            // Export bar pinned to the bottom.
            egui::Panel::bottom("export_bar")
                .frame(egui::Frame::new()
                    .fill(egui::Color32::from_rgb(0x0c, 0x12, 0x1e))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x1e, 0x2a, 0x3d)))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(12)))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let can = !self.tracks.is_empty() && self.busy == 0;
                        let btn = egui::Button::new(
                            egui::RichText::new(if self.mode == Mode::Analyze {
                                "Save report"
                            } else { "Export leveled copies" })
                                .size(15.0).strong())
                            .fill(egui::Color32::from_rgb(0x1d, 0x4e, 0x89))
                            .min_size(egui::vec2(210.0, 38.0));
                        if ui.add_enabled(can, btn).clicked() { self.export(); }
                        if self.busy > 0 { ui.spinner(); ui.label("Working…"); }
                        ui.separator();
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("Export to:").color(MUTED));
                                ui.label(self.export_dir.display().to_string());
                                if ui.button("Choose folder…").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new()
                                        .set_directory(&self.export_dir).pick_folder() {
                                        self.export_dir = dir;
                                        let _ = std::fs::create_dir_all(diag::app_dir());
                                        let _ = std::fs::write(diag::export_pref_path(),
                                            self.export_dir.to_string_lossy().as_bytes());
                                        diag::log(format!("export folder -> {}",
                                            self.export_dir.display()));
                                    }
                                }
                                if self.export_dir != diag::downloads_dir()
                                    && ui.button("Use Downloads").clicked() {
                                    self.export_dir = diag::downloads_dir();
                                    let _ = std::fs::write(diag::export_pref_path(),
                                        self.export_dir.to_string_lossy().as_bytes());
                                }
                                let open_btn = egui::Button::new(
                                    egui::RichText::new("Open export folder")
                                        .strong())
                                    .fill(if self.just_exported {
                                        egui::Color32::from_rgb(0x1d, 0x7a, 0x4e)
                                    } else {
                                        egui::Color32::from_rgb(0x12, 0x1a, 0x2a)
                                    });
                                if ui.add(open_btn).clicked() {
                                    open_folder(&self.export_dir.clone());
                                }
                            });
                            ui.label(egui::RichText::new(
                                "Originals are never touched. Exports are WAV at the source sample rate/bit depth; a leveling-report.txt is written with them.")
                                .color(MUTED).size(11.0));
                        });
                    });
                    if let Some(pr) = &self.progress {
                        ui.add_space(8.0);
                        let frac = pr.fraction();
                        ui.add(egui::ProgressBar::new(frac)
                            .fill(CYAN)
                            .desired_width(ui.available_width())
                            .text(format!("{:.0}%", frac * 100.0)));
                        let eta = pr.eta_secs()
                            .map(|e| format!("ETA {}", fmt_clock(e)))
                            .unwrap_or_else(|| "ETA …".into());
                        ui.label(egui::RichText::new(format!(
                            "{} {}/{} tracks{} · elapsed {} · {}",
                            pr.kind, pr.done, pr.total,
                            if pr.current.is_empty() { String::new() }
                            else { format!(" · {}", truncate(&pr.current, 48)) },
                            fmt_clock(pr.started.elapsed().as_secs_f64()), eta))
                            .color(MUTED).size(11.5));
                        let cores = std::thread::available_parallelism()
                            .map(|n| n.get()).unwrap_or(1) as f32;
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!(
                                "CPU (this app) {:.0}% · {:.1}/{:.0} cores",
                                self.cpu_pct, self.cpu_pct / 100.0, cores))
                                .color(MUTED).size(11.5));
                            ui.add(egui::ProgressBar::new(
                                (self.cpu_pct / (cores * 100.0)).clamp(0.0, 1.0))
                                .fill(egui::Color32::from_rgb(0x7c, 0x6c, 0xf0))
                                .desired_width(180.0));
                        });
                        ctx.request_repaint_after(
                            std::time::Duration::from_millis(250));
                    }
                    if !self.status.is_empty() {
                        ui.label(egui::RichText::new(&self.status).size(12.0));
                    }
                });

            // Header
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("LEVELING REALITY").font(title_font_id(&ctx)));
                ui.label(egui::RichText::new(format!("v{}", updater::VERSION)).color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.show_settings = !self.show_settings;
                        diag::log(format!("settings {}",
                            if self.show_settings { "opened" } else { "closed" }));
                    }
                });
            });
            ui.add_space(10.0);
            if self.update.is_some() {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        if self.update_installing { ui.spinner(); }
                        ui.colored_label(CYAN, &self.update_status);
                        if !self.update_installing {
                            if ui.button("Update now").clicked() { self.install_update(); }
                            if ui.button("Dismiss").clicked() { self.update = None; self.update_deferred = false; diag::log("auto-update: dismissed by user"); }
                        }
                    });
                });
                ui.add_space(10.0);
            }

            // Controls card (MR bridge style). Two rows always:
            // knobs, then mode. Fixed-width columns only — a
            // vertical_centered in a horizontal row expands to
            // all remaining width and clipped Ceiling/Mode off
            // the right edge at 1020pt (2026-12-25 screenshot).
            card(ui, |ui| {
                let avail = ui.available_width();
                ui.horizontal(|ui| {
                    // Target 190 + gap 12 + Output 150 + gap 12
                    // + Ceiling 132 = 496, centered.
                    ui.add_space(((avail - CONTROLS_ROW_W) / 2.0).max(0.0));
                    ui.allocate_ui_with_layout(egui::vec2(190.0, 150.0),
                        egui::Layout::top_down(egui::Align::Center), |ui| {
                        let mut raw = self.target_raw;
                        let mut g = self.gestures[0].clone();
                        let t = knob(ui, "Target", &mut raw, -19.0, -9.0, -14.0,
                            Some(&LUFS_DETENTS), &mut g,
                            &|v| format!("{} LUFS", v.round() as i32));
                        self.target_raw = raw;
                        self.gestures[0] = g;
                        if (t - self.target).abs() > 0.01 {
                            self.target = t;
                            self.target_changed_at = ctx.input(|i| i.time);
                        }
                        let age = ctx.input(|i| i.time) - self.target_changed_at;
                        let alpha = if age < 2.5 {
                            ctx.request_repaint_after(std::time::Duration::from_millis(50));
                            1.0
                        } else { 0.75 };
                        ui.label(egui::RichText::new(platform_label(self.target))
                            .color(CYAN.gamma_multiply(alpha)).size(11.0));
                    });
                    ui.add_space(12.0);
                    ui.allocate_ui_with_layout(egui::vec2(150.0, 150.0),
                        egui::Layout::top_down(egui::Align::Center), |ui| {
                        ui.add_space(30.0);
                        let plans = self.plans();
                        let readout = if self.mode == Mode::Analyze || plans.is_empty() {
                            "— dB".to_string()
                        } else if self.mode == Mode::AlbumAverage {
                            format!("{:+.1} dB", plans[0].gain_db)
                        } else {
                            let lo = plans.iter().map(|p| p.gain_db)
                                .fold(f32::MAX, f32::min);
                            let hi = plans.iter().map(|p| p.gain_db)
                                .fold(f32::MIN, f32::max);
                            if (hi - lo).abs() < 0.05 { format!("{hi:+.1} dB") }
                            else { format!("{lo:+.1} … {hi:+.1} dB") }
                        };
                        ui.label(egui::RichText::new(readout).size(22.0).strong());
                        ui.label(egui::RichText::new("Output gain").color(MUTED).size(11.0));
                    });
                    ui.add_space(12.0);
                    let mut raw = self.ceiling_raw;
                    let mut g = self.gestures[1].clone();
                    let c = knob(ui, "Ceiling", &mut raw, -6.0, 0.0, -1.0,
                        None, &mut g, &|v| format!("{v:.1} dB"));
                    self.ceiling_raw = raw;
                    self.gestures[1] = g;
                    self.ceiling = c;
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(8.0);
                // Mode row, centered, wraps at narrow widths.
                ui.vertical_centered(|ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x08, 0x0d, 0x16))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x1e, 0x2a, 0x3d)))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for (mode, text) in [
                                    (Mode::PerTrack, "Every track to target"),
                                    (Mode::AlbumAverage, "Album average (keep balance)"),
                                    (Mode::Analyze, "Analyze only"),
                                ] {
                                    let sel = self.mode == mode;
                                    let btn = egui::Button::new(text)
                                        .fill(if sel {
                                            egui::Color32::from_rgb(0x1d, 0x4e, 0x89)
                                        } else { egui::Color32::TRANSPARENT })
                                        .stroke(egui::Stroke::NONE);
                                    if ui.add(btn).clicked() && !sel {
                                        self.mode = mode;
                                        diag::log(format!("mode -> {mode:?}"));
                                    }
                                }
                            });
                        });
                    ui.add_space(6.0);
                    if ui.checkbox(&mut self.soft_clip,
                        "Soft clip to reach target (ceiling-limited tracks)")
                        .changed() {
                        diag::log(format!("soft clip -> {}", self.soft_clip));
                    }
                    ui.label(egui::RichText::new(
                        "Off: gain stops at the ceiling. On: extra gain is soft-clipped so the track still hits the LUFS target.")
                        .color(MUTED).size(11.0));
                    if let Some(avg) = audio::album_average_lufs(&self.tracks) {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(
                            format!("Album average now: {avg:.1} LUFS"))
                            .color(MUTED).size(11.0));
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(
                        "Drag knobs vertically · Shift = fine · scroll = step · double-click = reset")
                        .color(MUTED).size(11.0));
                });
            });
            ui.add_space(10.0);

            // Tracks card fills remaining height (no dead space).
            let tracks_h = ui.available_height();
            card(ui, |ui| {
                ui.set_min_height((tracks_h - 28.0).max(80.0));
                ui.set_max_height((tracks_h - 28.0).max(80.0));
                ui.horizontal(|ui| {
                    if ui.button("Add tracks…").clicked() {
                        if let Some(files) = rfd::FileDialog::new()
                            .add_filter("Audio", &["wav", "wave", "aif", "aiff", "flac", "mp3", "mp2", "m4a", "aac", "mp4", "ogg", "oga", "caf", "mka"])
                            .pick_files() {
                            diag::log(format!("picker: {} file(s) chosen", files.len()));
                            self.add_paths(files);
                        } else {
                            diag::log("picker: cancelled");
                        }
                    }
                    if ui.button("Clear").clicked() {
                        diag::log(format!("cleared {} track(s)", self.tracks.len()));
                        self.tracks.clear();
                        self.track_seqs.clear();
                        self.status = "Cleared.".into();
                    }
                    if ui.button("Reset").clicked() {
                        self.target = -14.0; self.target_raw = -14.0;
                        self.ceiling = -1.0; self.ceiling_raw = -1.0;
                        self.mode = Mode::PerTrack;
                        self.target_changed_at = ctx.input(|i| i.time);
                        diag::log("controls reset to -14 LUFS / -1.0 dBTP / per-track");
                    }
                    if !self.tracks.is_empty() {
                        ui.label(egui::RichText::new(
                            format!("{} track(s)", self.tracks.len()))
                            .color(MUTED).size(11.0));
                    }
                });
                ui.add_space(8.0);
                if self.tracks.is_empty() {
                    // Centered dashed drop zone
                    let drop_h = ui.available_height().max(60.0);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), drop_h),
                        egui::Sense::hover());
                    let painter = ui.painter();
                    let dash = 8.0;
                    let col = MUTED.gamma_multiply(0.55);
                    let mut x = rect.left();
                    while x < rect.right() {
                        let x2 = (x + dash).min(rect.right());
                        painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x2, rect.top())], egui::Stroke::new(1.0, col));
                        painter.line_segment([egui::pos2(x, rect.bottom()), egui::pos2(x2, rect.bottom())], egui::Stroke::new(1.0, col));
                        x += dash * 2.0;
                    }
                    let mut y = rect.top();
                    while y < rect.bottom() {
                        let y2 = (y + dash).min(rect.bottom());
                        painter.line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.left(), y2)], egui::Stroke::new(1.0, col));
                        painter.line_segment([egui::pos2(rect.right(), y), egui::pos2(rect.right(), y2)], egui::Stroke::new(1.0, col));
                        y += dash * 2.0;
                    }
                    painter.text(rect.center() - egui::vec2(0.0, 14.0),
                        egui::Align2::CENTER_CENTER,
                        "Drop album tracks here",
                        egui::FontId::proportional(17.0),
                        egui::Color32::from_rgb(0xc8, 0xd4, 0xe4));
                    painter.text(rect.center() + egui::vec2(0.0, 14.0),
                        egui::Align2::CENTER_CENTER,
                        "WAV, AIFF, FLAC, MP3, M4A/AAC, OGG/Vorbis and more — mixed formats fine",
                        egui::FontId::proportional(11.5), MUTED);
                } else {
                    let plans = self.plans();
                    egui::ScrollArea::vertical().max_height(ui.available_height().max(60.0)).show(ui, |ui| {
                        egui::Grid::new("tracks").striped(true)
                            .min_col_width(72.0)
                            .spacing(egui::vec2(14.0, 6.0))
                            .show(ui, |ui| {
                            for h in ["Track", "Length", "LUFS", "True peak",
                                      "Gain", "LUFS after", "Mono corr", ""] {
                                ui.label(egui::RichText::new(h).color(MUTED)
                                    .size(11.0).strong());
                            }
                            ui.end_row();
                            let mut remove: Option<usize> = None;
                            for (i, (t, p)) in self.tracks.iter().zip(&plans).enumerate() {
                                ui.label(truncate(&t.name, 42));
                                ui.label(fmt_dur(t.duration_secs));
                                ui.label(if t.lufs <= -69.0 { "silent".into() }
                                         else { format!("{:.1}", t.lufs) });
                                ui.label(format!("{:.1} dBTP", t.true_peak_db));
                                ui.label(if self.mode == Mode::Analyze { "—".into() } else { format!("{:+.1} dB", p.gain_db) });
                                ui.label(if p.silent || self.mode == Mode::Analyze { "—".into() }
                                         else { format!("{:.1}", t.lufs + p.gain_db) });
                                ui.label(format!("{:+.2}", t.mono_corr));
                                ui.horizontal(|ui| {
                                    if p.limited {
                                        ui.colored_label(egui::Color32::from_rgb(0xf0, 0xb4, 0x29),
                                            if self.soft_clip { "soft clip" }
                                            else { "ceiling-limited" });
                                    }
                                    if ui.small_button("✕").clicked() { remove = Some(i); }
                                });
                                ui.end_row();
                            }
                            if let Some(i) = remove {
                                diag::log(format!("removed track {}",
                                    self.tracks[i].name));
                                self.tracks.remove(i);
                                self.track_seqs.remove(i);
                            }
                        });
                    });
                }
            });
        });

        // Settings as its own window, not inline.
        if self.show_settings {
            let mut open = true;
            let settings_resp = egui::Window::new("Settings")
                .open(&mut open)
                .resizable(false)
                .default_width(460.0)
                // Explicit opaque frame so Settings never renders
                // as a translucent overlay (screenshot capture
                // showed it ghosted over the main window).
                .frame(egui::Frame::new()
                    .fill(egui::Color32::from_rgb(0x12, 0x1a, 0x2a))
                    .stroke(egui::Stroke::new(1.0,
                        egui::Color32::from_rgb(0x2a, 0x3a, 0x52)))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(12)))
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Check for updates").clicked() {
                            self.update_status = "Checking…".into();
                            self.spawn_update_check(false);
                        }
                        if ui.button("Reinstall / patch").clicked() {
                            self.update_status = "Checking…".into();
                            self.spawn_update_check(true);
                        }
                        ui.label(&self.update_status);
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Capture screenshots").clicked() {
                            self.show_settings = false;
                            self.screenshot_arm = true;
                            ctx.request_repaint();
                        }
                        ui.label(egui::RichText::new(
                            "Saves main + settings as one tall PNG in Downloads.")
                            .color(MUTED).size(11.0));
                    });
                    ui.add_space(6.0);
                    let mut diag_on = diag::enabled();
                    if ui.checkbox(&mut diag_on, "Diagnostics logging").changed() {
                        diag::set_enabled(diag_on);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Copy log").clicked() {
                            // Newest ~24k chars, whole lines,
                            // redacted: a whole-log copy
                            // truncates at the paste end and
                            // loses the newest lines.
                            let (text, copied, total) = diag::copy_log();
                            let chars = text.chars().count();
                            ctx.copy_text(text);
                            // egui copy_text is fire-and-forget:
                            // no clipboard readback API, so this
                            // logs the dispatch, not a verified
                            // clipboard contents check.
                            diag::log(format!(
                                "log copied to clipboard: newest {copied} of {total} lines, {chars} chars (egui has no clipboard readback; dispatch only)"));
                            self.status = format!(
                                "Log copied (newest {copied} of {total} lines).");
                        }
                        if ui.button("Send log").clicked() {
                            // Opens a prefilled GitHub issue in
                            // the browser; nothing is sent until
                            // the user reviews and submits it.
                            match diag::send_log() {
                                Ok(()) => self.status =
                                    "Opened a prefilled GitHub issue — review the log there, then submit.".into(),
                                Err(e) => self.status = e,
                            }
                        }
                        ui.label(egui::RichText::new(diag::log_path().display().to_string())
                            .color(MUTED).size(11.0));
                    });
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!(
                        "Leveling Reality v{} — standalone album LUFS leveler. No playback, originals untouched.",
                        updater::VERSION)).color(MUTED).size(11.0));
                });
            if let Some(resp) = settings_resp {
                self.settings_rect = Some(resp.response.rect);
                self.screenshot_ppp = ctx.pixels_per_point();
            }
            if !open { self.show_settings = false; }
        }
    }
}

/// Crop a screenshot to a rect given in egui points.
fn crop_image(img: &egui::ColorImage, rect: egui::Rect,
              ppp: f32) -> Option<egui::ColorImage> {
    let x0 = (rect.min.x * ppp).floor().max(0.0) as usize;
    let y0 = (rect.min.y * ppp).floor().max(0.0) as usize;
    let x1 = ((rect.max.x * ppp).ceil() as usize).min(img.size[0]);
    let y1 = ((rect.max.y * ppp).ceil() as usize).min(img.size[1]);
    if x1 <= x0 || y1 <= y0 { return None; }
    let (w, h) = (x1 - x0, y1 - y0);
    let mut pixels = Vec::with_capacity(w * h);
    for y in y0..y1 {
        pixels.extend_from_slice(&img.pixels[y * img.size[0] + x0..y * img.size[0] + x1]);
    }
    Some(egui::ColorImage { size: [w, h],
        source_size: egui::vec2(w as f32, h as f32), pixels })
}

fn concat_images(a: &egui::ColorImage, b: &egui::ColorImage) -> egui::ColorImage {
    let width = a.size[0].max(b.size[0]);
    let sep = 8usize;
    let height = a.size[1] + sep + b.size[1];
    let mut pixels = vec![egui::Color32::from_rgb(0x11, 0x11, 0x18); width * height];
    for (img, y0) in [(a, 0usize), (b, a.size[1] + sep)] {
        let x0 = (width - img.size[0]) / 2;
        for y in 0..img.size[1] {
            let src = &img.pixels[y * img.size[0]..(y + 1) * img.size[0]];
            pixels[(y0 + y) * width + x0..(y0 + y) * width + x0 + img.size[0]]
                .copy_from_slice(src);
        }
    }
    egui::ColorImage {
        size: [width, height],
        source_size: egui::vec2(width as f32, height as f32),
        pixels,
    }
}

fn save_png(img: &egui::ColorImage, path: &PathBuf) -> Result<PathBuf, String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let w = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(w, img.size[0] as u32, img.size[1] as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = img.pixels.iter()
        .flat_map(|p| p.to_array()).collect();
    writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    Ok(path.clone())
}

fn main() -> eframe::Result<()> {
    // Crash hook first, so even a startup panic leaves a
    // report in Downloads.
    diag::init();
    // Self-update helper mode: no GUI, install + relaunch only.
    if updater::run_apply_update_helper_if_requested() {
        return Ok(());
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Leveling Reality")
        .with_inner_size([1020.0, 740.0])
        .with_min_inner_size([860.0, 600.0]);
    #[cfg(target_os = "windows")]
    let icon_bytes: &[u8] = include_bytes!("../assets/icon-windows.png");
    #[cfg(not(target_os = "windows"))]
    let icon_bytes: &[u8] = include_bytes!("../assets/icon.png");
    if let Some(icon) = eframe::icon_data::from_png_bytes(icon_bytes).ok() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        // Wgpu explicit, same as Homestead/Mastering Reality:
        // Glow flashed/stuttered on Windows + NVIDIA.
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native("Leveling Reality", options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

/// Orbitron title font, same registration guard as Mastering
/// Reality (set_fonts binds next pass; using it same-frame panics).
fn register_title_font(ctx: &egui::Context) {
    let id = egui::Id::unique("lr_orbitron_registered_pass");
    if ctx.data(|d| d.get_temp::<u64>(id)).is_some() { return; }
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("orbitron".to_owned(),
        egui::FontData::from_static(
            include_bytes!("../assets/Orbitron.ttf")).into());
    fonts.families.insert(egui::FontFamily::Name("orbitron".into()),
        vec!["orbitron".to_owned()]);
    ctx.set_fonts(fonts);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(id, pass));
}
fn title_font_id(ctx: &egui::Context) -> egui::FontId {
    let registered = ctx.data(|d| d.get_temp::<u64>(
        egui::Id::unique("lr_orbitron_registered_pass")));
    if registered.map(|p| ctx.cumulative_pass_nr() > p).unwrap_or(false) {
        egui::FontId::new(20.0, egui::FontFamily::Name("orbitron".into()))
    } else {
        egui::FontId::proportional(20.0)
    }
}

#[cfg(test)]
mod layout_tests {
    #[test]
    #[test]
    fn eta_math() {
        assert_eq!(super::eta_from_fraction(10.0, 0.0), None);
        assert_eq!(super::eta_from_fraction(10.0, 1.0), None);
        assert!((super::eta_from_fraction(10.0, 0.5).unwrap() - 10.0).abs() < 0.01);
        assert!((super::eta_from_fraction(30.0, 0.75).unwrap() - 10.0).abs() < 0.01);
        assert_eq!(super::fmt_clock(65.0), "1:05");
        assert_eq!(super::fmt_clock(3661.0), "1:01:01");
    }
    #[test]
    fn controls_row_fits_min_and_default_windows() {
        // Inner widths after panel (16*2) + card (14*2) margins.
        for window_w in [860.0f32, 1020.0, 1240.0] {
            let inner = window_w - 32.0 - 28.0;
            assert!(super::CONTROLS_ROW_W <= inner,
                "controls {} > inner {inner} at window {window_w}",
                super::CONTROLS_ROW_W);
        }
    }
}

#[cfg(test)]
mod screenshot_tests {
    use super::*;
    fn img(w: usize, h: usize) -> egui::ColorImage {
        egui::ColorImage { size: [w, h],
            source_size: egui::vec2(w as f32, h as f32),
            pixels: vec![egui::Color32::BLACK; w * h] }
    }
    #[test]
    fn settings_panel_crops_and_stitches_without_duplicating_window() {
        // 1020x740 window, Settings panel ~460x180 at (540,470).
        let frame = img(1020, 740);
        let rect = egui::Rect::from_min_size(
            egui::pos2(540.0, 470.0), egui::vec2(460.0, 180.0));
        let panel = crop_image(&frame, rect, 1.0).unwrap();
        assert_eq!(panel.size, [460, 180]);
        let tall = concat_images(&frame, &panel);
        assert_eq!(tall.size, [1020, 740 + 8 + 180]);
        // Scaled display: rect in points, image in pixels.
        let frame2 = img(2040, 1480);
        let panel2 = crop_image(&frame2, rect, 2.0).unwrap();
        assert_eq!(panel2.size, [920, 360]);
        // Out-of-bounds rect yields None, not a panic.
        assert!(crop_image(&frame,
            egui::Rect::from_min_size(egui::pos2(2000.0, 0.0),
                egui::vec2(10.0, 10.0)), 1.0).is_none());
    }
}
