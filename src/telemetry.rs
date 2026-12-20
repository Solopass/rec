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
    pub audio_silence_frames: u64,
    pub audio_write_retries: u64,
    pub audio_reconnects: u64,
}

impl TelemetrySnapshot {
    pub fn with_audio_stats(mut self, stats: crate::audio::AudioPipeStats) -> Self {
        self.audio_silence_frames = stats.silence_frames;
        self.audio_write_retries = stats.write_retries;
        self.audio_reconnects = stats.reconnects;
        self
    }

    pub fn has_audio_issues(&self) -> bool {
        self.audio_silence_frames > 0 || self.audio_write_retries > 0 || self.audio_reconnects > 0
    }

    pub fn format_audio_label(&self) -> Option<String> {
        if !self.has_audio_issues() {
            return None;
        }
        let mut parts = Vec::with_capacity(3);
        if self.audio_silence_frames > 0 {
            parts.push(format!("sil:{}", self.audio_silence_frames));
        }
        if self.audio_write_retries > 0 {
            parts.push(format!("retry:{}", self.audio_write_retries));
        }
        if self.audio_reconnects > 0 {
            parts.push(format!("rec:{}", self.audio_reconnects));
        }
        Some(format!("Audio: {}", parts.join(" ")))
    }

    pub fn format_audio_suffix(&self) -> Option<String> {
        if !self.has_audio_issues() {
            return None;
        }
        let mut parts = Vec::with_capacity(3);
        if self.audio_silence_frames > 0 {
            parts.push(format!("sil:{}", self.audio_silence_frames));
        }
        if self.audio_write_retries > 0 {
            parts.push(format!("retry:{}", self.audio_write_retries));
        }
        if self.audio_reconnects > 0 {
            parts.push(format!("rec:{}", self.audio_reconnects));
        }
        Some(format!(" | AUD {}", parts.join(" ")))
    }
}

pub struct TelemetryMonitor {
    sys: Option<System>,
    watch_sys: Option<System>,
    self_pid: Pid,
    #[cfg(windows)]
    gpu_pdh: Option<GpuPdh>,
}

impl TelemetryMonitor {
    pub fn new() -> Self {
        let mut sys = System::new().ok();
        let watch_sys = System::new().ok();
        let self_pid = Pid::from_u32(std::process::id());
        if let Some(sys) = sys.as_mut() {
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[self_pid]),
                true,
                ProcessRefreshKind::everything(),
            );
        }
        Self {
            sys,
            watch_sys,
            self_pid,
            #[cfg(windows)]
            gpu_pdh: GpuPdh::new(),
        }
    }

    pub fn sample(&mut self, ffmpeg_pid: Option<u32>) -> TelemetrySnapshot {
        #[cfg(windows)]
        let (gpu_3d_pct, gpu_vcn_pct, gpu_vram_gb) = self
            .gpu_pdh
            .as_mut()
            .map(|p| p.sample())
            .unwrap_or((0.0, 0.0, 0.0));
        #[cfg(not(windows))]
        let (gpu_3d_pct, gpu_vcn_pct, gpu_vram_gb) = (0.0, 0.0, 0.0);

        let Some(sys) = self.sys.as_mut() else {
            return TelemetrySnapshot {
                gpu_3d_pct,
                gpu_vcn_pct,
                gpu_vram_gb,
                ..Default::default()
            };
        };

        sys.refresh_cpu_usage();
        sys.refresh_memory();

        let mut pids = vec![self.self_pid];
        let ff_pid = ffmpeg_pid.map(Pid::from_u32);
        if let Some(p) = ff_pid {
            pids.push(p);
        }
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::everything(),
        );

        let cpu_count = sys.cpus().len().max(1) as f32;
        let (rec_cpu_pct, rec_mem_mb) = sys
            .process(self.self_pid)
            .map(|p| {
                (
                    p.cpu_usage() / cpu_count,
                    p.memory() as f64 / (1024.0 * 1024.0),
                )
            })
            .unwrap_or((0.0, 0.0));

        let (ffmpeg_cpu_pct, ffmpeg_mem_mb) = ff_pid
            .and_then(|p| sys.process(p))
            .map(|p| {
                (
                    p.cpu_usage() / cpu_count,
                    p.memory() as f64 / (1024.0 * 1024.0),
                )
            })
            .unwrap_or((0.0, 0.0));

        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        TelemetrySnapshot {
            sys_cpu_pct: sys.global_cpu_usage(),
            sys_mem_used_gb: sys.used_memory() as f64 / GB,
            sys_mem_total_gb: sys.total_memory() as f64 / GB,
            rec_cpu_pct,
            rec_mem_mb,
            ffmpeg_cpu_pct,
            ffmpeg_mem_mb,
            gpu_3d_pct,
            gpu_vcn_pct,
            gpu_vram_gb,
            audio_silence_frames: 0,
            audio_write_retries: 0,
            audio_reconnects: 0,
        }
    }

    /// Return the first entry in `exes` matching a currently running process.
    pub fn first_matching_exe(&mut self, exes: &[String]) -> Option<String> {
        if exes.is_empty() {
            return None;
        }
        let watch_sys = self.watch_sys.as_mut()?;
        watch_sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        find_first_matching_exe(
            exes,
            watch_sys
                .processes()
                .values()
                .map(|p| p.name().to_string_lossy().into_owned()),
        )
    }

    /// Return true if any executable name in `exes` is currently running.
    pub fn any_process_running(&mut self, exes: &[String]) -> bool {
        self.first_matching_exe(exes).is_some()
    }
}

