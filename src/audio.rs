use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct LoopbackPipe {
    pub input_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackPipe {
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
            let _ = stream.set_nodelay(true);
            if let Err(e) = stream_loopback_to_writer(&mut stream, &stop_ref) {
                eprintln!("wasapi loopback ended: {e}");
            }
        });

        Ok(Self {
            input_url,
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
fn stream_loopback_to_writer<W: Write>(writer: &mut W, stop: &AtomicBool) -> Result<(), String> {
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
    let silence_10ms = vec![0u8; 480 * bytes_per_frame];
    let mut last_write = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        let _ = capture_client.read_from_device_to_deque(&mut queue);

        if !queue.is_empty() {
            let chunk: Vec<u8> = queue.drain(..).collect();
            if writer.write_all(&chunk).is_err() {
                break;
            }
            last_write = Instant::now();
        } else if last_write.elapsed() >= Duration::from_millis(10) {
            if writer.write_all(&silence_10ms).is_err() {
                break;
            }
            last_write = Instant::now();
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }

    let _ = audio_client.stop_stream();
    Ok(())
}
