//! Live readings for the Command Deck: whether the voice is speaking, the PC's load, and what Claude
//! Code has been doing today. The deck asks about once a second while it is shown; the slower
//! readings (the GPU through `nvidia-smi`, the Claude Code sessions on disk) are kept for a while.

use std::{
    os::windows::process::CommandExt,
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local, Utc};
use serde::Serialize;
use windows::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetSystemTimes,
    },
};

use crate::{tts, work};

const GPU_EVERY: Duration = Duration::from_secs(3);
const WORK_EVERY: Duration = Duration::from_secs(30);

#[derive(Serialize, Clone, Default)]
pub struct Gpu {
    pub name: String,
    /// Percent busy.
    pub load: u32,
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
}

#[derive(Serialize, Clone)]
pub struct Operation {
    /// The folder's last part, as people call the project.
    pub name: String,
    pub path: String,
    /// The latest request typed into Claude Code there.
    pub last_request: Option<String>,
    pub requests: usize,
    pub active_minutes: i64,
    pub last_active: Option<DateTime<Utc>>,
}

#[derive(Serialize, Default)]
pub struct Status {
    pub speaking: bool,
    /// Percent of all cores, since the last reading.
    pub cpu: Option<u32>,
    pub memory: Option<u32>,
    pub gpu: Option<Gpu>,
    /// Today's Claude Code folders, the most recently active first.
    pub operations: Vec<Operation>,
    pub limits: crate::limits::View,
    pub alerts: crate::alerts::View,
}

#[derive(Default)]
struct Cache {
    cpu: Option<(u64, u64)>,
    gpu: Option<(Instant, Option<Gpu>)>,
    work: Option<(Instant, Vec<Operation>)>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { cpu: None, gpu: None, work: None });

fn ticks(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

/// Busy share of the CPU since the previous call; None on the first.
fn cpu(previous: &mut Option<(u64, u64)>) -> Option<u32> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    // Kernel time includes idle time.
    let (idle, total) = (ticks(idle), ticks(kernel) + ticks(user));
    let before = previous.replace((idle, total))?;
    let (d_idle, d_total) = (idle.saturating_sub(before.0), total.saturating_sub(before.1));
    (d_total > 0).then(|| (100 * d_total.saturating_sub(d_idle) / d_total) as u32)
}

fn memory() -> Option<u32> {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some(m.dwMemoryLoad)
}

/// The first NVIDIA GPU, if `nvidia-smi` is there.
fn gpu() -> Option<Gpu> {
    let out = Command::new("nvidia-smi")
        .args(["--query-gpu=name,utilization.gpu,memory.used,memory.total", "--format=csv,noheader,nounits"])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    parse_gpu(&String::from_utf8_lossy(&out.stdout))
}

fn parse_gpu(text: &str) -> Option<Gpu> {
    let parts: Vec<&str> = text.lines().next()?.split(',').map(str::trim).collect();
    let [name, load, used, total] = parts[..] else { return None };
    Some(Gpu {
        name: name.trim_start_matches("NVIDIA ").to_owned(),
        load: load.parse().ok()?,
        memory_used_mb: used.parse().ok()?,
        memory_total_mb: total.parse().ok()?,
    })
}

fn operations() -> Vec<Operation> {
    let mut ops: Vec<Operation> = work::day(Local::now().date_naive(), &[])
        .into_iter()
        .filter(|f| !f.requests.is_empty())
        .map(|f| Operation {
            name: f.path.rsplit(['\\', '/']).next().unwrap_or(&f.path).to_owned(),
            last_request: f.requests.last().cloned(),
            requests: f.requests.len(),
            active_minutes: f.active_minutes,
            last_active: f.last_active,
            path: f.path,
        })
        .collect();
    ops.sort_by(|a, b| b.last_active.cmp(&a.last_active));
    ops
}

pub fn status() -> Status {
    let speaking = tts::speaking();
    let (cpu, stale_gpu, stale_work) = {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let cpu = cpu(&mut c.cpu);
        let stale = |t: Option<Instant>, every| t.is_none_or(|t| t.elapsed() > every);
        (cpu, stale(c.gpu.as_ref().map(|g| g.0), GPU_EVERY), stale(c.work.as_ref().map(|w| w.0), WORK_EVERY))
    };
    // Read outside the lock: both take a while.
    let fresh_gpu = stale_gpu.then(gpu);
    let fresh_work = stale_work.then(operations);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(g) = fresh_gpu {
        c.gpu = Some((Instant::now(), g));
    }
    if let Some(w) = fresh_work {
        c.work = Some((Instant::now(), w));
    }
    Status {
        speaking,
        cpu,
        memory: memory(),
        gpu: c.gpu.as_ref().and_then(|g| g.1.clone()),
        operations: c.work.as_ref().map(|w| w.1.clone()).unwrap_or_default(),
        limits: crate::limits::view(),
        alerts: crate::alerts::view(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_smi_lines_are_read() {
        let g = parse_gpu("NVIDIA GeForce RTX 4080, 41, 9876, 16376\n").unwrap();
        assert_eq!((g.name.as_str(), g.load, g.memory_used_mb, g.memory_total_mb), ("GeForce RTX 4080", 41, 9876, 16376));
        assert!(parse_gpu("").is_none());
        assert!(parse_gpu("No devices were found").is_none());
    }

    #[test]
    fn cpu_needs_two_readings() {
        let mut prev = None;
        assert!(cpu(&mut prev).is_none());
        std::thread::sleep(Duration::from_millis(50));
        assert!(cpu(&mut prev).is_some_and(|p| p <= 100));
        assert!(memory().is_some_and(|m| m <= 100));
    }
}
