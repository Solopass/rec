use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub sys_cpu_pct: f32,
    pub sys_mem_used_gb: f64,
    pub sys_mem_total_gb: f64,
    pub rec_cpu_pct: f32,
    pub rec_mem_mb: f64,
    pub ffmpeg_cpu_pct: f32,
    pub ffmpeg_mem_mb: f64,
    pub gpu_3d_pct: f64,
    pub gpu_vcn_pct: f64,
    pub gpu_vram_gb: f64,
}

pub struct TelemetryMonitor {
    sys: System,
    watch_sys: System,
    self_pid: Pid,
    #[cfg(windows)]
    gpu_pdh: Option<GpuPdh>,
}

impl TelemetryMonitor {
    pub fn new() -> Self {
        let mut sys = System::new().expect("failed to initialize sysinfo::System");
        let watch_sys = System::new().expect("failed to initialize sysinfo::System");
        let self_pid = Pid::from_u32(std::process::id());
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[self_pid]),
            true,
            ProcessRefreshKind::everything(),
        );
        Self {
            sys,
            watch_sys,
            self_pid,
            #[cfg(windows)]
            gpu_pdh: GpuPdh::new(),
        }
    }

    pub fn sample(&mut self, ffmpeg_pid: Option<u32>) -> TelemetrySnapshot {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();

        let mut pids = vec![self.self_pid];
        let ff_pid = ffmpeg_pid.map(Pid::from_u32);
        if let Some(p) = ff_pid {
            pids.push(p);
        }
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::everything(),
        );

        let cpu_count = self.sys.cpus().len().max(1) as f32;
        let (rec_cpu_pct, rec_mem_mb) = self
            .sys
            .process(self.self_pid)
            .map(|p| {
                (
                    p.cpu_usage() / cpu_count,
                    p.memory() as f64 / (1024.0 * 1024.0),
                )
            })
            .unwrap_or((0.0, 0.0));

        let (ffmpeg_cpu_pct, ffmpeg_mem_mb) = ff_pid
            .and_then(|p| self.sys.process(p))
            .map(|p| {
                (
                    p.cpu_usage() / cpu_count,
                    p.memory() as f64 / (1024.0 * 1024.0),
                )
            })
            .unwrap_or((0.0, 0.0));

        #[cfg(windows)]
        let (gpu_3d_pct, gpu_vcn_pct, gpu_vram_gb) = self
            .gpu_pdh
            .as_mut()
            .map(|p| p.sample())
            .unwrap_or((0.0, 0.0, 0.0));
        #[cfg(not(windows))]
        let (gpu_3d_pct, gpu_vcn_pct, gpu_vram_gb) = (0.0, 0.0, 0.0);

        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        TelemetrySnapshot {
            sys_cpu_pct: self.sys.global_cpu_usage(),
            sys_mem_used_gb: self.sys.used_memory() as f64 / GB,
            sys_mem_total_gb: self.sys.total_memory() as f64 / GB,
            rec_cpu_pct,
            rec_mem_mb,
            ffmpeg_cpu_pct,
            ffmpeg_mem_mb,
            gpu_3d_pct,
            gpu_vcn_pct,
            gpu_vram_gb,
        }
    }

    /// Return true if any executable name in `exes` is currently running.
    pub fn any_process_running(&mut self, exes: &[String]) -> bool {
        if exes.is_empty() {
            return false;
        }
        self.watch_sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        self.watch_sys.processes().values().any(|proc_| {
            let name = proc_.name().to_string_lossy();
            exes.iter().any(|w| {
                let w = w.trim();
                if w.is_empty() {
                    return false;
                }
                if name.eq_ignore_ascii_case(w) {
                    return true;
                }
                !w.to_ascii_lowercase().ends_with(".exe")
                    && name.eq_ignore_ascii_case(&format!("{w}.exe"))
            })
        })
    }
}

