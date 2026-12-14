use crate::config::Config;
use crate::ffmpeg::{self, FfmpegProcess, ProgressStats, RunMode};
use crate::hotkeys::{HotkeyEvent, HotkeyListener};
use crate::replay;
use crate::telemetry::{TelemetryMonitor, TelemetrySnapshot};
use crate::tray::{self, CueKind, TrayEvent, TrayHandle};
use crate::windows_enum::{self, WindowEntry};
use chrono::{DateTime, Local};
use eframe::egui;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Recorder,
    Library,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveKind {
    Idle,
    Recording,
    Replay,
    Streaming,
}

#[derive(Debug, Clone)]
struct MediaFile {
    path: PathBuf,
    name: String,
    kind: &'static str,
    size_mb: f64,
    modified: SystemTime,
}

pub fn run_gui(config_path: PathBuf, force_minimized: bool) -> Result<(), String> {
    let cfg = Config::load(&config_path)?;
    let minimized = force_minimized || cfg.output.start_minimized;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 620.0])
            .with_min_inner_size([580.0, 480.0])
            .with_visible(!minimized),
        ..Default::default()
    };

    eframe::run_native(
        "rec — AMD RX 9070 XT Recorder",
        options,
        Box::new(move |cc| Ok(Box::new(RecApp::new(config_path, cfg, cc.egui_ctx.clone())))),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

struct RecApp {
    config_path: PathBuf,
    cfg: Config,
    tab: Tab,
    kind: ActiveKind,
    proc: Option<FfmpegProcess>,
    active_output: Option<PathBuf>,
    hotkeys: Option<HotkeyListener>,
    active_hotkeys: (String, String, String),
    wakeup: Arc<dyn Fn() + Send + Sync>,
    tray: Option<TrayHandle>,
    force_exit: bool,
    telemetry: TelemetryMonitor,
    last_telemetry: TelemetrySnapshot,
    last_stats: ProgressStats,
    last_sample: Instant,
    logs: VecDeque<String>,
    status_banner: String,
    audio_devices: Vec<String>,
    open_windows: Vec<WindowEntry>,
    media_files: Vec<MediaFile>,
    compress_rx: Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
    pending_clip_at: Option<Instant>,
}

impl RecApp {
    fn new(config_path: PathBuf, cfg: Config, ctx: egui::Context) -> Self {
        let wakeup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        let hotkeys = HotkeyListener::start_with_wakeup(
            &cfg.hotkeys.start_stop,
            &cfg.hotkeys.save_clip,
            &cfg.hotkeys.screenshot,
            Some(Arc::clone(&wakeup)),
        )
        .ok();
        let active_hotkeys = (
            cfg.hotkeys.start_stop.clone(),
            cfg.hotkeys.save_clip.clone(),
            cfg.hotkeys.screenshot.clone(),
        );
        let tray = TrayHandle::start_with_wakeup(Some(Arc::clone(&wakeup))).ok();
        let mut logs = VecDeque::with_capacity(40);
        if hotkeys.is_some() {
            logs.push_back(format!(
                "Hotkeys active: {} (record), {} (clip), {} (shot)",
                cfg.hotkeys.start_stop, cfg.hotkeys.save_clip, cfg.hotkeys.screenshot
            ));
        } else {
            logs.push_back("Note: global hotkeys unavailable (already registered?)".into());
        }
        let audio_devices = ffmpeg::list_dshow_audio_devices();
        let open_windows = windows_enum::list_visible_windows();
        let mut app = Self {
            config_path,
            cfg,
            tab: Tab::Recorder,
            kind: ActiveKind::Idle,
            proc: None,
            active_output: None,
            hotkeys,
            active_hotkeys,
            wakeup,
            tray,
            force_exit: false,
            telemetry: TelemetryMonitor::new(),
            last_telemetry: TelemetrySnapshot::default(),
            last_stats: ProgressStats::default(),
            last_sample: Instant::now()
                .checked_sub(Duration::from_secs(2))
                .unwrap_or_else(Instant::now),
            logs,
            status_banner: String::new(),
            audio_devices,
            open_windows,
            media_files: Vec::new(),
            compress_rx: None,
            pending_clip_at: None,
        };
        app.refresh_library();
        app
    }

    fn reload_hotkeys_if_changed(&mut self) {
        let desired = (
            self.cfg.hotkeys.start_stop.clone(),
            self.cfg.hotkeys.save_clip.clone(),
            self.cfg.hotkeys.screenshot.clone(),
        );
        if desired == self.active_hotkeys && self.hotkeys.is_some() {
            return;
        }
        // Drop old listener first so Win32 hotkeys are unregistered before re-registering.
        self.hotkeys = None;
        match HotkeyListener::start_with_wakeup(
            &desired.0,
            &desired.1,
            &desired.2,
            Some(Arc::clone(&self.wakeup)),
        ) {
            Ok(hk) => {
                self.hotkeys = Some(hk);
                self.active_hotkeys = desired;
                self.log("Updated global hotkeys");
            }
            Err(e) => {
                self.log(format!("Hotkey registration failed: {e}"));
                self.status_banner = format!("Hotkey error: {e}");
            }
        }
    }

    fn log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= 40 {
            self.logs.pop_front();
        }
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push_back(format!("[{ts}] {}", msg.into()));
    }

    fn refresh_library(&mut self) {
        let mut files = Vec::new();
        collect_media_dir(Path::new(&self.cfg.output.record_dir), "Recording", &mut files);
        collect_media_dir(Path::new(&self.cfg.output.clip_dir), "Clip", &mut files);
        files.sort_by(|a, b| b.modified.cmp(&a.modified));
        self.media_files = files;
    }

    fn start_record(&mut self) {
        if self.proc.is_some() {
            return;
        }
        let dir = Path::new(&self.cfg.output.record_dir);
        if let Err(e) = fs::create_dir_all(dir) {
            self.log(format!("Error creating {}: {e}", dir.display()));
            return;
        }
        let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let mut out = dir.join(format!("{stamp}.mkv"));
        let mut suffix = 1u32;
        while out.exists() {
            out = dir.join(format!("{stamp}_{suffix}.mkv"));
            suffix += 1;
        }
        match FfmpegProcess::spawn(
            &self.cfg,
            RunMode::Record {
                output_path: out.clone(),
            },
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                if let Some(t) = &self.tray {
                    t.show_toast(self.cfg.output.visual_toast, "rec", "Recording started");
                }
                self.log(format!("Recording -> {}", out.display()));
                self.active_output = Some(out);
                self.proc = Some(p);
                self.kind = ActiveKind::Recording;
            }
            Err(e) => self.log(format!("Failed to start ffmpeg: {e}")),
        }
    }

    fn start_replay(&mut self) {
        if self.proc.is_some() {
            return;
        }
        let replay_dir = PathBuf::from(&self.cfg.output.replay_dir);
        if let Err(e) = fs::create_dir_all(&replay_dir) {
            self.log(format!("Error creating {}: {e}", replay_dir.display()));
            return;
        }
        replay::clear_segments(&replay_dir);
        let wrap = replay::compute_wrap_count(
            self.cfg.output.replay_buffer_seconds,
            self.cfg.output.replay_segment_seconds,
        );
        let mode = RunMode::Replay {
            segment_pattern: replay_dir.join("seg%03d.mkv"),
            segment_seconds: self.cfg.output.replay_segment_seconds,
            wrap_count: wrap,
        };
        match FfmpegProcess::spawn(&self.cfg, mode) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!(
                    "Replay buffer started ({}s rolling)",
                    self.cfg.output.replay_buffer_seconds
                ));
                self.active_output = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Replay;
            }
            Err(e) => self.log(format!("Failed to start replay buffer: {e}")),
        }
    }

    fn start_stream(&mut self) {
        if self.proc.is_some() {
            return;
        }
        if self.cfg.stream.key.trim().is_empty() {
            self.log("Stream key is empty — set it in Settings");
            return;
        }
        let target = format!(
            "{}/{}",
            self.cfg.stream.rtmp_url.trim_end_matches('/'),
            self.cfg.stream.key.trim()
        );
        match FfmpegProcess::spawn(&self.cfg, RunMode::Stream { rtmp_target: target }) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!("Streaming -> {}", self.cfg.stream.rtmp_url));
                self.active_output = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Streaming;
            }
            Err(e) => self.log(format!("Failed to start stream: {e}")),
        }
    }

    fn stop_active(&mut self) {
        if let Some(mut p) = self.proc.take() {
            let _ = p.stop(Duration::from_secs(5));
            tray::play_cue(self.cfg.output.audio_cues, CueKind::Stop);
            if let Some(t) = &self.tray {
                t.show_toast(self.cfg.output.visual_toast, "rec", "Stopped");
            }
            if let Some(out) = self.active_output.take() {
                self.log(format!("Saved {}", out.display()));
            } else {
                self.log("Stopped");
            }
            let pruned = replay::enforce_storage_cap(
                Path::new(&self.cfg.output.record_dir),
                Path::new(&self.cfg.output.clip_dir),
                self.cfg.output.max_storage_gb,
            );
            if pruned > 0 {
                self.log(format!("Pruned {pruned} old file(s) for storage cap"));
            }
            self.refresh_library();
        }
        self.kind = ActiveKind::Idle;
        self.last_stats = ProgressStats::default();
    }

    fn queue_clip(&mut self) {
        let delay = self.cfg.output.post_clip_seconds;
        if delay == 0 {
            self.save_clip();
        } else {
            self.pending_clip_at = Some(Instant::now() + Duration::from_secs(delay as u64));
            self.log(format!("Clip queued — capturing {delay}s more..."));
        }
    }

    fn save_clip(&mut self) {
        let replay_dir = PathBuf::from(&self.cfg.output.replay_dir);
        let clip_dir = PathBuf::from(&self.cfg.output.clip_dir);
        let result = match self.kind {
            ActiveKind::Recording => match &self.active_output {
                Some(active_path) => replay::save_clip_from_recording(
                    active_path,
                    &clip_dir,
                    self.cfg.output.replay_buffer_seconds,
                ),
                None => Err("no active recording file".into()),
            },
            ActiveKind::Replay => replay::save_clip(
                &replay_dir,
                &clip_dir,
                self.cfg.output.replay_buffer_seconds,
                self.cfg.output.replay_segment_seconds,
            ),
            _ => Err("not recording or replaying".into()),
        };
        match result {
            Ok(path) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                if let Some(t) = &self.tray {
                    t.show_toast(
                        self.cfg.output.visual_toast,
                        "rec",
                        &format!("Clip saved: {}", path.file_name().and_then(|n| n.to_str()).unwrap_or("")),
                    );
                }
                self.log(format!("Saved clip -> {}", path.display()));
                let pruned = replay::enforce_storage_cap(
                    Path::new(&self.cfg.output.record_dir),
                    &clip_dir,
                    self.cfg.output.max_storage_gb,
                );
                if pruned > 0 {
                    self.log(format!("Pruned {pruned} old file(s) for storage cap"));
                }
                self.refresh_library();
            }
            Err(e) => self.log(format!("Clip save failed: {e}")),
        }
    }

    fn take_screenshot(&mut self) {
        match ffmpeg::take_screenshot(&self.cfg, None) {
            Ok(path) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                if let Some(t) = &self.tray {
                    t.show_toast(
                        self.cfg.output.visual_toast,
                        "rec",
                        &format!(
                            "Screenshot: {}",
                            path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                        ),
                    );
                }
                self.log(format!("Saved screenshot -> {}", path.display()));
            }
            Err(e) => self.log(format!("Screenshot failed: {e}")),
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(p) = self.proc.as_mut() {
            match p.try_wait() {
                Ok(Some(status)) => {
                    let tail = p.stderr_tail();
                    self.proc = None;
                    self.kind = ActiveKind::Idle;
                    self.active_output = None;
                    self.last_stats = ProgressStats::default();
                    if status.success() {
                        self.log("FFmpeg finished cleanly");
                    } else {
                        self.log(format!("FFmpeg exited ({status})"));
                        for line in tail.into_iter().rev().take(3).rev() {
                            self.log(format!("  {line}"));
                        }
                    }
                    self.refresh_library();
                }
                Ok(None) => {
                    self.last_stats = p.stats();
                }
                Err(e) => {
                    self.log(format!("Process poll error: {e}"));
                }
            }
        }

        let events: Vec<HotkeyEvent> = self
            .hotkeys
            .as_ref()
            .map(|hk| hk.rx.try_iter().collect())
            .unwrap_or_default();
        for ev in events {
            match ev {
                HotkeyEvent::StartStop => {
                    if self.kind == ActiveKind::Idle {
                        self.start_record();
                    } else {
                        self.stop_active();
                    }
                }
                HotkeyEvent::SaveClip => {
                    if matches!(self.kind, ActiveKind::Replay | ActiveKind::Recording) {
                        self.queue_clip();
                    }
                }
                HotkeyEvent::Screenshot => {
                    self.take_screenshot();
                }
            }
        }

        let tray_events: Vec<TrayEvent> = self
            .tray
            .as_ref()
            .map(|t| t.rx.try_iter().collect())
            .unwrap_or_default();
        for ev in tray_events {
            match ev {
                TrayEvent::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Exit => {
                    self.stop_active();
                    self.force_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        if let Some(deadline) = self.pending_clip_at {
            if Instant::now() >= deadline {
                self.pending_clip_at = None;
                self.save_clip();
            }
        }

        if let Some(rx) = &self.compress_rx {
            if let Ok(res) = rx.try_recv() {
                self.compress_rx = None;
                match res {
                    Ok(path) => {
                        self.log(format!("Compressed -> {}", path.display()));
                        self.refresh_library();
                    }
                    Err(e) => self.log(format!("Compress failed: {e}")),
                }
            }
        }

        if self.last_sample.elapsed() >= Duration::from_millis(500) {
            let pid = self.proc.as_ref().map(|p| p.pid());
            self.last_telemetry = self.telemetry.sample(pid);
            self.last_sample = Instant::now();
        }
    }
}

impl eframe::App for RecApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && !self.force_exit && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        self.poll_background(&ctx);
        ctx.request_repaint_after(Duration::from_millis(250));

        egui::Panel::top("top_tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("rec");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Recorder, "Recorder");
                if ui.selectable_value(&mut self.tab, Tab::Library, "Recordings & Clips").clicked() {
                    self.refresh_library();
                }
                ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, color) = match self.kind {
                        ActiveKind::Idle => ("IDLE", egui::Color32::GRAY),
                        ActiveKind::Recording => ("RECORDING", egui::Color32::RED),
                        ActiveKind::Replay => ("REPLAY BUFFER", egui::Color32::from_rgb(0, 170, 255)),
                        ActiveKind::Streaming => ("STREAMING", egui::Color32::from_rgb(160, 90, 255)),
                    };
                    ui.colored_label(color, egui::RichText::new(label).strong());
                });
            });
        });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Recorder => self.draw_recorder_tab(ui),
            Tab::Library => self.draw_library_tab(ui),
            Tab::Settings => self.draw_settings_tab(ui),
        });
    }
}

