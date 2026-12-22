//! **Spike Snapshot** ("chi ha causato il freeze?"): cattura automaticamente o su clic
//! i top 5 processi per CPU, RAM e I/O nel momento esatto di un picco o blocco.

use std::sync::Mutex;

use nextm_metrics::sys::inspect_engine::InspectEngine;

const MAX_SPIKES: usize = 32;

/// Istantanea leggera catturata in occasione di un picco o manualmente.
#[derive(Clone, Debug)]
pub struct SpikeRecord {
    pub reason: String,
    pub tick_secs: u64,
    pub total_procs: usize,
    pub top_cpu: Vec<(String, u32, f32)>,
    pub top_ram: Vec<(String, u32, u64)>,
    pub top_io: Vec<(String, u32, u64)>,
}

static SPIKES: Mutex<Vec<SpikeRecord>> = Mutex::new(Vec::new());

/// Cattura istantaneamente uno Spike Snapshot con i top 5 processi per CPU, RAM e I/O.
pub fn capture_now(reason: &str) -> SpikeRecord {
    let mut engine = InspectEngine::new();
    let _ = engine.scan();
    std::thread::sleep(std::time::Duration::from_millis(220));
    let snap = engine.scan();

    let mut by_cpu: Vec<_> = snap.processes.iter().filter(|p| p.pid != 0).collect();
    by_cpu.sort_by(|a, b| b.cpu_percent.partial_cmp(&a.cpu_percent).unwrap_or(core::cmp::Ordering::Equal));
    let top_cpu = by_cpu.iter().take(5).map(|p| (p.name.clone(), p.pid, p.cpu_percent)).collect();

    let mut by_ram: Vec<_> = snap.processes.iter().filter(|p| p.pid != 0).collect();
    by_ram.sort_by_key(|p| core::cmp::Reverse(p.working_set_bytes));
    let top_ram = by_ram.iter().take(5).map(|p| (p.name.clone(), p.pid, p.working_set_bytes)).collect();

    let mut by_io: Vec<_> = snap.processes.iter().filter(|p| p.pid != 0).collect();
    by_io.sort_by_key(|p| core::cmp::Reverse(p.io_read_bytes.saturating_add(p.io_write_bytes)));
    let top_io = by_io
        .iter()
        .take(5)
        .map(|p| (p.name.clone(), p.pid, p.io_read_bytes.saturating_add(p.io_write_bytes)))
        .collect();

    let tick_secs = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    let rec = SpikeRecord {
        reason: reason.to_string(),
        tick_secs,
        total_procs: snap.processes.len(),
        top_cpu,
        top_ram,
        top_io,
    };

    if let Ok(mut list) = SPIKES.lock() {
        list.push(rec.clone());
        if list.len() > MAX_SPIKES {
            let extra = list.len() - MAX_SPIKES;
            list.drain(..extra);
        }
    }
    rec
}

/// Restituisce la cronologia degli Spike Snapshot (dal più recente).
pub fn list_spikes() -> Vec<SpikeRecord> {
    SPIKES.lock().map(|g| g.iter().rev().cloned().collect()).unwrap_or_default()
}

pub fn clear_spikes() {
    if let Ok(mut g) = SPIKES.lock() {
        g.clear();
    }
}
