//! Leveling Reality: standalone album LUFS leveler. No playback,
//! no plugin — drop tracks in, measure, gain, export copies.

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;
use leveling_reality::audio::{self, Mode, Plan, Track};
use leveling_reality::{diag, updater};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

const LUFS_DETENTS: [f32; 6] = [-19.0, -16.0, -15.0, -14.0, -11.0, -9.0];
fn platform_label(t: f32) -> &'static str {
    match t.round() as i32 {
        -19 => "-19 LUFS · Spotify Quiet",
        -16 => "-16 LUFS · Apple Music",
        -15 => "-15 LUFS · Deezer",
        -14 => "-14 LUFS · Spotify / YouTube / Amazon / Tidal",
        -11 => "-11 LUFS · Spotify Loud",
        -9 => "-9 LUFS · CD / club",
        _ => "",
    }
}

enum Msg {
    Measured(Result<Track, String>),
    Exported(Result<Vec<String>, String>),
    UpdateCheck(Result<Option<updater::Release>, String>, bool), // force offer
    Installed(Result<bool, String>),
    Screenshot(Arc<egui::ColorImage>),
}

struct App {
    tracks: Vec<Track>,
    target: f32,
    ceiling: f32,
    mode: Mode,
    status: String,
    busy: usize,
    export_dir: PathBuf,
    show_settings: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    update: Option<updater::Release>,
    update_status: String,
    target_changed_at: f64,
    screenshot_pending: Option<&'static str>, // "main" then "settings"
    screenshot_main: Option<Arc<egui::ColorImage>>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        diag::init();
        diag::log(format!("Leveling Reality {} started", updater::VERSION));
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
        let export_dir = std::fs::read_to_string(diag::export_pref_path()).ok()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| p.is_dir())
            .unwrap_or_else(diag::downloads_dir);
        let mut app = Self {
            tracks: Vec::new(), target: -14.0, ceiling: -1.0,
            mode: Mode::PerTrack, status: "Drop album tracks here, or add them below.".into(),
            busy: 0, export_dir, show_settings: false, tx, rx,
            update: None, update_status: String::new(),
            target_changed_at: -10.0, screenshot_pending: None, screenshot_main: None,
        };
        app.spawn_update_check(false);
        app
    }

    fn spawn_update_check(&self, force: bool) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::UpdateCheck(updater::check_latest(), force));
        });
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            let ext = p.extension().and_then(|e| e.to_str())
                .unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "wav" | "wave" | "aif" | "aiff" | "flac" | "mp3" | "mp2" | "mp1" | "m4a" | "aac" | "mp4" | "ogg" | "oga" | "caf" | "mka" | "mkv") {
                self.status = format!("Skipped {} (not a supported audio file)",
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                continue;
            }
            if self.tracks.iter().any(|t| t.path == p) { continue; }
            self.busy += 1;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let r = audio::measure(&p)
                    .map_err(|e| format!("{}: {e}",
                        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                let _ = tx.send(Msg::Measured(r));
            });
        }
    }

    fn plans(&self) -> Vec<Plan> {
        audio::plan_gains(&self.tracks, self.mode, self.target, self.ceiling)
    }

    fn export(&mut self) {
        if self.tracks.is_empty() { return; }
        let plans = self.plans();
        let tracks = self.tracks.clone();
        let dir = self.export_dir.clone();
        let (target, ceiling, mode) = (self.target, self.ceiling, self.mode);
        self.busy += 1;
        self.status = "Exporting leveled copies…".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Exported(export_all(
                &tracks, &plans, &dir, target, ceiling, mode)));
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Measured(r) => {
                    self.busy = self.busy.saturating_sub(1);
                    match r {
                        Ok(t) => {
                            diag::log(format!("measured {} {:.1} LUFS TP {:.1}",
                                t.name, t.lufs, t.true_peak_db));
                            self.status = format!("{} tracks loaded.", self.tracks.len() + 1);
                            self.tracks.push(t);
                        }
                        Err(e) => { self.status = e.clone(); diag::log(e); }
                    }
                }
                Msg::Exported(r) => {
                    self.busy = self.busy.saturating_sub(1);
                    match r {
                        Ok(lines) => {
                            self.status = lines.join("\n");
                            diag::log(self.status.clone());
                        }
                        Err(e) => { self.status = format!("Export failed: {e}"); diag::log(&self.status); }
                    }
                }
                Msg::UpdateCheck(r, force) => match r {
                    Ok(Some(rel)) => {
                        if force || updater::update_available(&rel) {
                            self.update_status = format!(
                                "Version {} is available.", rel.version);
                            self.update = Some(rel);
                        } else {
                            self.update_status = "You're up to date.".into();
                        }
                    }
                    Ok(None) => self.update_status = "You're up to date.".into(),
                    Err(e) => {
                        self.update_status = format!("Update check failed: {e}");
                        diag::log(&self.update_status);
                    }
                },
                Msg::Screenshot(img) => self.on_screenshot(img, ctx),
                Msg::Installed(r) => match r {
                    Ok(true) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    Ok(false) => self.update_status =
                        "Downloaded. Drag the app into Applications to finish.".into(),
                    Err(e) => { self.update_status = e.clone(); diag::log(e); }
                },
            }
        }
        if self.busy > 0 { ctx.request_repaint_after(std::time::Duration::from_millis(100)); }
    }

    fn on_screenshot(&mut self, img: Arc<egui::ColorImage>, ctx: &egui::Context) {
        match self.screenshot_pending {
            Some("main") => {
                self.screenshot_main = Some(img);
                self.show_settings = true;
                self.screenshot_pending = Some("settings");
                let tx = self.tx.clone();
                ctx.request_repaint();
                // Capture settings on the next frame so it is drawn.
                ctx.request_screenshot(move |image| {
                    let _ = tx.send(Msg::Screenshot(image));
                });
            }
            Some("settings") => {
                self.screenshot_pending = None;
                if let Some(main) = self.screenshot_main.take() {
                    let tall = concat_images(&main, &img);
                    match save_png(&tall, &diag::downloads_dir()
                        .join("leveling-reality-screenshot.png")) {
                        Ok(p) => self.status = format!("Screenshot saved: {}", p.display()),
                        Err(e) => self.status = format!("Screenshot failed: {e}"),
                    }
                }
            }
            _ => {}
        }
    }

    fn install_update(&mut self) {
        if let Some(rel) = self.update.clone() {
            self.update_status = "Downloading update…".into();
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Installed(updater::download_and_install(&rel)));
            });
        }
    }
}

