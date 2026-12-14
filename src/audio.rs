use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct LoopbackPipe {
    pub input_url: String,
    peak_bits: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackPipe {
    pub fn peak_db(&self) -> f32 {
        let amp = f32::from_bits(self.peak_bits.load(Ordering::Relaxed));
        if amp <= 1e-3 {
            -60.0
        } else {
            (20.0 * amp.log10()).clamp(-60.0, 0.0)
        }
    }
    /// Start a loopback-only TCP audio stream + WASAPI loopback thread that
    /// sends 48 kHz stereo f32le PCM to FFmpeg.
    #[cfg(windows)]
    pub fn start() -> Result<Self, String> {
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
                        eprintln!("audio loopback accept error: {e}");
                        return;
                    }
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_nodelay(true);
            if let Err(e) = stream_loopback_to_writer(&mut stream, &stop_ref, &peak_ref) {
                eprintln!("wasapi loopback ended: {e}");
            }
        });

        Ok(Self {
            input_url,
            peak_bits,
            stop,
            handle: Some(handle),
        })
    }

    #[cfg(not(windows))]
    pub fn start() -> Result<Self, String> {
        Err("WASAPI loopback is only supported on Windows".into())
    }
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
fn stream_loopback_to_writer<W: Write>(
    writer: &mut W,
    stop: &AtomicBool,
    peak_bits: &AtomicU32,
) -> Result<(), String> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    let _ = wasapi::initialize_mta();

    let enumerator = DeviceEnumerator::new().map_err(|e| format!("DeviceEnumerator: {e}"))?;
    let device = enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| format!("get_default_device: {e}"))?;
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

    let bytes_per_frame = desired_format.get_blockalign() as usize; // 8 bytes (2 * f32)
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(48000 * bytes_per_frame);
    let mut last_write = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        if let Err(e) = capture_client.read_from_device_to_deque(&mut queue) {
            let _ = audio_client.stop_stream();
            return Err(format!("audio capture read failed: {e}"));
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
            peak_bits.store(max_amp.to_bits(), Ordering::Relaxed);
            if !write_chunk(writer, &chunk, stop) {
                break;
            }
            last_write = Instant::now();
        } else if last_write.elapsed() > Duration::from_secs(1) {
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            last_write = Instant::now();
            thread::sleep(Duration::from_millis(5));
        } else {
            let elapsed_ms = last_write.elapsed().as_millis().min(200) as usize;
            if elapsed_ms >= 10 {
                peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                let silence = vec![0u8; elapsed_ms * 48 * bytes_per_frame];
                if !write_chunk(writer, &silence, stop) {
                    break;
                }
                last_write += Duration::from_millis(elapsed_ms as u64);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    let _ = audio_client.stop_stream();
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
