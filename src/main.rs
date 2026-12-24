#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod aec;
mod audio;
mod compress;
mod config;
mod ffmpeg;
mod gui;
mod hotkeys;
mod hud;
mod instance;
mod replay;
mod session;
mod telemetry;
mod tray;
mod ui;
mod windows_enum;

use clap::{Parser, Subcommand};
use config::Config;
use ffmpeg::{FfmpegProcess, RunMode};
use hotkeys::{HotkeyEvent, HotkeyListener};
use session::{append_bookmark, has_mic_configured, make_recording_path, resolve_clip_target};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use telemetry::TelemetryMonitor;

#[derive(Parser)]
#[command(
    name = "rec",
    version,
    about = "GPU-resident screen recorder wrapper for AMD AMF"
)]
struct Cli {
    /// Path to TOML configuration file
    #[arg(short, long, default_value = "rec.toml")]
    config: PathBuf,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the desktop GUI (also the default when run with no arguments)
    Gui {
        /// Start hidden in the system tray
        #[arg(long)]
        minimized: bool,
    },
    /// Start recording immediately (press Ctrl+C or start_stop hotkey to stop)
    Record {
        /// Optional output path override
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Optional duration limit in seconds
        #[arg(short, long)]
        duration: Option<u64>,
    },
    /// Run rolling instant replay buffer; press save_clip hotkey to save a clip
    Replay,
    /// Save a clip right now from an active replay buffer directory
    Clip,
    /// Capture a single PNG screenshot using the configured capture source
    Screenshot {
        /// Optional output PNG path
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Capture a single scaled PPM preview frame using the configured capture source and HDR backend
    Preview {
        /// Optional output PPM path (defaults to temp file)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Optional preview width in pixels (320..=1280)
        #[arg(short, long)]
        width: Option<u32>,
    },
    /// Run a short video-only test encode using the active encoder and HDR settings
    TestEncode {
        /// Optional duration in seconds (1..=30; defaults to config ui.test_encode_secs)
        #[arg(short, long)]
        seconds: Option<u32>,
        /// Optional output MKV path (defaults to %TEMP%\rec_test_encode_<unix_ms>.mkv)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Print the exact FFmpeg command line that would be run for recording
    DryRun,
    /// Stream to RTMP endpoint configured in rec.toml
    Stream,
    /// Idle listener: toggle recording with start_stop hotkey
    Watch,
    /// List available WASAPI audio capture/playback devices
    Devices,
    /// Write default rec.toml if it does not exist
    Init,
}

#[cfg(any(test, all(windows, not(debug_assertions))))]
fn should_attach_console_args<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    let mut args = args.peekable();
    if args.peek().is_none() {
        return false;
    }
    let mut skip_next = false;
    let mut first_pos: Option<&str> = None;
    for s in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if s == "-c" || s == "--config" {
            skip_next = true;
            continue;
        }
        if s.starts_with("--config=") || (s.starts_with("-c") && s.len() > 2) {
            continue;
        }
        if matches!(s, "-h" | "--help" | "-V" | "--version") {
            return true;
        }
        if first_pos.is_none() {
            first_pos = Some(s);
        }
    }
    skip_next || !matches!(first_pos, None | Some("gui"))
}

#[cfg(all(windows, not(debug_assertions)))]
fn should_attach_console() -> bool {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    should_attach_console_args(args.iter().map(|s| s.as_str()))
}