fn fmt_dur(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn export_all(tracks: &[Track], plans: &[Plan], dir: &PathBuf,
              target: f32, ceiling: f32, mode: Mode) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    for (t, p) in tracks.iter().zip(plans) {
        let out = audio::export_leveled(t, p.gain_db, dir)?;
        // Verify: re-measure the exported file.
        let after = audio::measure(&out)?;
        rows.push((t.clone(), *p, after.clone(), out.clone()));
        lines.push(format!("{} → {:.1} LUFS (gain {:+.1} dB{})",
            out.file_name().unwrap_or_default().to_string_lossy(),
            after.lufs, p.gain_db,
            if p.limited { ", ceiling-limited" } else { "" }));
    }
    // Plain-text report next to the exports.
    let report = write_report(&rows, dir, target, ceiling, mode)?;
    lines.push(format!("Report: {}", report.display()));
    lines.insert(0, format!("Exported {} track(s) to {}", rows.len(), dir.display()));
    Ok(lines)
}

fn write_report(rows: &[(Track, Plan, Track, PathBuf)], dir: &PathBuf,
                target: f32, ceiling: f32, mode: Mode) -> Result<PathBuf, String> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut path = dir.join("leveling-report.txt");
    if path.exists() {
        path = dir.join(format!("leveling-report-{secs}.txt"));
    }
    let mode_name = match mode {
        Mode::PerTrack => "every track to target",
        Mode::AlbumAverage => "album average to target (balance kept)",
    };
    let mut s = String::new();
    s.push_str("Output format: WAV (lossless; lossy inputs are not re-encoded).\n");
    s.push_str(&format!("Leveling Reality report\nTarget: {} ({} LUFS)\nCeiling: {:.1} dBTP\nMode: {}\nDate (unix): {}\n\n",
        platform_label(target), target as i32, ceiling, mode_name, secs));
    s.push_str(&format!("{:<40} {:>6} {:>9} {:>9} {:>9} {:>9} {:>8}  {}\n",
        "Track", "Length", "LUFS bef", "LUFS aft", "TP bef", "TP aft", "Gain", "Notes"));
    for (t, p, after, _) in rows {
        s.push_str(&format!("{:<40} {:>6} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>+8.1}  {}\n",
            truncate(&t.name, 40), fmt_dur(t.duration_secs),
            t.lufs, after.lufs, t.true_peak_db, after.true_peak_db, p.gain_db,
            if p.silent { "silent, untouched" }
            else if p.limited { "ceiling-clamped" } else { "" }));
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

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() }
    else { s.chars().take(n - 1).collect::<String>() + "…" }
}