pub(crate) fn exe_name_matches(proc_name: &str, target: &str) -> bool {
    let w = target.trim();
    if w.is_empty() {
        return false;
    }
    if proc_name.eq_ignore_ascii_case(w) {
        return true;
    }
    !w.to_ascii_lowercase().ends_with(".exe") && proc_name.eq_ignore_ascii_case(&format!("{w}.exe"))
}

pub(crate) fn find_first_matching_exe<I>(exes: &[String], running: I) -> Option<String>
where
    I: IntoIterator<Item = String>,
{
    let names: Vec<String> = running.into_iter().collect();
    exes.iter()
        .find(|w| {
            let trimmed = w.trim();
            !trimmed.is_empty()
                && names
                    .iter()
                    .any(|proc_name| exe_name_matches(proc_name, trimmed))
        })
        .map(|w| w.trim().to_string())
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

            let add_counter = |path: &[u16], out: &mut isize| -> bool {
                if PdhAddEnglishCounterW(query, path.as_ptr(), 0, out) == 0 {
                    true
                } else {
                    *out = 0;
                    false
                }
            };
            let ok1 = add_counter(&p_3d, &mut c_3d);
            let ok2 = add_counter(&p_vcn_enc, &mut c_vcn[0])
                | add_counter(&p_vcn_codec, &mut c_vcn[1])
                | add_counter(&p_vcn_eng, &mut c_vcn[2]);
            let ok3 = add_counter(&p_vram, &mut c_vram);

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
    let mut status2 = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
        )
    };
    if status2 == PDH_MORE_DATA && buf_size > 0 {
        buf.resize((buf_size as usize).div_ceil(std::mem::size_of::<u64>()), 0);
        status2 = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
    }
    if status2 != 0 {
        return Vec::new();
    }

    if !(item_count as usize)
        .checked_mul(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>())
        .is_some_and(|bytes| bytes <= buf.len() * std::mem::size_of::<u64>())
    {
        return Vec::new();
    }
    let ptr = buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W;
    let items = unsafe { std::slice::from_raw_parts(ptr, item_count as usize) };
    items
        .iter()
        .filter(|it| matches!(it.FmtValue.CStatus, 0 | 1))
        .map(|it| unsafe { it.FmtValue.Anonymous.doubleValue })
        .filter(|v| v.is_finite() && *v >= 0.0)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degrades_gracefully_when_sysinfo_unavailable() {
        let mut mon = TelemetryMonitor {
            sys: None,
            watch_sys: None,
            self_pid: Pid::from_u32(std::process::id()),
            #[cfg(windows)]
            gpu_pdh: None,
        };
        let snap = mon.sample(Some(1234));
        assert_eq!(snap.sys_cpu_pct, 0.0);
        assert_eq!(snap.sys_mem_used_gb, 0.0);
        assert_eq!(snap.sys_mem_total_gb, 0.0);
        assert_eq!(snap.rec_cpu_pct, 0.0);
        assert_eq!(snap.rec_mem_mb, 0.0);
        assert_eq!(snap.ffmpeg_cpu_pct, 0.0);
        assert_eq!(snap.ffmpeg_mem_mb, 0.0);
        assert!(!mon.any_process_running(&["explorer.exe".into()]));
    }

    #[test]
    fn find_first_matching_exe_respects_rule_priority_and_exe_suffix() {
        let rules = vec!["first.exe".into(), "cs2".into(), "third.exe".into()];
        let running = vec!["steam.exe".into(), "cs2.exe".into(), "third.exe".into()];
        assert_eq!(find_first_matching_exe(&rules, running), Some("cs2".into()));
        assert_eq!(
            find_first_matching_exe(&rules, vec!["notepad.exe".into()]),
            None
        );
    }

    #[test]
    fn audio_stats_suffix_omitted_when_clean_and_formatted_when_nonzero() {
        let clean = TelemetrySnapshot::default();
        assert!(!clean.has_audio_issues());
        assert_eq!(clean.format_audio_suffix(), None);

        let dirty = clean.with_audio_stats(crate::audio::AudioPipeStats {
            silence_frames: 12,
            write_retries: 3,
            reconnects: 1,
        });
        assert!(dirty.has_audio_issues());
        assert_eq!(dirty.audio_silence_frames, 12);
        assert_eq!(dirty.audio_write_retries, 3);
        assert_eq!(dirty.audio_reconnects, 1);
        assert_eq!(
            dirty.format_audio_suffix().as_deref(),
            Some(" | AUD sil:12 retry:3 rec:1")
        );
    }
}