fn main() {
    #[cfg(all(windows, not(debug_assertions)))]
    if should_attach_console() {
        unsafe {
            use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();

    let command = match cli.command {
        Some(Commands::Gui { minimized }) => {
            let _instance_guard = match instance::SingleInstance::acquire(
                "Local\\RecScreenRecorderMutex",
                "RecTrayClass",
            )? {
                Some(guard) => guard,
                None => return Ok(()),
            };
            return gui::run_gui(cli.config, minimized);
        }
        None => {
            let _instance_guard = match instance::SingleInstance::acquire(
                "Local\\RecScreenRecorderMutex",
                "RecTrayClass",
            )? {
                Some(guard) => guard,
                None => return Ok(()),
            };
            return gui::run_gui(cli.config, false);
        }
        Some(cmd) => cmd,
    };

    if matches!(command, Commands::Devices) {
        println!("WASAPI capture devices (microphone):");
        let caps = audio::list_capture_devices();
        if caps.is_empty() {
            println!("  (none)");
        } else {
            for d in caps {
                println!("  {d}");
            }
        }
        println!("\nWASAPI playback devices (desktop loopback):");
        let plays = audio::list_playback_devices();
        if plays.is_empty() {
            println!("  (none)");
        } else {
            for d in plays {
                println!("  {d}");
            }
        }
        return Ok(());
    }

    if matches!(command, Commands::Init) {
        if cli.config.exists() {
            return Err(format!("{} already exists", cli.config.display()));
        }
        Config::default().save(&cli.config)?;
        println!("wrote {}", cli.config.display());
        return Ok(());
    }

    let cfg = Config::load(&cli.config)?;
    let stop_flag = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&stop_flag);
        ctrlc::set_handler(move || {
            flag.store(true, Ordering::SeqCst);
        })
        .map_err(|e| format!("failed to install Ctrl+C handler: {e}"))?;
    }

    match command {
        Commands::Record { out, duration } => run_record(&cfg, out, duration, &stop_flag),
        Commands::Replay => run_replay(&cfg, &stop_flag),
        Commands::Clip => {
            let (target_clip_dir, prefix) = resolve_clip_target(&cfg);
            let replay_dir = cfg.resolve_output_dir(&cfg.output.replay_dir, "replay_buffer");
            let path = replay::save_clip(
                &replay_dir,
                &target_clip_dir,
                cfg.output.replay_buffer_seconds,
                cfg.output.replay_segment_seconds,
                prefix.as_deref(),
            )?;
            println!("saved clip -> {}", path.display());
            let pruned = enforce_storage_cap_for_cfg(&cfg, &[path.as_path()]);
            if pruned > 0 {
                println!("pruned {pruned} old file(s) for storage cap");
            }
            Ok(())
        }
        Commands::Screenshot { out } => {
            let monitors = windows_enum::list_monitors();
            let monitor_hdr =
                windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
            let (effective_cfg, hdr_warn) = if !monitors.is_empty() {
                ffmpeg::sanitize_hdr_for_monitor(&cfg, monitor_hdr)
            } else {
                (cfg.clone(), None)
            };
            if let Some(msg) = hdr_warn {
                eprintln!("warning: {msg}");
            }
            let path = ffmpeg::take_screenshot_with_hdr(&effective_cfg, out, monitor_hdr)?;
            println!("saved screenshot -> {}", path.display());
            Ok(())
        }
        Commands::Preview { out, width } => {
            let mut preview_cfg = cfg.clone();
            if let Some(w) = width {
                preview_cfg.ui.preview_width = w.clamp(320, 1280);
            }
            let t0 = Instant::now();
            let ppm = ffmpeg::capture_preview_frame(&preview_cfg)?;
            let elapsed_ms = t0.elapsed().as_millis();
            let (w, h, _) = ffmpeg::decode_ppm_p6(&ppm)?;
            let out_path = out.unwrap_or_else(|| std::env::temp_dir().join("rec_preview.ppm"));
            if let Some(parent) = out_path.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            fs::write(&out_path, &ppm)
                .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
            println!(
                "path={} width={w} height={h} bytes={} elapsed_ms={elapsed_ms}",
                out_path.display(),
                ppm.len()
            );
            Ok(())
        }
        Commands::TestEncode { seconds, out } => {
            let secs = seconds.unwrap_or(cfg.ui.test_encode_secs).clamp(1, 30);
            let t0 = Instant::now();
            let res = match out {
                Some(path) => ffmpeg::run_test_encode_to(&cfg, secs, &path)?,
                None => ffmpeg::run_test_encode(&cfg, secs)?,
            };
            let elapsed_ms = t0.elapsed().as_millis();
            let mb = res.size_bytes as f64 / (1024.0 * 1024.0);
            println!(
                "path={} size_bytes={} size_mb={mb:.2} duration_secs={} avg_mbps={:.2} elapsed_ms={elapsed_ms}",
                res.path.display(),
                res.size_bytes,
                res.duration_secs,
                res.avg_mbps
            );
            Ok(())
        }
        Commands::DryRun => {
            let monitors = windows_enum::list_monitors();
            let monitor_hdr =
                windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
            println!(
                "{}",
                ffmpeg::format_command_preview_with_hdr(&cfg, monitor_hdr)
            );
            Ok(())
        }
        Commands::Stream => run_stream(&cfg, &stop_flag),
        Commands::Watch => run_watch(&cfg, &stop_flag),
        Commands::Gui { .. } | Commands::Devices | Commands::Init => unreachable!(),
    }
}

