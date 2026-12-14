use crate::config::Config;
use crate::ffmpeg::{FfmpegProcess, ProgressStats, RunMode};
use crate::hotkeys::{HotkeyEvent, HotkeyListener};
use crate::replay;
use crate::telemetry::{TelemetryMonitor, TelemetrySnapshot};
use chrono::Local;
use eframe::egui;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Recorder,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveKind {
    Idle,
    Recording,
    Replay,
    Streaming,
}

pub fn run_gui(config_path: PathBuf) -> Result<(), String> {
    let cfg = Config::load(&config_path)?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([680.0, 580.0])
            .with_min_inner_size([560.0, 460.0]),
        ..Default::default()
    };

    eframe::run_native(
        "rec — AMD RX 9070 XT Recorder",
        options,
        Box::new(move |_cc| Ok(Box::new(RecApp::new(config_path, cfg)))),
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
    telemetry: TelemetryMonitor,
    last_telemetry: TelemetrySnapshot,
    last_stats: ProgressStats,
    last_sample: Instant,
    logs: VecDeque<String>,
    status_banner: String,
}

impl RecApp {
    fn new(config_path: PathBuf, cfg: Config) -> Self {
        let hotkeys = HotkeyListener::start(&cfg.hotkeys.start_stop, &cfg.hotkeys.save_clip).ok();
        let mut logs = VecDeque::with_capacity(40);
        if hotkeys.is_some() {
            logs.push_back(format!(
                "Hotkeys active: {} (record), {} (clip)",
                cfg.hotkeys.start_stop, cfg.hotkeys.save_clip
            ));
        } else {
            logs.push_back("Note: global hotkeys unavailable (already registered?)".into());
        }
        Self {
            config_path,
            cfg,
            tab: Tab::Recorder,
            kind: ActiveKind::Idle,
            proc: None,
            active_output: None,
            hotkeys,
            telemetry: TelemetryMonitor::new(),
            last_telemetry: TelemetrySnapshot::default(),
            last_stats: ProgressStats::default(),
            last_sample: Instant::now() - Duration::from_secs(2),
            logs,
            status_banner: String::new(),
        }
    }

    fn log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= 40 {
            self.logs.pop_front();
        }
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push_back(format!("[{ts}] {}", msg.into()));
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
        let out = dir.join(format!("{}.mkv", Local::now().format("%Y-%m-%d_%H-%M-%S")));
        match FfmpegProcess::spawn(
            &self.cfg,
            RunMode::Record {
                output_path: out.clone(),
            },
        ) {
            Ok(p) => {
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
        let target = format!("{}{}", self.cfg.stream.rtmp_url, self.cfg.stream.key.trim());
        match FfmpegProcess::spawn(&self.cfg, RunMode::Stream { rtmp_target: target }) {
            Ok(p) => {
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
            if let Some(out) = self.active_output.take() {
                self.log(format!("Saved {}", out.display()));
            } else {
                self.log("Stopped");
            }
        }
        self.kind = ActiveKind::Idle;
        self.last_stats = ProgressStats::default();
    }

    fn save_clip(&mut self) {
        let replay_dir = PathBuf::from(&self.cfg.output.replay_dir);
        let clip_dir = PathBuf::from(&self.cfg.output.clip_dir);
        match replay::save_clip(
            &replay_dir,
            &clip_dir,
            self.cfg.output.replay_buffer_seconds,
            self.cfg.output.replay_segment_seconds,
        ) {
            Ok(path) => self.log(format!("Saved clip -> {}", path.display())),
            Err(e) => self.log(format!("Clip save failed: {e}")),
        }
    }

    fn poll_background(&mut self) {
        if let Some(p) = self.proc.as_mut() {
            match p.try_wait() {
                Ok(Some(status)) => {
                    let tail = p.stderr_tail();
                    self.proc = None;
                    self.kind = ActiveKind::Idle;
                    self.active_output = None;
                    if status.success() {
                        self.log("FFmpeg finished cleanly");
                    } else {
                        self.log(format!("FFmpeg exited ({status})"));
                        for line in tail.into_iter().rev().take(3).rev() {
                            self.log(format!("  {line}"));
                        }
                    }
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
                    if self.kind == ActiveKind::Replay {
                        self.save_clip();
                    }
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
        self.poll_background();
        ui.ctx().request_repaint_after(Duration::from_millis(250));

        egui::Panel::top("top_tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("rec");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Recorder, "Recorder");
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
            } else if ui.add_enabled(idle, egui::Button::new("Start Record")).clicked() {
                self.start_record();
            }

            if self.kind == ActiveKind::Replay {
                if ui.button("Stop Replay").clicked() {
                    self.stop_active();
                }
                if ui.button("Save Clip").clicked() {
                    self.save_clip();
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
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.label(egui::RichText::new("Live Telemetry").strong());
            egui::Grid::new("telemetry_grid").num_columns(4).spacing([24.0, 6.0]).show(ui, |ui| {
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
                ui.label("FFmpeg CPU / RAM:");
                ui.monospace(format!(
                    "{:.1}% / {:.0} MB",
                    self.last_telemetry.ffmpeg_cpu_pct, self.last_telemetry.ffmpeg_mem_mb
                ));
                ui.end_row();

                ui.label("Output Size:");
                ui.monospace(format!(
                    "{:>6.1} MB",
                    self.last_stats.total_bytes as f64 / (1024.0 * 1024.0)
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

    fn draw_settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Save to rec.toml").clicked() {
                match self.cfg.save(&self.config_path) {
                    Ok(()) => {
                        self.status_banner = format!("Saved {}", self.config_path.display());
                        self.log(self.status_banner.clone());
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
            }
            if ui.button("Reload").clicked() {
                match Config::load(&self.config_path) {
                    Ok(c) => {
                        self.cfg = c;
                        self.status_banner = "Reloaded config".into();
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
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

                    ui.label("Window exe regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_exe);
                    ui.end_row();

                    ui.label("Window title regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_title);
                    ui.end_row();

                    ui.label("Capture cursor:");
                    ui.checkbox(&mut self.cfg.capture.capture_cursor, "");
                    ui.end_row();
                });
            });

            ui.collapsing("Video Encoder (AMF)", |ui| {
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

                    ui.label("QP (I / P / B):");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_i).range(0..=255));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_p).range(0..=255));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_b).range(0..=255));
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

                    ui.label("Mic dshow device:");
                    ui.text_edit_singleline(&mut self.cfg.audio.device);
                    ui.end_row();

                    ui.label("Audio bitrate:");
                    ui.text_edit_singleline(&mut self.cfg.audio.bitrate);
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

                    ui.label("Replay seconds:");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.replay_buffer_seconds).range(5..=300));
                    ui.end_row();

                    ui.label("Segment seconds:");
                    ui.add(egui::DragValue::new(&mut self.cfg.output.replay_segment_seconds).range(1..=30));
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
                });
            });
        });
    }
}
