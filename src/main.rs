#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod compress;
mod config;
mod ffmpeg;
mod gui;
mod hotkeys;
mod instance;
mod replay;
mod telemetry;
mod tray;
mod windows_enum;

use chrono::Local;
use clap::{Parser, Subcommand};
use config::Config;
use ffmpeg::{FfmpegProcess, RunMode};
use hotkeys::{HotkeyEvent, HotkeyListener};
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
    /// Print the exact FFmpeg command line that would be run for recording
    DryRun,
    /// Stream to RTMP endpoint configured in rec.toml
    Stream,
    /// Idle listener: toggle recording with start_stop hotkey
    Watch,
    /// List available DirectShow audio/video devices
    Devices,
    /// Write default rec.toml if it does not exist
    Init,
}

fn main() {
    #[cfg(all(windows, not(debug_assertions)))]
    if std::env::args_os().len() > 1 {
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
        return ffmpeg::print_dshow_devices().map_err(|e| format!("failed to list devices: {e}"));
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
            let path = replay::save_clip(
                &cfg.resolve_dir(&cfg.output.replay_dir),
                &target_clip_dir,
                cfg.output.replay_buffer_seconds,
                cfg.output.replay_segment_seconds,
                prefix.as_deref(),
            )?;
            println!("saved clip -> {}", path.display());
            let pruned = replay::enforce_storage_cap(
                &cfg.resolve_dir(&cfg.output.record_dir),
                &cfg.resolve_dir(&cfg.output.clip_dir),
                cfg.output.max_storage_gb,
            );
            if pruned > 0 {
                println!("pruned {pruned} old file(s) for storage cap");
            }
            Ok(())
        }
        Commands::Screenshot { out } => {
            let path = ffmpeg::take_screenshot(&cfg, out)?;
            println!("saved screenshot -> {}", path.display());
            Ok(())
        }
        Commands::DryRun => {
            println!("{}", ffmpeg::format_command_preview(&cfg));
            Ok(())
        }
        Commands::Stream => run_stream(&cfg, &stop_flag),
        Commands::Watch => run_watch(&cfg, &stop_flag),
        Commands::Gui { .. } | Commands::Devices | Commands::Init => unreachable!(),
    }
}

fn resolve_clip_target(cfg: &Config) -> (PathBuf, Option<String>) {
    let base_clip_dir = cfg.resolve_dir(&cfg.output.clip_dir);
    let slug = if cfg.output.auto_name_by_app || cfg.output.auto_folder_by_app {
        windows_enum::foreground_app_slug()
    } else {
        None
    };
    let dir = if cfg.output.auto_folder_by_app {
        slug.as_ref()
            .map(|s| base_clip_dir.join(s))
            .unwrap_or(base_clip_dir)
    } else {
        base_clip_dir
    };
    let prefix = if cfg.output.auto_name_by_app {
        slug
    } else {
        None
    };
    (dir, prefix)
}

fn make_recording_path(cfg: &Config) -> Result<PathBuf, String> {
    let slug = if cfg.output.auto_name_by_app || cfg.output.auto_folder_by_app {
        windows_enum::foreground_app_slug()
    } else {
        None
    };
    let mut dir = cfg.resolve_dir(&cfg.output.record_dir);
    if cfg.output.auto_folder_by_app {
        if let Some(s) = &slug {
            dir = dir.join(s);
        }
    }
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
    let prefix = if cfg.output.auto_name_by_app {
        slug.as_deref().map(|s| format!("{s}_")).unwrap_or_default()
    } else {
        String::new()
    };
    let mut path = dir.join(format!("{prefix}{stamp}.mkv"));
    let mut suffix = 1u32;
    while path.exists() {
        path = dir.join(format!("{prefix}{stamp}_{suffix}.mkv"));
        suffix += 1;
    }
    Ok(path)
}