/// Knob like Mastering Reality's: drag vertically, arc + pointer.
fn knob(ui: &mut egui::Ui, label: &str, value: &mut f32,
        min: f32, max: f32, fmt: &dyn Fn(f32) -> String) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(76.0, 76.0), egui::Sense::drag());
        if resp.dragged() {
            let dv = -resp.drag_delta().y * (max - min) / 220.0;
            let nv = (*value + dv).clamp(min, max);
            if (nv - *value).abs() > 0.0001 { *value = nv; changed = true; }
        }
        let c = rect.center();
        let r = 30.0;
        let p = ui.painter();
        p.circle_filled(c, r, egui::Color32::from_rgb(0x1a, 0x22, 0x30));
        p.circle_stroke(c, r, egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2d, 0xc8, 0xdc)));
        let frac = (*value - min) / (max - min);
        let ang = std::f32::consts::PI * 0.75 + frac * std::f32::consts::PI * 1.5;
        let tip = c + egui::vec2(ang.cos(), ang.sin()) * (r - 6.0);
        p.line_segment([c, tip], egui::Stroke::new(3.0, egui::Color32::WHITE));
        ui.label(egui::RichText::new(label).strong());
        ui.label(fmt(*value));
    });
    changed
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);

        // Drag and drop
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter()
            .map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() { self.add_paths(dropped); }

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("LEVELING REALITY").font(title_font_id(&ctx)));
                ui.label(format!("v{}", updater::VERSION));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.show_settings = !self.show_settings;
                    }
                });
            });
            if self.update.is_some() {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(0x2d, 0xc8, 0xdc),
                        &self.update_status);
                    if ui.button("Update now").clicked() { self.install_update(); }
                    if ui.button("Dismiss").clicked() { self.update = None; }
                });
            }

            // Controls row, like the Mastering Reality loudness section
            ui.horizontal(|ui| {
                let mut t = self.target;
                if knob(ui, "Target", &mut t, -24.0, -6.0,
                        &|v| format!("{} LUFS", v.round() as i32)) {
                    // Snap to platform detents, same as Mastering Reality.
                    let snapped = *LUFS_DETENTS.iter()
                        .min_by(|a, b| (t - **a).abs()
                            .partial_cmp(&(t - **b).abs())
                            .unwrap_or(std::cmp::Ordering::Equal))
                        .unwrap_or(&-14.0);
                    if (snapped - self.target).abs() > 0.01 {
                        self.target = snapped;
                        self.target_changed_at = ctx.input(|i| i.time);
                    }
                }
                // Output gain readout: album-average offset, or spread note
                ui.vertical(|ui| {
                    ui.add_space(18.0);
                    let plans = self.plans();
                    let readout = if plans.is_empty() {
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
                    ui.label(egui::RichText::new(readout).size(20.0).strong());
                    ui.label("Output gain");
                });
                let mut c = self.ceiling;
                if knob(ui, "Ceiling", &mut c, -6.0, 0.0,
                        &|v| format!("{v:.1} dB")) {
                    self.ceiling = (c * 10.0).round() / 10.0;
                }
                ui.vertical(|ui| {
                    ui.label("Mode");
                    ui.radio_value(&mut self.mode, Mode::PerTrack,
                        "Every track to target");
                    ui.radio_value(&mut self.mode, Mode::AlbumAverage,
                        "Album average to target (keep balance)");
                    if let Some(avg) = audio::album_average_lufs(&self.tracks) {
                        ui.label(format!("Album average now: {avg:.1} LUFS"));
                    }
                });
            });
            // Platform fade label, same timing as Mastering Reality
            let age = ctx.input(|i| i.time) - self.target_changed_at;
            if age < 2.5 {
                let alpha = (1.0 - (age / 2.5) as f32).clamp(0.0, 1.0);
                ui.label(egui::RichText::new(platform_label(self.target))
                    .color(egui::Color32::from_rgb(0x9f, 0xb8, 0xcc)
                        .gamma_multiply(alpha)));
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            } else {
                ui.label(platform_label(self.target));
            }

            ui.horizontal(|ui| {
                if ui.button("Add tracks…").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Audio", &["wav", "wave", "aif", "aiff", "flac", "mp3", "mp2", "m4a", "aac", "mp4", "ogg", "oga", "caf", "mka"])
                        .pick_files() {
                        self.add_paths(files);
                    }
                }
                if ui.button("Clear").clicked() {
                    self.tracks.clear();
                    self.status = "Cleared.".into();
                }
                if ui.button("Reset").clicked() {
                    self.target = -14.0;
                    self.ceiling = -1.0;
                    self.mode = Mode::PerTrack;
                    self.target_changed_at = ctx.input(|i| i.time);
                }
            });

            // Track table
            let plans = self.plans();
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                egui::Grid::new("tracks").striped(true)
                    .min_col_width(70.0).show(ui, |ui| {
                    for h in ["Track", "Length", "LUFS", "True peak",
                              "Gain", "LUFS after", "Mono corr", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    let mut remove: Option<usize> = None;
                    for (i, (t, p)) in self.tracks.iter().zip(&plans).enumerate() {
                        ui.label(truncate(&t.name, 42));
                        ui.label(fmt_dur(t.duration_secs));
                        ui.label(if t.lufs <= -69.0 { "silent".into() }
                                 else { format!("{:.1}", t.lufs) });
                        ui.label(format!("{:.1} dBTP", t.true_peak_db));
                        ui.label(format!("{:+.1} dB", p.gain_db));
                        ui.label(if p.silent { "—".into() }
                                 else { format!("{:.1}", t.lufs + p.gain_db) });
                        ui.label(format!("{:+.2}", t.mono_corr));
                        ui.horizontal(|ui| {
                            if p.limited {
                                ui.colored_label(egui::Color32::from_rgb(0xf0, 0xb4, 0x29),
                                    "ceiling-limited");
                            }
                            if ui.small_button("✕").clicked() { remove = Some(i); }
                        });
                        ui.end_row();
                    }
                    if let Some(i) = remove { self.tracks.remove(i); }
                });
                if self.tracks.is_empty() {
                    ui.label("No tracks yet. Drop audio files anywhere in this window (WAV, AIFF, FLAC, MP3, M4A/AAC, OGG/Vorbis and more).");
                }
            });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Export to:");
                ui.label(self.export_dir.display().to_string());
                if ui.button("Choose folder…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new()
                        .set_directory(&self.export_dir).pick_folder() {
                        self.export_dir = dir;
                        let _ = std::fs::create_dir_all(diag::app_dir());
                        let _ = std::fs::write(diag::export_pref_path(),
                            self.export_dir.to_string_lossy().as_bytes());
                    }
                }
                if self.export_dir != diag::downloads_dir()
                    && ui.button("Use Downloads").clicked() {
                    self.export_dir = diag::downloads_dir();
                    let _ = std::fs::write(diag::export_pref_path(),
                        self.export_dir.to_string_lossy().as_bytes());
                }
            });
            ui.horizontal(|ui| {
                let can = !self.tracks.is_empty() && self.busy == 0;
                if ui.add_enabled(can, egui::Button::new("Export leveled copies"))
                    .clicked() {
                    self.export();
                }
                if self.busy > 0 { ui.spinner(); ui.label("Working…"); }
            });
            ui.label("Originals are never touched. Exports are WAV at the source sample rate/bit depth (FLAC lossless, MP3 not re-encoded). A leveling-report.txt is written with the exports.");
            ui.label(&self.status);

            if self.show_settings {
                ui.separator();
                ui.heading("Settings");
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
                ui.horizontal(|ui| {
                    if ui.button("Capture screenshots").clicked() {
                        self.screenshot_pending = Some("main");
                        let tx = self.tx.clone();
                        ctx.request_screenshot(move |image| {
                            let _ = tx.send(Msg::Screenshot(image));
                        });
                    }
                    ui.label("Saves main + settings as one tall PNG in Downloads.");
                });
                let mut diag_on = diag::enabled();
                if ui.checkbox(&mut diag_on, "Diagnostics logging").changed() {
                    diag::set_enabled(diag_on);
                }
                ui.horizontal(|ui| {
                    if ui.button("Copy log").clicked() {
                        ctx.copy_text(diag::read_log());
                        self.status = "Log copied.".into();
                    }
                    ui.label(diag::log_path().display().to_string());
                });
                ui.label(format!("Leveling Reality v{} — standalone album LUFS leveler. No playback, originals untouched.", updater::VERSION));
            }
        });
    }
}