fn run_record(
    cfg: &Config,
    out: Option<PathBuf>,
    duration: Option<u64>,
    stop_flag: &AtomicBool,
) -> Result<(), String> {
    let output_path = match out {
        Some(p) => {
            if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            p
        }
        None => make_recording_path(cfg)?,
    };

    let monitors = windows_enum::list_monitors();
    let monitor_hdr = windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    let (effective_cfg, hdr_warn) = if !monitors.is_empty() {
        ffmpeg::sanitize_hdr_for_monitor(cfg, monitor_hdr)
    } else {
        (cfg.clone(), None)
    };
    if let Some(msg) = hdr_warn {
        eprintln!("warning: {msg}");
    }
    let cfg = &effective_cfg;

    println!("recording -> {}", output_path.display());
    let mut proc = FfmpegProcess::spawn(
        cfg,
        RunMode::Record {
            output_path: output_path.clone(),
        },
    )
    .map_err(|e| {
        format!(
            "failed to start ffmpeg: {}",
            config::redact_secret(&e.to_string(), &cfg.stream.key)
        )
    })?;

    let mut ptt = CliPttController::new(cfg);
    ptt.sync_process(&proc);

    let hotkeys = match HotkeyListener::start(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        &cfg.hotkeys.bookmark,
        &cfg.hotkeys.mute_mic,
    ) {
        Ok(hk) => Some(hk),
        Err(e) => {
            eprintln!("hotkey warning: {e}");
            None
        }
    };
    if let Some(hk) = &hotkeys {
        for w in &hk.warnings {
            eprintln!("hotkey warning: {w}");
        }
    }
    let mut telemetry = TelemetryMonitor::new();
    let started_at = Instant::now();
    let deadline = duration.and_then(|s| started_at.checked_add(Duration::from_secs(s)));
    let mut last_print = Instant::now();
    let mut pending_clip_at: Option<Instant> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(limit) = deadline
            && Instant::now() >= limit
        {
            break;
        }
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            if let Some(err) = proc.take_audio_error() {
                eprintln!("audio: {err}");
            }
            if !status.success() {
                for line in proc.stderr_tail() {
                    eprintln!("ffmpeg: {line}");
                }
                return Err(format!("ffmpeg exited unexpectedly ({status})"));
            }
            println!("saved {}", output_path.display());
            let pruned = enforce_storage_cap_for_cfg(cfg, &[output_path.as_path()]);
            if pruned > 0 {
                println!("pruned {pruned} old file(s) for storage cap");
            }
            return Ok(());
        }
        if let Some(err) = proc.take_audio_error() {
            eprintln!("\naudio: {err}");
        }
        ptt.sync_process(&proc);
        if last_print.elapsed() >= Duration::from_millis(500) {
            let t = telemetry
                .sample(Some(proc.pid()))
                .with_audio_stats(proc.audio_stats());
            let aud_suffix = t.format_audio_suffix().unwrap_or_default();
            let line = format!(
                "{} | CPU {:>4.1}% | FF {:.0} MB{aud_suffix}",
                proc.stats().format_line("REC"),
                t.sys_cpu_pct,
                t.ffmpeg_mem_mb
            );
            print_status(&line);
            last_print = Instant::now();
        }
        if let Some(hk) = &hotkeys {
            let mut stop_now = false;
            while let Ok(ev) = hk.rx.try_recv() {
                match ev {
                    HotkeyEvent::StartStop => {
                        stop_now = true;
                        break;
                    }
                    HotkeyEvent::Screenshot => match ffmpeg::take_screenshot(cfg, None) {
                        Ok(path) => println!("\nsaved screenshot -> {}", path.display()),
                        Err(e) => eprintln!("\nscreenshot failed: {e}"),
                    },
                    HotkeyEvent::Bookmark => {
                        let ms = effective_elapsed_ms(proc.stats().out_time_ms, started_at);
                        match append_bookmark(&output_path, ms) {
                            Ok((ts, _)) => println!("\nbookmarked {ts}"),
                            Err(e) => eprintln!("\nbookmark failed: {e}"),
                        }
                    }
                    HotkeyEvent::MuteMic => {
                        if ptt.is_active() {
                            println!("\nmic mute is controlled by Push-to-Talk / Push-to-Mute");
                        } else if has_mic_configured(cfg) {
                            let next = !proc.is_mic_muted();
                            proc.set_mic_muted(next);
                            println!("\nmic {}", if next { "muted" } else { "unmuted" });
                        } else {
                            println!("\nno mic configured");
                        }
                    }
                    HotkeyEvent::SaveClip => {
                        let delay = cfg.output.post_clip_seconds;
                        if delay == 0 {
                            let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                            let ms = effective_elapsed_ms(proc.stats().out_time_ms, started_at);
                            match replay::save_clip_from_recording(
                                &output_path,
                                &target_clip_dir,
                                cfg.output.replay_buffer_seconds,
                                (ms > 0).then_some(ms),
                                prefix.as_deref(),
                            ) {
                                Ok(clip_path) => {
                                    println!("\nsaved clip -> {}", clip_path.display());
                                    let pruned = enforce_storage_cap_for_cfg(
                                        cfg,
                                        &[clip_path.as_path(), output_path.as_path()],
                                    );
                                    if pruned > 0 {
                                        println!("pruned {pruned} old file(s) for storage cap");
                                    }
                                }
                                Err(e) => eprintln!("\nclip save failed: {e}"),
                            }
                        } else if pending_clip_at.is_none() {
                            pending_clip_at =
                                Some(Instant::now() + Duration::from_secs(delay as u64));
                            println!("\nclip queued — capturing {delay}s more...");
                        }
                    }
                    hotkeys::HotkeyEvent::ToggleReplay => {}
                }
            }
            if stop_now {
                break;
            }
        }
        if let Some(clip_due) = pending_clip_at
            && Instant::now() >= clip_due
        {
            pending_clip_at = None;
            let (target_clip_dir, prefix) = resolve_clip_target(cfg);
            let ms = effective_elapsed_ms(proc.stats().out_time_ms, started_at);
            match replay::save_clip_from_recording(
                &output_path,
                &target_clip_dir,
                cfg.output.replay_buffer_seconds,
                (ms > 0).then_some(ms),
                prefix.as_deref(),
            ) {
                Ok(clip_path) => {
                    println!("\nsaved clip -> {}", clip_path.display());
                    let pruned = enforce_storage_cap_for_cfg(
                        cfg,
                        &[clip_path.as_path(), output_path.as_path()],
                    );
                    if pruned > 0 {
                        println!("pruned {pruned} old file(s) for storage cap");
                    }
                }
                Err(e) => eprintln!("\nclip save failed: {e}"),
            }
        }
        thread::sleep(Duration::from_millis(if ptt.is_active() {
            20
        } else {
            100
        }));
    }

    println!("\nstopping recording...");
    proc.stop(Duration::from_secs(5))
        .map_err(|e| format!("failed to stop ffmpeg: {e}"))?;
    println!("saved {}", output_path.display());
    let pruned = enforce_storage_cap_for_cfg(cfg, &[output_path.as_path()]);
    if pruned > 0 {
        println!("pruned {pruned} old file(s) for storage cap");
    }
    Ok(())
}

fn print_status(line: &str) {
    print!("\r{line}   ");
    let _ = io::stdout().flush();
}