fn append_bookmark(active_mkv: &Path, out_time_ms: u64) -> Result<String, String> {
    use std::io::Write;
    let total_ms = out_time_ms;
    let hours = total_ms / 3_600_000;
    let mins = (total_ms % 3_600_000) / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    let ts = format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}");
    let stem = active_mkv
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let parent = active_mkv.parent().unwrap_or_else(|| Path::new("."));
    let sidecar = parent.join(format!("{stem}_bookmarks.txt"));
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&sidecar)
        .map_err(|e| format!("failed to open {}: {e}", sidecar.display()))?;
    writeln!(file, "{ts}").map_err(|e| format!("failed to write bookmark: {e}"))?;
    Ok(ts)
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

    println!("recording -> {}", output_path.display());
    let mut proc = FfmpegProcess::spawn(
        cfg,
        RunMode::Record {
            output_path: output_path.clone(),
        },
    )
    .map_err(|e| format!("failed to start ffmpeg: {e}"))?;

    let hotkeys = HotkeyListener::start(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        &cfg.hotkeys.bookmark,
        &cfg.hotkeys.mute_mic,
    )
    .ok();
    if let Some(hk) = &hotkeys {
        for w in &hk.warnings {
            eprintln!("hotkey warning: {w}");
        }
    }
    let mut telemetry = TelemetryMonitor::new();
    let deadline = duration.map(|s| Instant::now() + Duration::from_secs(s));
    let mut last_print = Instant::now();
    let mut pending_clip_at: Option<Instant> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(limit) = deadline {
            if Instant::now() >= limit {
                break;
            }
        }
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            if !status.success() {
                for line in proc.stderr_tail() {
                    eprintln!("ffmpeg: {line}");
                }
                return Err(format!("ffmpeg exited unexpectedly ({status})"));
            }
            return Ok(());
        }
        if last_print.elapsed() >= Duration::from_millis(500) {
            let t = telemetry.sample(Some(proc.pid()));
            let line = format!(
                "{} | CPU {:>4.1}% | FF {:.0} MB",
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
                        let ms = proc.stats().out_time_ms;
                        match append_bookmark(&output_path, ms) {
                            Ok(ts) => println!("\nbookmarked {ts}"),
                            Err(e) => eprintln!("\nbookmark failed: {e}"),
                        }
                    }
                    HotkeyEvent::MuteMic => {}
                    HotkeyEvent::SaveClip => {
                        let delay = cfg.output.post_clip_seconds;
                        if delay == 0 {
                            let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                            match replay::save_clip_from_recording(
                                &output_path,
                                &target_clip_dir,
                                cfg.output.replay_buffer_seconds,
                                Some(proc.stats().out_time_ms),
                                prefix.as_deref(),
                            ) {
                                Ok(path) => {
                                    println!("\nsaved clip -> {}", path.display());
                                    let pruned = replay::enforce_storage_cap(
                                        &cfg.resolve_dir(&cfg.output.record_dir),
                                        &cfg.resolve_dir(&cfg.output.clip_dir),
                                        cfg.output.max_storage_gb,
                                    );
                                    if pruned > 0 {
                                        println!("pruned {pruned} old file(s) for storage cap");
                                    }
                                }
                                Err(e) => eprintln!("\nclip save failed: {e}"),
                            }
                        } else {
                            pending_clip_at =
                                Some(Instant::now() + Duration::from_secs(delay as u64));
                            println!("\nclip queued — capturing {delay}s more...");
                        }
                    }
                }
            }
            if stop_now {
                break;
            }
        }
        if let Some(clip_due) = pending_clip_at {
            if Instant::now() >= clip_due {
                pending_clip_at = None;
                let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                match replay::save_clip_from_recording(
                    &output_path,
                    &target_clip_dir,
                    cfg.output.replay_buffer_seconds,
                    Some(proc.stats().out_time_ms),
                    prefix.as_deref(),
                ) {
                    Ok(path) => {
                        println!("\nsaved clip -> {}", path.display());
                        let pruned = replay::enforce_storage_cap(
                            &cfg.resolve_dir(&cfg.output.record_dir),
                            &cfg.resolve_dir(&cfg.output.clip_dir),
                            cfg.output.max_storage_gb,
                        );
                        if pruned > 0 {
                            println!("pruned {pruned} old file(s) for storage cap");
                        }
                    }
                    Err(e) => eprintln!("\nclip save failed: {e}"),
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    println!("\nstopping recording...");
    proc.stop(Duration::from_secs(5))
        .map_err(|e| format!("failed to stop ffmpeg: {e}"))?;
    println!("saved {}", output_path.display());
    let pruned = replay::enforce_storage_cap(
        &cfg.resolve_dir(&cfg.output.record_dir),
        &cfg.resolve_dir(&cfg.output.clip_dir),
        cfg.output.max_storage_gb,
    );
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
    let _daemon_guard = instance::SingleInstance::acquire("Local\\RecCliDaemonMutex", "")?
        .ok_or_else(|| "another rec replay/watch daemon is already running".to_string())?;
    let replay_dir = cfg.resolve_dir(&cfg.output.replay_dir);
    let clip_dir = cfg.resolve_dir(&cfg.output.clip_dir);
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

    let hotkeys = HotkeyListener::start(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        &cfg.hotkeys.bookmark,
        &cfg.hotkeys.mute_mic,
    )?;
    for w in &hotkeys.warnings {
        eprintln!("hotkey warning: {w}");
    }
    println!(
        "replay buffer active ({}s). Press {} to save clip, Ctrl+C to quit.",
        cfg.output.replay_buffer_seconds, cfg.hotkeys.save_clip
    );

    let mut proc = FfmpegProcess::spawn(cfg, mode.clone())
        .map_err(|e| format!("failed to start ffmpeg: {e}"))?;
    let mut last_print = Instant::now();
    let mut spawned_at = Instant::now();
    let mut fast_failures = 0u32;
    let mut pending_clip_at: Option<Instant> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            for line in proc.stderr_tail() {
                eprintln!("ffmpeg: {line}");
            }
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
            proc = FfmpegProcess::spawn(cfg, mode.clone())
                .map_err(|e| format!("failed to restart ffmpeg: {e}"))?;
            spawned_at = Instant::now();
        }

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
                                let pruned = replay::enforce_storage_cap(
                                    &cfg.resolve_dir(&cfg.output.record_dir),
                                    &clip_dir,
                                    cfg.output.max_storage_gb,
                                );
                                if pruned > 0 {
                                    println!("pruned {pruned} old file(s) for storage cap");
                                }
                            }
                            Err(e) => eprintln!("clip save failed: {e}"),
                        }
                    } else {
                        pending_clip_at = Some(Instant::now() + Duration::from_secs(delay as u64));
                        println!("\nclip queued — capturing {delay}s more...");
                    }
                }
                HotkeyEvent::StartStop => {
                    println!("\nstopping replay buffer...");
                    let _ = proc.stop(Duration::from_secs(5));
                    return Ok(());
                }
                HotkeyEvent::Screenshot => match ffmpeg::take_screenshot(cfg, None) {
                    Ok(path) => println!("\nsaved screenshot -> {}", path.display()),
                    Err(e) => eprintln!("\nscreenshot failed: {e}"),
                },
                HotkeyEvent::Bookmark | HotkeyEvent::MuteMic => {}
            }
        }
        if let Some(deadline) = pending_clip_at {
            if Instant::now() >= deadline {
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
                        let pruned = replay::enforce_storage_cap(
                            &cfg.resolve_dir(&cfg.output.record_dir),
                            &clip_dir,
                            cfg.output.max_storage_gb,
                        );
                        if pruned > 0 {
                            println!("pruned {pruned} old file(s) for storage cap");
                        }
                    }
                    Err(e) => eprintln!("clip save failed: {e}"),
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    println!();
    let _ = proc.stop(Duration::from_secs(5));
    Ok(())
}

