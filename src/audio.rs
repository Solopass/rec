use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct LoopbackPipe {
    pub input_url: String,
    peak_bits: Arc<AtomicU32>,
    last_error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackPipe {
    /// Read the peak amplitude since the last call and decay it so transients
    /// are never missed between UI repaints.
    pub fn take_peak_db(&self) -> f32 {
        let mut cur = self.peak_bits.load(Ordering::Relaxed);
        loop {
            let amp = f32::from_bits(cur);
            let decayed = (amp * 0.5).to_bits();
            match self.peak_bits.compare_exchange_weak(
                cur,
                decayed,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return if amp <= 1e-3 {
                        -60.0
                    } else {
                        (20.0 * amp.log10()).clamp(-60.0, 0.0)
                    };
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn take_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|mut g| g.take())
    }

    /// Start a loopback-only TCP audio stream + WASAPI loopback thread that
    /// sends 48 kHz stereo f32le PCM to FFmpeg.
    #[cfg(windows)]
    pub fn start_for_device(device_name: Option<String>) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("failed to bind audio loopback socket: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read local_addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;

        let input_url = format!("tcp://127.0.0.1:{}", addr.port());
        let peak_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let peak_ref = Arc::clone(&peak_bits);
        let last_error = Arc::new(Mutex::new(None));
        let err_ref = Arc::clone(&last_error);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut stream = loop {
                if stop_ref.load(Ordering::SeqCst) {
                    return;
                }
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => {
                        if let Ok(mut g) = err_ref.lock() {
                            *g = Some(format!("audio loopback accept error: {e}"));
                        }
                        return;
                    }
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_nodelay(true);
            if let Err(e) = stream_loopback_to_writer(
                &mut stream,
                &stop_ref,
                &peak_ref,
                &err_ref,
                device_name.as_deref(),
            ) {
                if !stop_ref.load(Ordering::SeqCst) {
                    if let Ok(mut g) = err_ref.lock() {
                        *g = Some(format!("wasapi loopback error: {e}"));
                    }
                }
            }
        });

        Ok(Self {
            input_url,
            peak_bits,
            last_error,
            stop,
            handle: Some(handle),
        })
    }

    #[cfg(not(windows))]
    pub fn start_for_device(_device_name: Option<String>) -> Result<Self, String> {
        Err("WASAPI loopback is only supported on Windows".into())
    }
}

/// List active Windows playback (render) device names for the desktop audio picker.
#[cfg(windows)]
pub fn list_playback_devices() -> Vec<String> {
    use wasapi::{DeviceEnumerator, Direction};
    let _ = wasapi::initialize_mta();
    let Ok(enumerator) = DeviceEnumerator::new() else {
        return Vec::new();
    };
    let Ok(col) = enumerator.get_device_collection(Direction::Render) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let count = col.get_nbr_devices().unwrap_or(0);
    for i in 0..count {
        if let Ok(dev) = col.get_device_at_index(i) {
            if let Ok(name) = dev.get_friendlyname() {
                if !name.trim().is_empty() {
                    names.push(name);
                }
            }
        }
    }
    names
}

#[cfg(not(windows))]
pub fn list_playback_devices() -> Vec<String> {
    Vec::new()
}

impl Drop for LoopbackPipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(windows)]
fn update_peak_max(peak_bits: &AtomicU32, amp: f32) {
    let mut cur = peak_bits.load(Ordering::Relaxed);
    loop {
        let cur_amp = f32::from_bits(cur);
        if amp <= cur_amp {
            break;
        }
        match peak_bits.compare_exchange_weak(
            cur,
            amp.to_bits(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

#[cfg(windows)]
struct ActiveWasapi {
    audio_client: wasapi::AudioClient,
    capture_client: wasapi::AudioCaptureClient,
    bytes_per_frame: usize,
}

#[cfg(windows)]
fn open_loopback_device(target_name: Option<&str>) -> Result<ActiveWasapi, String> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    let enumerator = DeviceEnumerator::new().map_err(|e| format!("DeviceEnumerator: {e}"))?;
    let mut chosen = None;
    if let Some(wanted) = target_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(col) = enumerator.get_device_collection(Direction::Render) {
            let count = col.get_nbr_devices().unwrap_or(0);
            for i in 0..count {
                if let Ok(dev) = col.get_device_at_index(i) {
                    if dev.get_friendlyname().ok().as_deref() == Some(wanted) {
                        chosen = Some(dev);
                        break;
                    }
                }
            }
        }
    }
    let device = match chosen {
        Some(d) => d,
        None => enumerator
            .get_default_device(Direction::Render)
            .map_err(|e| format!("get_default_device: {e}"))?,
    };
    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("get_iaudioclient: {e}"))?;

    let desired_format = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
    let (_def_time, min_time) = audio_client
        .get_device_period()
        .map_err(|e| format!("get_device_period: {e}"))?;
    let mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: min_time.max(200_000),
    };
    audio_client
        .initialize_client(&desired_format, Direction::Capture, mode, None)
        .map_err(|e| format!("initialize_client: {e}"))?;

    let capture_client = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("get_audiocaptureclient: {e}"))?;
    audio_client
        .start_stream()
        .map_err(|e| format!("start_stream: {e}"))?;

    let bytes_per_frame = desired_format.get_blockalign() as usize;
    Ok(ActiveWasapi {
        audio_client,
        capture_client,
        bytes_per_frame,
    })
}