fn run_replay(cfg: &Config, stop_flag: &AtomicBool) -> Result<(), String> {
    let _daemon_guard = instance::SingleInstance::acquire("Local\\RecScreenRecorderMutex", "")?
        .ok_or_else(|| {
            "another rec instance (GUI or replay/watch daemon) is already running".to_string()
        })?;
    let replay_dir = cfg.resolve_output_dir(&cfg.output.replay_dir, "replay_buffer");
    fs::create_dir_all(&replay_dir)
        .map_err(|e| format!("failed to create {}: {e}", replay_dir.display()))?;
    replay::clear_segments(&replay_dir);

    let wrap_count = replay::compute_wrap_count(
        cfg.output.replay_buffer_seconds,
        cfg.output.replay_segment_seconds,
    );
    let mode = RunMode::Replay {
        segment_pattern: replay_dir.join("seg%03d.mkv"),
        segment_seconds: cfg.output.replay_segment_seconds,
        wrap_count,
    };

    let hotkeys = HotkeyListener::start_with_wakeup(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        "",
        &cfg.hotkeys.mute_mic,
        &cfg.hotkeys.toggle_replay,
        None,
    )?;
    for w in &hotkeys.warnings {
        eprintln!("hotkey warning: {w}");
    }
    println!(
        "replay buffer active ({}s). Press {} to save clip, Ctrl+C to quit.",
        cfg.output.replay_buffer_seconds, cfg.hotkeys.save_clip
    );

    let monitors = windows_enum::list_monitors();
    let monitor_hdr = windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    let (effective_cfg, hdr_warn) = if !monitors.is_empty() {
        ffmpeg::sanitize_hdr_for_monitor(cfg, monitor_hdr)
    } else {
        (cfg.clone(), None)
    };
    if let Some(msg) = hdr_warn {
        eprintln!("warning: {msg}");
    }
    let cfg = &effective_cfg;

    let mut proc = FfmpegProcess::spawn(cfg, mode.clone()).map_err(|e| {
        format!(
            "failed to start ffmpeg: {}",
            config::redact_secret(&e.to_string(), &cfg.stream.key)
        )
    })?;
    let mut last_print = Instant::now();
    let mut spawned_at = Instant::now();
    let mut fast_failures = 0u32;
    let mut pending_clip_at: Option<Instant> = None;
    let mut mic_muted = cfg.audio.mic_muted;
    let mut ptt = CliPttController::new(cfg);
    ptt.sync_process(&proc);

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            if let Some(err) = proc.take_audio_error() {
                eprintln!("audio: {err}");
            }
            for line in proc.stderr_tail() {
                eprintln!("ffmpeg: {line}");
            }
            let _ = proc.stop(Duration::from_secs(1));
            if spawned_at.elapsed() < Duration::from_secs(10) {
                fast_failures += 1;
                if fast_failures >= 5 {
                    return Err(format!(
                        "replay buffer aborted after {fast_failures} consecutive fast failures ({status})"
                    ));
                }
            } else {
                fast_failures = 0;
            }
            eprintln!("ffmpeg exited ({status}), restarting replay buffer...");
            thread::sleep(Duration::from_secs(1));
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            replay::clear_segments(&replay_dir);
            pending_clip_at = None;
            proc = loop {
                match FfmpegProcess::spawn(cfg, mode.clone()) {
                    Ok(p) => break p,
                    Err(e) => {
                        let redacted = config::redact_secret(&e.to_string(), &cfg.stream.key);
                        eprintln!("failed to restart ffmpeg: {redacted}");
                        fast_failures += 1;
                        if fast_failures >= 5 {
                            return Err(format!(
                                "replay buffer aborted after {fast_failures} consecutive fast failures (failed to restart ffmpeg: {redacted})"
                            ));
                        }
                        thread::sleep(Duration::from_secs(1));
                        if stop_flag.load(Ordering::SeqCst) {
                            return Ok(());
                        }
                        replay::clear_segments(&replay_dir);
                    }
                }
            };
            ptt.reset();
            if !ptt.is_active() {
                proc.set_mic_muted(mic_muted);
            }
            ptt.sync_process(&proc);
            spawned_at = Instant::now();
        }
        if let Some(err) = proc.take_audio_error() {
            eprintln!("\naudio: {err}");
        }
        ptt.sync_process(&proc);
        if last_print.elapsed() >= Duration::from_millis(500) {
            print_status(&proc.stats().format_line("BUF"));
            last_print = Instant::now();
        }

        while let Ok(ev) = hotkeys.rx.try_recv() {
            match ev {
                HotkeyEvent::SaveClip => {
                    let delay = cfg.output.post_clip_seconds;
                    if delay == 0 {
                        let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                        println!();
                        match replay::save_clip(
                            &replay_dir,
                            &target_clip_dir,
                            cfg.output.replay_buffer_seconds,
                            cfg.output.replay_segment_seconds,
                            prefix.as_deref(),
                        ) {
                            Ok(path) => {
                                println!("saved clip -> {}", path.display());
                                let pruned = enforce_storage_cap_for_cfg(cfg, &[path.as_path()]);
                                if pruned > 0 {
                                    println!("pruned {pruned} old file(s) for storage cap");
                                }
                            }
                            Err(e) => eprintln!("clip save failed: {e}"),
                        }
                    } else if pending_clip_at.is_none() {
                        pending_clip_at = Some(Instant::now() + Duration::from_secs(delay as u64));
                        println!("\nclip queued — capturing {delay}s more...");
                    }
                }
                HotkeyEvent::StartStop | HotkeyEvent::ToggleReplay => {
                    println!("\nstopping replay buffer...");
                    let _ = proc.stop(Duration::from_secs(5));
                    return Ok(());
                }
                HotkeyEvent::Screenshot => match ffmpeg::take_screenshot(cfg, None) {
                    Ok(path) => println!("\nsaved screenshot -> {}", path.display()),
                    Err(e) => eprintln!("\nscreenshot failed: {e}"),
                },
                HotkeyEvent::Bookmark => {}
                HotkeyEvent::MuteMic => {
                    if ptt.is_active() {
                        println!("\nmic mute is controlled by Push-to-Talk / Push-to-Mute");
                    } else if has_mic_configured(cfg) {
                        mic_muted = !mic_muted;
                        proc.set_mic_muted(mic_muted);
                        println!("\nmic {}", if mic_muted { "muted" } else { "unmuted" });
                    } else {
                        println!("\nno mic configured");
                    }
                }
            }
        }
        if let Some(deadline) = pending_clip_at
            && Instant::now() >= deadline
        {
            pending_clip_at = None;
            let (target_clip_dir, prefix) = resolve_clip_target(cfg);
            println!();
            match replay::save_clip(
                &replay_dir,
                &target_clip_dir,
                cfg.output.replay_buffer_seconds,
                cfg.output.replay_segment_seconds,
                prefix.as_deref(),
            ) {
                Ok(path) => {
                    println!("saved clip -> {}", path.display());
                    let pruned = enforce_storage_cap_for_cfg(cfg, &[path.as_path()]);
                    if pruned > 0 {
                        println!("pruned {pruned} old file(s) for storage cap");
                    }
                }
                Err(e) => eprintln!("clip save failed: {e}"),
            }
        }
        thread::sleep(Duration::from_millis(if ptt.is_active() {
            20
        } else {
            100
        }));
    }

    println!();
    let _ = proc.stop(Duration::from_secs(5));
    Ok(())
}