fn concat_images(a: &egui::ColorImage, b: &egui::ColorImage) -> egui::ColorImage {
    let width = a.size[0].max(b.size[0]);
    let sep = 8usize;
    let height = a.size[1] + sep + b.size[1];
    let mut pixels = vec![egui::Color32::from_rgb(0x11, 0x11, 0x18); width * height];
    for (img, y0) in [(a, 0usize), (b, a.size[1] + sep)] {
        for y in 0..img.size[1] {
            let src = &img.pixels[y * img.size[0]..(y + 1) * img.size[0]];
            pixels[(y0 + y) * width..(y0 + y) * width + img.size[0]]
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
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Leveling Reality")
        .with_inner_size([980.0, 720.0])
        .with_min_inner_size([760.0, 560.0]);
    if let Some(icon) = eframe::icon_data::from_png_bytes(
        include_bytes!("../assets/icon.png")).ok() {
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
    let id = egui::Id::new("lr_orbitron_registered_pass");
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
        egui::Id::new("lr_orbitron_registered_pass")));
    if registered.map(|p| ctx.cumulative_pass_nr() > p).unwrap_or(false) {
        egui::FontId::new(20.0, egui::FontFamily::Name("orbitron".into()))
    } else {
        egui::FontId::proportional(20.0)
    }
}