impl RecApp {
    fn draw_recorder_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let idle = self.kind == ActiveKind::Idle;
            if self.kind == ActiveKind::Recording {
                if ui.button("Stop Recording").clicked() {
                    self.stop_active();
                }
                if ui.button("Save Clip").clicked() {
                    self.queue_clip();
                }
            } else if ui.add_enabled(idle, egui::Button::new("Start Record")).clicked() {
                self.start_record();
            }

            if self.kind == ActiveKind::Replay {
                if ui.button("Stop Replay").clicked() {
                    self.stop_active();
                }
                if ui.button("Save Clip").clicked() {
                    self.queue_clip();
                }
            } else if ui.add_enabled(idle, egui::Button::new("Start Replay")).clicked() {
                self.start_replay();
            }

            if self.kind == ActiveKind::Streaming {
                if ui.button("Stop Stream").clicked() {
                    self.stop_active();
                }
            } else if ui.add_enabled(idle, egui::Button::new("Start Stream")).clicked() {
                self.start_stream();
            }

            if ui.button("Screenshot").clicked() {
                self.take_screenshot();
            }

            if self.tray.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Minimize to Tray").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                });
            }
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.label(egui::RichText::new("Live Telemetry").strong());
            egui::Grid::new("telemetry_grid")
                .num_columns(4)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    let secs = self.last_stats.out_time_ms / 1000;
                    ui.label("Elapsed:");
                    ui.monospace(format!("{:02}:{:02}", secs / 60, secs % 60));
                    ui.label("System CPU:");
                    ui.monospace(format!("{:>5.1}%", self.last_telemetry.sys_cpu_pct));
                    ui.end_row();

                    ui.label("Encode FPS:");
                    ui.monospace(format!("{:>5.1} fps", self.last_stats.fps));
                    ui.label("System RAM:");
                    ui.monospace(format!(
                        "{:.1} / {:.1} GB",
                        self.last_telemetry.sys_mem_used_gb, self.last_telemetry.sys_mem_total_gb
                    ));
                    ui.end_row();

                    ui.label("Bitrate:");
                    ui.monospace(format!("{:>5.1} Mbps", self.last_stats.bitrate_kbps / 1000.0));
                    ui.label("GPU 3D / VCN:");
                    ui.monospace(format!(
                        "{:>4.1}% / {:>4.1}%",
                        self.last_telemetry.gpu_3d_pct, self.last_telemetry.gpu_vcn_pct
                    ));
                    ui.end_row();

                    ui.label("Output Size:");
                    ui.monospace(format!(
                        "{:>6.1} MB",
                        self.last_stats.total_bytes as f64 / (1024.0 * 1024.0)
                    ));
                    ui.label("VRAM (Dedicated):");
                    ui.monospace(format!("{:.2} GB", self.last_telemetry.gpu_vram_gb));
                    ui.end_row();

                    ui.label("FFmpeg CPU / RAM:");
                    ui.monospace(format!(
                        "{:.1}% / {:.0} MB",
                        self.last_telemetry.ffmpeg_cpu_pct, self.last_telemetry.ffmpeg_mem_mb
                    ));
                    ui.label("rec CPU / RAM:");
                    ui.monospace(format!(
                        "{:.1}% / {:.0} MB",
                        self.last_telemetry.rec_cpu_pct, self.last_telemetry.rec_mem_mb
                    ));
                    ui.end_row();
                });
        });

        ui.add_space(8.0);
        ui.label(egui::RichText::new("Activity Log").strong());
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.logs {
                    ui.monospace(line);
                }
            });
    }

    fn draw_library_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.refresh_library();
            }
            if ui.button("Open Recordings Folder").clicked() {
                open_in_shell(Path::new(&self.cfg.output.record_dir));
            }
            if ui.button("Open Clips Folder").clicked() {
                open_in_shell(Path::new(&self.cfg.output.clip_dir));
            }
        });
        ui.separator();

        if self.media_files.is_empty() {
            ui.label("No recordings or clips yet.");
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("library_grid")
                .striped(true)
                .num_columns(5)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.strong("Type");
                    ui.strong("File");
                    ui.strong("Size");
                    ui.strong("Modified");
                    ui.strong("Action");
                    ui.end_row();

                    for item in self.media_files.clone() {
                        ui.label(item.kind);
                        ui.monospace(&item.name);
                        ui.monospace(format!("{:.1} MB", item.size_mb));
                        let dt: DateTime<Local> = item.modified.into();
                        ui.monospace(dt.format("%Y-%m-%d %H:%M").to_string());
                        ui.horizontal(|ui| {
                            if ui.button("Play").clicked() {
                                open_in_shell(&item.path);
                            }
                            let busy = self.compress_rx.is_some();
                            for mb in [10.0_f64, 25.0_f64] {
                                if ui
                                    .add_enabled(!busy, egui::Button::new(format!("{} MB", mb as u32)))
                                    .clicked()
                                {
                                    let path = item.path.clone();
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    self.compress_rx = Some(rx);
                                    self.log(format!(
                                        "Compressing {} to {} MB...",
                                        item.name, mb as u32
                                    ));
                                    std::thread::spawn(move || {
                                        let _ = tx.send(crate::compress::compress_to_target_mb(
                                            &path, mb,
                                        ));
                                    });
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
        });
    }

    fn draw_settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Save to rec.toml").clicked() {
                match self.cfg.save(&self.config_path) {
                    Ok(()) => {
                        self.status_banner = format!("Saved {}", self.config_path.display());
                        self.log(self.status_banner.clone());
                        self.reload_hotkeys_if_changed();
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
            }
            if ui.button("Reload").clicked() {
                match Config::load(&self.config_path) {
                    Ok(c) => {
                        self.cfg = c;
                        self.status_banner = "Reloaded config".into();
                        self.reload_hotkeys_if_changed();
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
            }
            if ui.button("Copy FFmpeg Command").clicked() {
                let cmd = ffmpeg::format_command_preview(&self.cfg);
                ui.ctx().copy_text(cmd);
                self.status_banner = "Copied FFmpeg command to clipboard".into();
            }
            if !self.status_banner.is_empty() {
                ui.label(&self.status_banner);
            }
        });
        ui.separator();

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.collapsing("Capture", |ui| {
                egui::Grid::new("cap_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Mode:");
                    egui::ComboBox::from_id_salt("cap_mode")
                        .selected_text(&self.cfg.capture.mode)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.cfg.capture.mode, "desktop".into(), "desktop");
                            ui.selectable_value(&mut self.cfg.capture.mode, "window".into(), "window");
                        });
                    ui.end_row();

                    ui.label("Monitor index:");
                    ui.add(egui::DragValue::new(&mut self.cfg.capture.monitor_index).range(0..=8));
                    ui.end_row();

                    ui.label("Framerate:");
                    ui.add(egui::DragValue::new(&mut self.cfg.capture.framerate).range(15..=240));
                    ui.end_row();

                    ui.label("Pick open window:");
                    ui.horizontal(|ui| {
                        let preview = if self.cfg.capture.window_exe.is_empty() {
                            "(select window)".to_string()
                        } else {
                            self.cfg.capture.window_exe.clone()
                        };
                        egui::ComboBox::from_id_salt("win_picker")
                            .selected_text(preview)
                            .show_ui(ui, |ui| {
                                for w in &self.open_windows {
                                    let label = format!("{} — {}", w.exe, truncate(&w.title, 36));
                                    let regex = w.exe_regex();
                                    if ui
                                        .selectable_label(self.cfg.capture.window_exe == regex, label)
                                        .clicked()
                                    {
                                        self.cfg.capture.window_exe = regex;
                                        self.cfg.capture.mode = "window".into();
                                    }
                                }
                            });
                        if ui.button("Refresh").clicked() {
                            self.open_windows = windows_enum::list_visible_windows();
                        }
                    });
                    ui.end_row();

                    ui.label("Window exe regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_exe);
                    ui.end_row();

                    ui.label("Window title regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_title);
                    ui.end_row();

                    ui.label("Capture cursor:");
                    ui.checkbox(&mut self.cfg.capture.capture_cursor, "");
                    ui.end_row();

                    ui.label("HDR -> SDR tonemap:");
                    ui.checkbox(&mut self.cfg.capture.hdr_tonemap, "");
                    ui.end_row();
                });
            });

            ui.collapsing("Video Encoder (AMF)", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Presets:");
                    if ui.button("High Quality AV1").clicked() {
                        self.cfg.apply_preset("high_quality");
                    }
                    if ui.button("Balanced AV1").clicked() {
                        self.cfg.apply_preset("balanced");
                    }
                    if ui.button("Compact VBR").clicked() {
                        self.cfg.apply_preset("compact");
                    }
                    if ui.button("Stream H.264").clicked() {
                        self.cfg.apply_preset("stream");
                    }
                });
                ui.separator();
                egui::Grid::new("vid_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Codec:");
                    egui::ComboBox::from_id_salt("vid_codec")
                        .selected_text(&self.cfg.video.codec)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.cfg.video.codec, "av1_amf".into(), "av1_amf");
                            ui.selectable_value(&mut self.cfg.video.codec, "hevc_amf".into(), "hevc_amf");
                            ui.selectable_value(&mut self.cfg.video.codec, "h264_amf".into(), "h264_amf");
                        });
                    ui.end_row();

                    ui.label("Rate control:");
                    egui::ComboBox::from_id_salt("vid_rc")
                        .selected_text(&self.cfg.video.rate_control)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.cfg.video.rate_control, "cqp".into(), "cqp");
                            ui.selectable_value(&mut self.cfg.video.rate_control, "vbr_peak".into(), "vbr_peak");
                            ui.selectable_value(&mut self.cfg.video.rate_control, "cbr".into(), "cbr");
                        });
                    ui.end_row();

                    let qp_max = if self.cfg.video.codec == "av1_amf" {
                        255
                    } else {
                        51
                    };
                    ui.label("QP (I / P / B):");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_i).range(0..=qp_max));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_p).range(0..=qp_max));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_b).range(0..=qp_max));
                    });
                    ui.end_row();

                    ui.label("Bitrate / Max:");
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.cfg.video.bitrate);
                        ui.text_edit_singleline(&mut self.cfg.video.max_bitrate);
                    });
                    ui.end_row();

                    ui.label("GOP / B-frames:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.video.gop).range(1..=3600));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.b_frames).range(0..=3));
                    });
                    ui.end_row();

                    ui.label("High motion boost:");
                    ui.checkbox(&mut self.cfg.video.high_motion_boost, "");
                    ui.end_row();

                    ui.label("Est. size:");
                    if self.cfg.video.rate_control.eq_ignore_ascii_case("cqp") {
                        ui.label("Varies by scene (CQP)");
                    } else if let Some(v_mbps) = parse_bitrate_mbps(&self.cfg.video.bitrate) {
                        let a_mbps = if self.cfg.audio.enabled {
                            parse_bitrate_mbps(&self.cfg.audio.bitrate).unwrap_or(0.192)
                        } else {
                            0.0
                        };
                        let mb_per_min = (v_mbps + a_mbps) * 60.0 / 8.0;
                        let gb_per_hr = mb_per_min * 60.0 / 1024.0;
                        ui.monospace(format!("~{mb_per_min:.1} MB/min (~{gb_per_hr:.2} GB/hr)"));
                    } else {
                        ui.label("Invalid bitrate");
                    }
                    ui.end_row();
                });
            });

            ui.collapsing("Audio (WASAPI + Mic)", |ui| {
                egui::Grid::new("aud_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Enable audio:");
                    ui.checkbox(&mut self.cfg.audio.enabled, "");
                    ui.end_row();

                    ui.label("Desktop loopback (WASAPI):");
                    ui.checkbox(&mut self.cfg.audio.desktop_loopback, "");
                    ui.end_row();

                    ui.label("Separate MKV tracks:");
                    ui.checkbox(&mut self.cfg.audio.separate_tracks, "");
                    ui.end_row();

                    ui.label("Mic dshow device:");
                    ui.horizontal(|ui| {
                        let current = if self.cfg.audio.device.is_empty() {
                            "(none)".to_string()
                        } else {
                            self.cfg.audio.device.clone()
                        };
                        egui::ComboBox::from_id_salt("mic_picker")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.cfg.audio.device, String::new(), "(none)");
                                for dev in &self.audio_devices {
                                    ui.selectable_value(&mut self.cfg.audio.device, dev.clone(), dev);
                                }
                            });
                        if ui.button("Refresh").clicked() {
                            self.audio_devices = ffmpeg::list_dshow_audio_devices();
                        }
                    });
                    ui.end_row();

                    ui.label("Audio bitrate:");
                    ui.text_edit_singleline(&mut self.cfg.audio.bitrate);
                    ui.end_row();

                    ui.label("Mic noise suppression:");
                    ui.checkbox(&mut self.cfg.audio.mic_denoise, "");
                    ui.end_row();

                    ui.label("Mic gain (dB):");
                    ui.add(egui::Slider::new(&mut self.cfg.audio.mic_gain_db, -20.0..=20.0));
                    ui.end_row();
                });
            });

            ui.collapsing("Output & Replay", |ui| {
                egui::Grid::new("out_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Record dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.record_dir);
                    ui.end_row();

                    ui.label("Replay dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.replay_dir);
                    ui.end_row();

                    ui.label("Clip dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.clip_dir);
                    ui.end_row();

                    ui.label("Screenshot dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.screenshot_dir);
                    ui.end_row();

                    ui.label("Replay seconds:");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.replay_buffer_seconds).range(5..=300));
                    ui.end_row();

                    ui.label("Segment seconds:");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.replay_segment_seconds).range(1..=30));
                    ui.end_row();

                    ui.label("Post-hotkey clip tail (s):");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.post_clip_seconds).range(0..=30));
                    ui.end_row();

                    ui.label("Audio cues (beep):");
                    ui.checkbox(&mut self.cfg.output.audio_cues, "");
                    ui.end_row();

                    ui.label("Visual toast notifications:");
                    ui.checkbox(&mut self.cfg.output.visual_toast, "");
                    ui.end_row();

                    ui.label("Start minimized to tray:");
                    ui.checkbox(&mut self.cfg.output.start_minimized, "");
                    ui.end_row();

                    ui.label("Max storage cap (GB, 0=off):");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.max_storage_gb).speed(1.0).range(0.0..=2000.0));
                    ui.end_row();
                });
            });

            ui.collapsing("Stream & Hotkeys", |ui| {
                egui::Grid::new("stm_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Stream codec:");
                    ui.text_edit_singleline(&mut self.cfg.stream.codec);
                    ui.end_row();

                    ui.label("RTMP URL:");
                    ui.text_edit_singleline(&mut self.cfg.stream.rtmp_url);
                    ui.end_row();

                    ui.label("Stream key:");
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.stream.key).password(true));
                    ui.end_row();

                    ui.label("Start/Stop hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.start_stop);
                    ui.end_row();

                    ui.label("Save clip hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.save_clip);
                    ui.end_row();

                    ui.label("Screenshot hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.screenshot);
                    ui.end_row();
                });
            });
        });
    }
}

fn collect_media_dir(dir: &Path, kind: &'static str, out: &mut Vec<MediaFile>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "mkv" && ext != "mp4" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        out.push(MediaFile {
            path,
            name,
            kind,
            size_mb: meta.len() as f64 / (1024.0 * 1024.0),
            modified,
        });
    }
}

fn open_in_shell(path: &Path) {
    let _ = Command::new("explorer.exe").arg(path).spawn();
}

fn parse_bitrate_mbps(spec: &str) -> Option<f64> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(n) = s.strip_suffix(['G', 'g']) {
        (n, 1000.0)
    } else if let Some(n) = s.strip_suffix(['M', 'm']) {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix(['K', 'k']) {
        (n, 0.001)
    } else {
        (s, 1e-6)
    };
    num.trim().parse::<f64>().ok().map(|v| v * mult)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    }
}