fn validate_stream_config(cfg: &Config) -> Result<(), String> {
    if !config::is_valid_rtmp_url(&cfg.stream.rtmp_url) {
        return Err(
            "stream.rtmp_url in rec.toml is invalid (must start with rtmp:// or rtmps:// with a host)"
                .into(),
        );
    }
    let stream_key = cfg.stream.key.trim();
    if stream_key.is_empty() {
        return Err("stream.key in rec.toml is empty".into());
    }
    if stream_key.chars().any(char::is_whitespace) {
        return Err("stream.key in rec.toml must not contain whitespace".into());
    }
    if cfg.stream.codec.trim().is_empty() {
        return Err("stream.codec in rec.toml is empty".into());
    }
    for (label, val) in [
        ("stream.bitrate", &cfg.stream.bitrate),
        ("stream.max_bitrate", &cfg.stream.max_bitrate),
        ("stream.bufsize", &cfg.stream.bufsize),
        ("stream.audio_bitrate", &cfg.stream.audio_bitrate),
    ] {
        if config::parse_bitrate_mbps(val).is_none() {
            return Err(format!(
                "{label} '{val}' in rec.toml is invalid (expected e.g. 6M, 128k)"
            ));
        }
    }
    if !cfg.stream.output_resolution.trim().is_empty()
        && config::parse_resolution(&cfg.stream.output_resolution).is_none()
    {
        return Err(format!(
            "stream.output_resolution '{}' in rec.toml is invalid (expected WxH with even dimensions, e.g. 1280x720)",
            cfg.stream.output_resolution
        ));
    }
    if cfg.stream.output_fps != 0 && !(15..=120).contains(&cfg.stream.output_fps) {
        return Err(format!(
            "stream.output_fps {} in rec.toml is invalid (expected 0 to match capture or 15..=120)",
            cfg.stream.output_fps
        ));
    }
    Ok(())
}

fn run_stream(cfg: &Config, stop_flag: &AtomicBool) -> Result<(), String> {
    validate_stream_config(cfg)?;
    let target = format!(
        "{}/{}",
        cfg.stream.rtmp_url.trim().trim_end_matches('/'),
        cfg.stream.key.trim()
    );
    println!("streaming to {}", cfg.stream.rtmp_url);

    let mut proc = FfmpegProcess::spawn(
        cfg,
        RunMode::Stream {
            rtmp_target: target,
        },
    )
    .map_err(|e| {
        format!(
            "failed to start ffmpeg: {}",
            config::redact_secret(&e.to_string(), &cfg.stream.key)
        )
    })?;
    let mut ptt = CliPttController::new(cfg);
    ptt.sync_process(&proc);
    let mut last_print = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            if let Some(err) = proc.take_audio_error() {
                eprintln!("audio: {err}");
            }
            for line in proc.stderr_tail() {
                let safe = config::redact_secret(&line, &cfg.stream.key);
                eprintln!("ffmpeg: {safe}");
            }
            return Err(format!("stream ended ({status})"));
        }
        if let Some(err) = proc.take_audio_error() {
            eprintln!("\naudio: {err}");
        }
        ptt.sync_process(&proc);
        if last_print.elapsed() >= Duration::from_millis(500) {
            print_status(&proc.stats().format_line("LIVE"));
            last_print = Instant::now();
        }
        thread::sleep(Duration::from_millis(if ptt.is_active() {
            20
        } else {
            100
        }));
    }

    println!("\nstopping stream...");
    proc.stop(Duration::from_secs(5))
        .map_err(|e| format!("failed to stop ffmpeg: {e}"))?;
    Ok(())
}