#[cfg(windows)]
fn stream_loopback_to_writer<W: Write>(
    writer: &mut W,
    stop: &AtomicBool,
    peak_bits: &AtomicU32,
    last_error: &Mutex<Option<String>>,
    target_name: Option<&str>,
) -> Result<(), String> {
    let _ = wasapi::initialize_mta();

    let mut active = open_loopback_device(target_name)?;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(48000 * active.bytes_per_frame);
    let mut stream_start = Instant::now();
    let mut frames_sent: u64 = 0;

    'outer: while !stop.load(Ordering::SeqCst) {
        if let Err(e) = active.capture_client.read_from_device_to_deque(&mut queue) {
            let _ = active.audio_client.stop_stream();
            if let Ok(mut g) = last_error.lock() {
                *g = Some(format!("audio device lost ({e}) — reconnecting..."));
            }
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            let retry_deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                // Keep feeding paced silence so FFmpeg's audio stream stays alive during switch.
                let target_frames = (stream_start.elapsed().as_secs_f64() * 48_000.0) as u64;
                let behind = target_frames.saturating_sub(frames_sent);
                if behind > 48_000 {
                    stream_start = Instant::now();
                    frames_sent = 0;
                } else if behind >= 480 {
                    let emit_frames = behind.min(9_600) as usize;
                    let silence = vec![0u8; emit_frames * active.bytes_per_frame];
                    if !write_chunk(writer, &silence, stop) {
                        break 'outer;
                    }
                    frames_sent += emit_frames as u64;
                }

                if let Ok(new_dev) = open_loopback_device(target_name) {
                    active = new_dev;
                    queue.clear();
                    if let Ok(mut g) = last_error.lock() {
                        *g = Some("audio device reconnected".into());
                    }
                    continue 'outer;
                }
                if Instant::now() >= retry_deadline {
                    return Err(format!("audio capture read failed: {e}"));
                }
                thread::sleep(Duration::from_millis(150));
            }
        }

        if !queue.is_empty() {
            let chunk: Vec<u8> = queue.drain(..).collect();
            let mut max_amp: f32 = 0.0;
            for frame in chunk.chunks_exact(4) {
                let s = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]).abs();
                if s > max_amp {
                    max_amp = s;
                }
            }
            update_peak_max(peak_bits, max_amp);
            if !write_chunk(writer, &chunk, stop) {
                break;
            }
            frames_sent += (chunk.len() / active.bytes_per_frame) as u64;
        } else {
            let target_frames = (stream_start.elapsed().as_secs_f64() * 48_000.0) as u64;
            let behind = target_frames.saturating_sub(frames_sent);
            if behind > 48_000 {
                // Re-anchor after system sleep or long stall rather than bursting silence.
                stream_start = Instant::now();
                frames_sent = 0;
                thread::sleep(Duration::from_millis(5));
            } else if behind >= 480 {
                let emit_frames = behind.min(9_600) as usize;
                let silence = vec![0u8; emit_frames * active.bytes_per_frame];
                if !write_chunk(writer, &silence, stop) {
                    break;
                }
                frames_sent += emit_frames as u64;
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    let _ = active.audio_client.stop_stream();
    Ok(())
}

#[cfg(windows)]
fn write_chunk<W: Write>(writer: &mut W, data: &[u8], stop: &AtomicBool) -> bool {
    let mut offset = 0;
    while offset < data.len() {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match writer.write(&data[offset..]) {
            Ok(0) => return false,
            Ok(n) => offset += n,
            Err(ref e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return false,
        }
    }
    true
}