#[cfg(windows)]
struct GpuPdh {
    query: isize,
    c_3d: isize,
    c_vcn: [isize; 3],
    c_vram: isize,
}

#[cfg(windows)]
impl GpuPdh {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Performance::{
            PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW,
        };

        unsafe {
            let mut query: isize = 0;
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let p_3d = wide(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
            let p_vcn_enc = wide(r"\GPU Engine(*engtype_VideoEncode)\Utilization Percentage");
            let p_vcn_codec = wide(r"\GPU Engine(*engtype_VideoCodec)\Utilization Percentage");
            let p_vcn_eng =
                wide(r"\GPU Engine(*engtype_Video Codec Engine)\Utilization Percentage");
            let p_vram = wide(r"\GPU Adapter Memory(*)\Dedicated Usage");

            let mut c_3d: isize = 0;
            let mut c_vcn = [0isize; 3];
            let mut c_vram: isize = 0;

            let ok1 = PdhAddEnglishCounterW(query, p_3d.as_ptr(), 0, &mut c_3d) == 0;
            let ok2 = (PdhAddEnglishCounterW(query, p_vcn_enc.as_ptr(), 0, &mut c_vcn[0]) == 0)
                | (PdhAddEnglishCounterW(query, p_vcn_codec.as_ptr(), 0, &mut c_vcn[1]) == 0)
                | (PdhAddEnglishCounterW(query, p_vcn_eng.as_ptr(), 0, &mut c_vcn[2]) == 0);
            let ok3 = PdhAddEnglishCounterW(query, p_vram.as_ptr(), 0, &mut c_vram) == 0;

            if !ok1 && !ok2 && !ok3 {
                PdhCloseQuery(query);
                return None;
            }

            // Prime the first sample so rate counters have a baseline.
            PdhCollectQueryData(query);
            Some(Self {
                query,
                c_3d,
                c_vcn,
                c_vram,
            })
        }
    }

    fn sample(&mut self) -> (f64, f64, f64) {
        use windows_sys::Win32::System::Performance::PdhCollectQueryData;
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (0.0, 0.0, 0.0);
            }
            let g3d = sum_counter_array(self.c_3d).clamp(0.0, 100.0);
            let mut vcn: f64 = 0.0;
            for &c in &self.c_vcn {
                vcn = vcn.max(sum_counter_array(c).clamp(0.0, 100.0));
            }
            let vram_bytes = max_counter_array(self.c_vram);
            (g3d, vcn, vram_bytes / (1024.0 * 1024.0 * 1024.0))
        }
    }
}

#[cfg(windows)]
impl Drop for GpuPdh {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Performance::PdhCloseQuery;
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

#[cfg(windows)]
unsafe fn read_counter_values(counter: isize) -> Vec<f64> {
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhGetFormattedCounterArrayW,
    };

    if counter == 0 {
        return Vec::new();
    }

    let mut buf_size: u32 = 0;
    let mut item_count: u32 = 0;
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            std::ptr::null_mut(),
        )
    };
    if status != PDH_MORE_DATA || buf_size == 0 {
        return Vec::new();
    }

    let mut buf = vec![0u64; (buf_size as usize).div_ceil(std::mem::size_of::<u64>())];
    let ptr = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    let status2 = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut buf_size, &mut item_count, ptr)
    };
    if status2 != 0 {
        return Vec::new();
    }

    let items = unsafe { std::slice::from_raw_parts(ptr, item_count as usize) };
    items
        .iter()
        .filter(|it| it.FmtValue.CStatus == 0)
        .map(|it| unsafe { it.FmtValue.Anonymous.doubleValue })
        .collect()
}

#[cfg(windows)]
unsafe fn sum_counter_array(counter: isize) -> f64 {
    unsafe { read_counter_values(counter) }.into_iter().sum()
}

#[cfg(windows)]
unsafe fn max_counter_array(counter: isize) -> f64 {
    unsafe { read_counter_values(counter) }
        .into_iter()
        .fold(0.0_f64, f64::max)
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