fn run_watch(cfg: &Config, stop_flag: &AtomicBool) -> Result<(), String> {
    let _daemon_guard = instance::SingleInstance::acquire("Local\\RecScreenRecorderMutex", "")?
        .ok_or_else(|| {
            "another rec instance (GUI or replay/watch daemon) is already running".to_string()
        })?;
    let hotkeys = HotkeyListener::start_with_wakeup(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        &cfg.hotkeys.bookmark,
        &cfg.hotkeys.mute_mic,
        "",
        None,
    )?;
    for w in &hotkeys.warnings {
        eprintln!("hotkey warning: {w}");
    }
    println!(
        "watching for hotkey {} (Ctrl+C to quit)...",
        cfg.hotkeys.start_stop
    );

    let mut active: Option<(FfmpegProcess, PathBuf, Instant)> = None;
    let mut pending_clip_at: Option<Instant> = None;
    let mut mic_muted = cfg.audio.mic_muted;
    let mut ptt = CliPttController::new(cfg);

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some((proc, path, _)) = active.as_mut() {
            if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
                if let Some(err) = proc.take_audio_error() {
                    eprintln!("audio: {err}");
                }
                for line in proc.stderr_tail() {
                    eprintln!("ffmpeg: {line}");
                }
                eprintln!("recording {} ended ({status})", path.display());
                let ended_path = path.clone();
                active = None;
                ptt.reset();
                pending_clip_at = None;
                let pruned = enforce_storage_cap_for_cfg(cfg, &[ended_path.as_path()]);
                if pruned > 0 {
                    println!("pruned {pruned} old file(s) for storage cap");
                }
            } else if let Some(err) = proc.take_audio_error() {
                eprintln!("audio: {err}");
            }
        }

        while let Ok(ev) = hotkeys.rx.try_recv() {
            match ev {
                HotkeyEvent::StartStop => {
                    if let Some((mut proc, path, _)) = active.take() {
                        ptt.reset();
                        pending_clip_at = None;
                        println!("stopping recording...");
                        let _ = proc.stop(Duration::from_secs(5));
                        println!("saved {}", path.display());
                        let pruned = enforce_storage_cap_for_cfg(cfg, &[path.as_path()]);
                        if pruned > 0 {
                            println!("pruned {pruned} old file(s) for storage cap");
                        }
                    } else {
                        let path = match make_recording_path(cfg) {
                            Ok(p) => p,
                            Err(e) => {
                                eprintln!("failed to build recording path: {e}");
                                continue;
                            }
                        };
                        println!("recording -> {}", path.display());
                        match FfmpegProcess::spawn(
                            cfg,
                            RunMode::Record {
                                output_path: path.clone(),
                            },
                        ) {
                            Ok(proc) => {
                                if !ptt.is_active() {
                                    proc.set_mic_muted(mic_muted);
                                }
                                ptt.sync_process(&proc);
                                active = Some((proc, path, Instant::now()));
                            }
                            Err(e) => {
                                eprintln!("failed to start ffmpeg: {e}");
                            }
                        }
                    }
                }
                HotkeyEvent::Screenshot => match ffmpeg::take_screenshot(cfg, None) {
                    Ok(path) => println!("saved screenshot -> {}", path.display()),
                    Err(e) => eprintln!("screenshot failed: {e}"),
                },
                HotkeyEvent::Bookmark => {
                    if let Some((proc, path, started_at)) = &active {
                        let ms = effective_elapsed_ms(proc.stats().out_time_ms, *started_at);
                        match append_bookmark(path, ms) {
                            Ok((ts, _)) => println!("bookmarked {ts}"),
                            Err(e) => eprintln!("bookmark failed: {e}"),
                        }
                    }
                }
                HotkeyEvent::MuteMic => {
                    if ptt.is_active() {
                        println!("mic mute is controlled by Push-to-Talk / Push-to-Mute");
                    } else if has_mic_configured(cfg) {
                        mic_muted = !mic_muted;
                        if let Some((proc, _, _)) = &active {
                            proc.set_mic_muted(mic_muted);
                        }
                        println!("mic {}", if mic_muted { "muted" } else { "unmuted" });
                    } else {
                        println!("no mic configured");
                    }
                }
                HotkeyEvent::SaveClip => {
                    if active.is_some() {
                        let delay = cfg.output.post_clip_seconds;
                        if delay == 0 {
                            if let Some((proc, path, started_at)) = &active {
                                let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                                let ms =
                                    effective_elapsed_ms(proc.stats().out_time_ms, *started_at);
                                match replay::save_clip_from_recording(
                                    path,
                                    &target_clip_dir,
                                    cfg.output.replay_buffer_seconds,
                                    (ms > 0).then_some(ms),
                                    prefix.as_deref(),
                                ) {
                                    Ok(clip_path) => {
                                        println!("saved clip -> {}", clip_path.display());
                                        let pruned = enforce_storage_cap_for_cfg(
                                            cfg,
                                            &[clip_path.as_path(), path.as_path()],
                                        );
                                        if pruned > 0 {
                                            println!("pruned {pruned} old file(s) for storage cap");
                                        }
                                    }
                                    Err(e) => eprintln!("clip save failed: {e}"),
                                }
                            }
                        } else if pending_clip_at.is_none() {
                            pending_clip_at =
                                Some(Instant::now() + Duration::from_secs(delay as u64));
                            println!("clip queued — capturing {delay}s more...");
                        }
                    }
                }
                hotkeys::HotkeyEvent::ToggleReplay => {}
            }
        }
        if let Some(clip_due) = pending_clip_at
            && Instant::now() >= clip_due
        {
            pending_clip_at = None;
            if let Some((proc, path, started_at)) = &active {
                let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                let ms = effective_elapsed_ms(proc.stats().out_time_ms, *started_at);
                match replay::save_clip_from_recording(
                    path,
                    &target_clip_dir,
                    cfg.output.replay_buffer_seconds,
                    (ms > 0).then_some(ms),
                    prefix.as_deref(),
                ) {
                    Ok(clip_path) => {
                        println!("saved clip -> {}", clip_path.display());
                        let pruned = enforce_storage_cap_for_cfg(
                            cfg,
                            &[clip_path.as_path(), path.as_path()],
                        );
                        if pruned > 0 {
                            println!("pruned {pruned} old file(s) for storage cap");
                        }
                    }
                    Err(e) => eprintln!("clip save failed: {e}"),
                }
            }
        }

        if let Some((proc, _, _)) = &active {
            ptt.sync_process(proc);
        }

        thread::sleep(Duration::from_millis(if ptt.is_active() {
            20
        } else {
            100
        }));
    }

    if let Some((mut proc, path, _)) = active {
        let _ = proc.stop(Duration::from_secs(5));
        println!("saved {}", path.display());
        let pruned = enforce_storage_cap_for_cfg(cfg, &[path.as_path()]);
        if pruned > 0 {
            println!("pruned {pruned} old file(s) for storage cap");
        }
    }
    Ok(())
}