fn run_stream(cfg: &Config, stop_flag: &AtomicBool) -> Result<(), String> {
    if cfg.stream.key.trim().is_empty() {
        return Err("stream.key in rec.toml is empty".into());
    }
    let target = format!(
        "{}/{}",
        cfg.stream.rtmp_url.trim_end_matches('/'),
        cfg.stream.key.trim()
    );
    println!("streaming to {}", cfg.stream.rtmp_url);

    let mut proc = FfmpegProcess::spawn(
        cfg,
        RunMode::Stream {
            rtmp_target: target,
        },
    )
    .map_err(|e| format!("failed to start ffmpeg: {e}"))?;
    let mut last_print = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
            println!();
            for line in proc.stderr_tail() {
                let safe = config::redact_secret(&line, &cfg.stream.key);
                eprintln!("ffmpeg: {safe}");
            }
            return Err(format!("stream ended ({status})"));
        }
        if last_print.elapsed() >= Duration::from_millis(500) {
            print_status(&proc.stats().format_line("LIVE"));
            last_print = Instant::now();
        }
        thread::sleep(Duration::from_millis(100));
    }

    println!("\nstopping stream...");
    proc.stop(Duration::from_secs(5))
        .map_err(|e| format!("failed to stop ffmpeg: {e}"))?;
    Ok(())
}

