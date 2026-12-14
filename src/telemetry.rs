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
}

pub struct TelemetryMonitor {
    sys: System,
    self_pid: Pid,
}

impl TelemetryMonitor {
    pub fn new() -> Self {
        let mut sys = System::new_all().expect("failed to initialize sysinfo::System");
        sys.refresh_all();
        let self_pid = Pid::from_u32(std::process::id());
        Self { sys, self_pid }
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

        let (rec_cpu_pct, rec_mem_mb) = self
            .sys
            .process(self.self_pid)
            .map(|p| (p.cpu_usage(), p.memory() as f64 / (1024.0 * 1024.0)))
            .unwrap_or((0.0, 0.0));

        let (ffmpeg_cpu_pct, ffmpeg_mem_mb) = ff_pid
            .and_then(|p| self.sys.process(p))
            .map(|p| (p.cpu_usage(), p.memory() as f64 / (1024.0 * 1024.0)))
            .unwrap_or((0.0, 0.0));

        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        TelemetrySnapshot {
            sys_cpu_pct: self.sys.global_cpu_usage(),
            sys_mem_used_gb: self.sys.used_memory() as f64 / GB,
            sys_mem_total_gb: self.sys.total_memory() as f64 / GB,
            rec_cpu_pct,
            rec_mem_mb,
            ffmpeg_cpu_pct,
            ffmpeg_mem_mb,
        }
    }
}