struct CliPttController {
    mode: config::MicKeyMode,
    vk: Option<u32>,
    release_delay: Duration,
    tracker: hotkeys::PttTracker,
    last_muted: Option<bool>,
}

impl CliPttController {
    fn new(cfg: &Config) -> Self {
        let mode = cfg.audio.mic_key_mode;
        let vk = if mode != config::MicKeyMode::Toggle && has_mic_configured(cfg) {
            match hotkeys::parse_hold_key(&cfg.hotkeys.ptt) {
                Ok(vk) => Some(vk),
                Err(e) => {
                    eprintln!("ptt warning: invalid hold key '{}': {e}", cfg.hotkeys.ptt);
                    None
                }
            }
        } else {
            None
        };
        Self {
            mode,
            vk,
            release_delay: Duration::from_millis(cfg.audio.ptt_release_delay_ms as u64),
            tracker: hotkeys::PttTracker::default(),
            last_muted: None,
        }
    }

    fn is_active(&self) -> bool {
        self.vk.is_some()
    }

    fn evaluate_pressed(&mut self, pressed: bool, now: Instant) -> Option<bool> {
        self.vk?;
        let muted = self
            .tracker
            .evaluate(self.mode, pressed, self.release_delay, now)?;
        if self.last_muted != Some(muted) {
            self.last_muted = Some(muted);
            Some(muted)
        } else {
            None
        }
    }

    fn sync_process(&mut self, proc: &FfmpegProcess) {
        let Some(vk) = self.vk else {
            return;
        };
        let pressed = hotkeys::is_vk_pressed(vk);
        if let Some(muted) = self.evaluate_pressed(pressed, Instant::now()) {
            proc.set_mic_muted(muted);
        }
    }

    fn reset(&mut self) {
        self.tracker.reset();
        self.last_muted = None;
    }
}

fn effective_elapsed_ms(stats_ms: u64, started_at: Instant) -> u64 {
    if stats_ms > 0 {
        stats_ms
    } else {
        started_at.elapsed().as_millis() as u64
    }
}

fn enforce_storage_cap_for_cfg(cfg: &Config, exclude_files: &[&Path]) -> usize {
    let protected = cfg
        .base_dir
        .as_deref()
        .map(replay::load_pinned_keys)
        .unwrap_or_default();
    replay::enforce_storage_cap_excluding(
        &cfg.resolve_output_dir(&cfg.output.record_dir, "recordings"),
        &cfg.resolve_output_dir(&cfg.output.clip_dir, "clips"),
        Some(&cfg.resolve_output_dir(&cfg.output.replay_dir, "replay_buffer")),
        exclude_files,
        &protected,
        cfg.output.max_storage_gb,
    )
    .0
}

#[cfg(test)]
mod tests {
    use super::should_attach_console_args;

    #[test]
    fn should_attach_console_skips_short_inline_config_for_gui() {
        assert!(!should_attach_console_args(
            ["-crec.toml", "gui"].into_iter()
        ));
        assert!(!should_attach_console_args(["-crec.toml"].into_iter()));
        assert!(!should_attach_console_args(
            ["--config=rec.toml", "gui"].into_iter()
        ));
        assert!(should_attach_console_args(
            ["-crec.toml", "record"].into_iter()
        ));
        assert!(should_attach_console_args(["gui", "--help"].into_iter()));
        assert!(should_attach_console_args(
            ["-c", "rec.toml", "gui", "-V"].into_iter()
        ));
        assert!(!should_attach_console_args(std::iter::empty()));
    }

    #[test]
    fn validate_stream_config_rejects_invalid_resolution_and_fps() {
        let mut cfg = super::Config::default();
        cfg.stream.rtmp_url = "rtmp://live.twitch.tv/app".into();
        cfg.stream.key = "stream_key".into();
        cfg.stream.output_resolution = "1280x720".into();
        cfg.stream.output_fps = 60;
        assert!(super::validate_stream_config(&cfg).is_ok());

        cfg.stream.output_resolution = "1281x720".into();
        assert!(super::validate_stream_config(&cfg).is_err());

        cfg.stream.output_resolution = "1280x720".into();
        cfg.stream.output_fps = 10;
        assert!(super::validate_stream_config(&cfg).is_err());

        cfg.stream.output_fps = 0;
        assert!(super::validate_stream_config(&cfg).is_ok());

        cfg.stream.codec = "   ".into();
        assert!(super::validate_stream_config(&cfg).is_err());

        cfg.stream.codec = "av1".into();
        cfg.stream.bitrate = "invalid".into();
        assert!(super::validate_stream_config(&cfg).is_err());
    }

    #[test]
    fn effective_elapsed_ms_falls_back_to_wall_clock_when_stats_zero() {
        let started = std::time::Instant::now() - std::time::Duration::from_millis(250);
        assert_eq!(super::effective_elapsed_ms(1234, started), 1234);
        assert!(super::effective_elapsed_ms(0, started) >= 200);
    }