fn run_watch(cfg: &Config, stop_flag: &AtomicBool) -> Result<(), String> {
    let _daemon_guard = instance::SingleInstance::acquire("Local\\RecCliDaemonMutex", "")?
        .ok_or_else(|| "another rec replay/watch daemon is already running".to_string())?;
    let hotkeys = HotkeyListener::start(
        &cfg.hotkeys.start_stop,
        &cfg.hotkeys.save_clip,
        &cfg.hotkeys.screenshot,
        &cfg.hotkeys.bookmark,
        &cfg.hotkeys.mute_mic,
    )?;
    for w in &hotkeys.warnings {
        eprintln!("hotkey warning: {w}");
    }
    println!(
        "watching for hotkey {} (Ctrl+C to quit)...",
        cfg.hotkeys.start_stop
    );

    let mut active: Option<(FfmpegProcess, PathBuf)> = None;
    let mut pending_clip_at: Option<Instant> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        if let Some((proc, path)) = active.as_mut() {
            if let Some(status) = proc.try_wait().map_err(|e| e.to_string())? {
                for line in proc.stderr_tail() {
                    eprintln!("ffmpeg: {line}");
                }
                eprintln!("recording {} ended ({status})", path.display());
                active = None;
                pending_clip_at = None;
            }
        }

        while let Ok(ev) = hotkeys.rx.try_recv() {
            match ev {
                HotkeyEvent::StartStop => {
                    if let Some((mut proc, path)) = active.take() {
                        pending_clip_at = None;
                        println!("stopping recording...");
                        let _ = proc.stop(Duration::from_secs(5));
                        println!("saved {}", path.display());
                        let pruned = replay::enforce_storage_cap(
                            &cfg.resolve_dir(&cfg.output.record_dir),
                            &cfg.resolve_dir(&cfg.output.clip_dir),
                            cfg.output.max_storage_gb,
                        );
                        if pruned > 0 {
                            println!("pruned {pruned} old file(s) for storage cap");
                        }
                    } else {
                        let path = make_recording_path(cfg)?;
                        println!("recording -> {}", path.display());
                        let proc = FfmpegProcess::spawn(
                            cfg,
                            RunMode::Record {
                                output_path: path.clone(),
                            },
                        )
                        .map_err(|e| format!("failed to start ffmpeg: {e}"))?;
                        active = Some((proc, path));
                    }
                }
                HotkeyEvent::Screenshot => match ffmpeg::take_screenshot(cfg, None) {
                    Ok(path) => println!("saved screenshot -> {}", path.display()),
                    Err(e) => eprintln!("screenshot failed: {e}"),
                },
                HotkeyEvent::Bookmark => {
                    if let Some((proc, path)) = &active {
                        match append_bookmark(path, proc.stats().out_time_ms) {
                            Ok(ts) => println!("bookmarked {ts}"),
                            Err(e) => eprintln!("bookmark failed: {e}"),
                        }
                    }
                }
                HotkeyEvent::MuteMic => {}
                HotkeyEvent::SaveClip => {
                    if active.is_some() {
                        let delay = cfg.output.post_clip_seconds;
                        if delay == 0 {
                            if let Some((proc, path)) = &active {
                                let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                                match replay::save_clip_from_recording(
                                    path,
                                    &target_clip_dir,
                                    cfg.output.replay_buffer_seconds,
                                    Some(proc.stats().out_time_ms),
                                    prefix.as_deref(),
                                ) {
                                    Ok(clip_path) => {
                                        println!("saved clip -> {}", clip_path.display());
                                        let pruned = replay::enforce_storage_cap(
                                            &cfg.resolve_dir(&cfg.output.record_dir),
                                            &cfg.resolve_dir(&cfg.output.clip_dir),
                                            cfg.output.max_storage_gb,
                                        );
                                        if pruned > 0 {
                                            println!("pruned {pruned} old file(s) for storage cap");
                                        }
                                    }
                                    Err(e) => eprintln!("clip save failed: {e}"),
                                }
                            }
                        } else {
                            pending_clip_at =
                                Some(Instant::now() + Duration::from_secs(delay as u64));
                            println!("clip queued — capturing {delay}s more...");
                        }
                    }
                }
            }
        }
        if let Some(clip_due) = pending_clip_at {
            if Instant::now() >= clip_due {
                pending_clip_at = None;
                if let Some((proc, path)) = &active {
                    let (target_clip_dir, prefix) = resolve_clip_target(cfg);
                    match replay::save_clip_from_recording(
                        path,
                        &target_clip_dir,
                        cfg.output.replay_buffer_seconds,
                        Some(proc.stats().out_time_ms),
                        prefix.as_deref(),
                    ) {
                        Ok(clip_path) => {
                            println!("saved clip -> {}", clip_path.display());
                            let pruned = replay::enforce_storage_cap(
                                &cfg.resolve_dir(&cfg.output.record_dir),
                                &cfg.resolve_dir(&cfg.output.clip_dir),
                                cfg.output.max_storage_gb,
                            );
                            if pruned > 0 {
                                println!("pruned {pruned} old file(s) for storage cap");
                            }
                        }
                        Err(e) => eprintln!("clip save failed: {e}"),
                    }
                }
            }
        }

        thread::sleep(Duration::from_millis(100));
    }

    if let Some((mut proc, path)) = active {
        let _ = proc.stop(Duration::from_secs(5));
        println!("saved {}", path.display());
        let pruned = replay::enforce_storage_cap(
            &cfg.resolve_dir(&cfg.output.record_dir),
            &cfg.resolve_dir(&cfg.output.clip_dir),
            cfg.output.max_storage_gb,
        );
        if pruned > 0 {
            println!("pruned {pruned} old file(s) for storage cap");
        }
    }
    Ok(())
}
