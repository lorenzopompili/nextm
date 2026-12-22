//! Cacciatore di **Processi Lampo** (Command History live): registra i processi che nascono
//! e terminano con timestamp, PID, PPID, nome, riga di comando e durata osservata.
//!
//! Usa un thread worker leggero con polling delta rapido (200 ms) — funziona anche senza
//! privilegi di amministratore e con zero driver kernel.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::System::SystemInformation::GetTickCount64;

use crate::inspect::ProcessRecord;
use crate::sys::proc_detail::query_command_line_public;
use crate::sys::processes::ProcessScanner;

const MAX_HISTORY: usize = 256;

/// Voce catturata di un processo nato (e opzionalmente già terminato).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlashProcessEvent {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cmdline: String,
    pub started_tick_ms: u64,
    pub ended_tick_ms: Option<u64>,
}

impl FlashProcessEvent {
    pub fn duration_ms(&self, now_ms: u64) -> u64 {
        self.ended_tick_ms.unwrap_or(now_ms).saturating_sub(self.started_tick_ms)
    }
}

/// Raccoglitore asincrono dei processi di breve durata.
pub struct ProcHistoryCatcher {
    stop_flag: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<FlashProcessEvent>>>,
    worker: Option<JoinHandle<()>>,
}

impl Default for ProcHistoryCatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcHistoryCatcher {
    pub fn new() -> Self {
        Self { stop_flag: Arc::new(AtomicBool::new(false)), events: Arc::new(Mutex::new(Vec::new())), worker: None }
    }

    pub fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn start(&mut self) {
        if self.worker.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::Relaxed);
        let stop = Arc::clone(&self.stop_flag);
        let events = Arc::clone(&self.events);
        self.worker = Some(thread::spawn(move || {
            let mut scanner = ProcessScanner::new();
            let mut buf: Vec<ProcessRecord> = Vec::with_capacity(512);
            let mut live: BTreeMap<(u32, u64), usize> = BTreeMap::new();
            let mut initialized = false;

            while !stop.load(Ordering::Relaxed) {
                let now = unsafe { GetTickCount64() };
                if scanner.scan(&mut buf) {
                    let mut current_keys: BTreeMap<(u32, u64), &ProcessRecord> = BTreeMap::new();
                    for p in &buf {
                        if p.pid != 0 && p.pid != 4 {
                            current_keys.insert((p.pid, p.create_time_100ns), p);
                        }
                    }

                    if initialized {
                        if let Ok(mut list) = events.lock() {
                            // Nuovi processi apparsi
                            for (&key, p) in &current_keys {
                                live.entry(key).or_insert_with(|| {
                                    let cmdline = query_command_line_public(p.pid).unwrap_or_default();
                                    list.push(FlashProcessEvent {
                                        pid: p.pid,
                                        ppid: p.ppid,
                                        name: p.name.clone(),
                                        cmdline,
                                        started_tick_ms: now,
                                        ended_tick_ms: None,
                                    });
                                    list.len() - 1
                                });
                            }
                            // Processi terminati
                            let gone: Vec<(u32, u64)> =
                                live.keys().copied().filter(|k| !current_keys.contains_key(k)).collect();
                            for k in gone {
                                if let Some(idx) = live.remove(&k)
                                    && let Some(ev) = list.get_mut(idx)
                                {
                                    ev.ended_tick_ms = Some(now);
                                }
                            }
                            if list.len() > MAX_HISTORY {
                                let drop_n = list.len() - MAX_HISTORY;
                                list.drain(..drop_n);
                                for v in live.values_mut() {
                                    *v = v.saturating_sub(drop_n);
                                }
                            }
                        }
                    } else {
                        initialized = true;
                        for &key in current_keys.keys() {
                            live.insert(key, usize::MAX);
                        }
                    }
                }
                thread::sleep(Duration::from_millis(200));
            }
        }));
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }

    pub fn snapshot(&self) -> Vec<FlashProcessEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.events.lock() {
            g.clear();
        }
    }
}

impl Drop for ProcHistoryCatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