    #[test]
    fn enforce_storage_cap_for_cfg_protects_excluded_file() {
        let dir = std::env::temp_dir().join(format!("rec_main_cap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        let replay_dir = dir.join("replay_buffer");
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::create_dir_all(&clip_dir).unwrap();
        std::fs::create_dir_all(&replay_dir).unwrap();

        let excluded = clip_dir.join("new_clip.mkv");
        let older = clip_dir.join("older_clip.mkv");
        std::fs::write(&excluded, vec![0u8; 800_000]).unwrap();
        std::fs::write(&older, vec![0u8; 800_000]).unwrap();

        let very_old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let somewhat_old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&excluded)
            .unwrap()
            .set_modified(very_old)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(somewhat_old)
            .unwrap();

        let mut cfg = super::Config {
            base_dir: Some(dir.clone()),
            ..Default::default()
        };
        cfg.output.record_dir = rec_dir.to_string_lossy().into_owned();
        cfg.output.clip_dir = clip_dir.to_string_lossy().into_owned();
        cfg.output.replay_dir = replay_dir.to_string_lossy().into_owned();
        cfg.output.max_storage_gb = 0.9 / 1024.0;

        let pruned = super::enforce_storage_cap_for_cfg(&cfg, &[excluded.as_path()]);
        assert_eq!(pruned, 1);
        assert!(excluded.exists());
        assert!(!older.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_storage_cap_for_cfg_protects_multiple_excluded_files() {
        let dir = std::env::temp_dir().join(format!("rec_main_cap_multi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        let replay_dir = dir.join("replay_buffer");
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::create_dir_all(&clip_dir).unwrap();
        std::fs::create_dir_all(&replay_dir).unwrap();

        let active_rec = rec_dir.join("active_rec.mkv");
        let new_clip = clip_dir.join("new_clip.mkv");
        let older_clip = clip_dir.join("older_clip.mkv");
        std::fs::write(&active_rec, vec![0u8; 800_000]).unwrap();
        std::fs::write(&new_clip, vec![0u8; 800_000]).unwrap();
        std::fs::write(&older_clip, vec![0u8; 800_000]).unwrap();

        let very_old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let somewhat_old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for f in [&active_rec, &new_clip] {
            std::fs::File::options()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(very_old)
                .unwrap();
        }
        std::fs::File::options()
            .write(true)
            .open(&older_clip)
            .unwrap()
            .set_modified(somewhat_old)
            .unwrap();

        let mut cfg = super::Config {
            base_dir: Some(dir.clone()),
            ..Default::default()
        };
        cfg.output.record_dir = rec_dir.to_string_lossy().into_owned();
        cfg.output.clip_dir = clip_dir.to_string_lossy().into_owned();
        cfg.output.replay_dir = replay_dir.to_string_lossy().into_owned();
        cfg.output.max_storage_gb = 0.9 / 1024.0;

        let pruned =
            super::enforce_storage_cap_for_cfg(&cfg, &[new_clip.as_path(), active_rec.as_path()]);
        assert_eq!(pruned, 1);
        assert!(active_rec.exists());
        assert!(new_clip.exists());
        assert!(!older_clip.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_ptt_controller_activates_only_for_ptt_or_ptm_with_mic_and_valid_key() {
        let mut cfg = super::Config::default();
        cfg.hotkeys.ptt = "F24".into();
        assert!(!super::CliPttController::new(&cfg).is_active());

        cfg.audio.enabled = true;
        cfg.audio.device = "USB Mic".into();
        assert!(!super::CliPttController::new(&cfg).is_active());

        cfg.audio.mic_key_mode = super::config::MicKeyMode::PushToTalk;
        cfg.hotkeys.ptt = "invalid_key_name".into();
        assert!(!super::CliPttController::new(&cfg).is_active());

        cfg.hotkeys.ptt = "F24".into();
        let mut ptt = super::CliPttController::new(&cfg);
        assert!(ptt.is_active());
        let now = std::time::Instant::now();
        assert_eq!(ptt.evaluate_pressed(false, now), Some(true));
        assert_eq!(ptt.evaluate_pressed(false, now), None);

        cfg.audio.mic_key_mode = super::config::MicKeyMode::PushToMute;
        let mut ptm = super::CliPttController::new(&cfg);
        assert!(ptm.is_active());
        assert_eq!(ptm.evaluate_pressed(false, now), Some(false));
        assert_eq!(ptm.evaluate_pressed(true, now), Some(true));
    }

    #[test]
    fn validate_stream_config_rejects_whitespace_in_stream_key() {
        let mut cfg = super::Config::default();
        cfg.stream.rtmp_url = "rtmp://live.twitch.tv/app".into();
        cfg.stream.key = "live_123 456".into();
        assert!(super::validate_stream_config(&cfg).is_err());

        cfg.stream.key = "live_123\n456".into();
        assert!(super::validate_stream_config(&cfg).is_err());

        cfg.stream.key = "  live_123456  ".into();
        assert!(super::validate_stream_config(&cfg).is_ok());
    }

    #[test]
    fn should_attach_console_args_handles_dangling_config_flag() {
        assert!(super::should_attach_console_args(["-c"].into_iter()));
        assert!(super::should_attach_console_args(["--config"].into_iter()));
        assert!(!super::should_attach_console_args(["-c", "rec.toml", "gui"].into_iter()));
        assert!(super::should_attach_console_args(["-c", "rec.toml", "record"].into_iter()));
    }
}
