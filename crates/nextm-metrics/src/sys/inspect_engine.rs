//! Motore unificato di ispezione: correla Processi, Socket (TCP/UDP) e Servizi Windows.

use std::collections::BTreeMap;

use crate::inspect::{ProcessRecord, ServiceInfo, SocketInfo, StartupEntry, StartupToggleOutcome};
use crate::sys::processes::ProcessScanner;
use crate::sys::services::ServiceScanner;
use crate::sys::sockets::SocketScanner;
use crate::sys::startup::StartupScanner;

/// Record leggero per la memoria genealogica dei processi visti/terminati.
#[derive(Debug, Clone)]
struct SeenProcess {
    name: String,
    create_time_100ns: u64,
    exit_tick_ms: Option<u64>,
}

const MAX_ANCESTOR_CACHE: usize = 512;

/// Processo unificato con relativi servizi ospitati e porte/connessioni di rete attive.
#[derive(Debug, Clone)]
pub struct UnifiedProcess {
    pub pid: u32,
    pub ppid: u32,
    pub create_time_100ns: u64,
    pub name: String,
    pub threads: u32,
    pub handle_count: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
    pub session_id: u32,
    pub base_priority: i32,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub cpu_percent: f32,
    pub is_orphan: bool,
    pub dead_parent_label: Option<String>,
    pub services: Vec<ServiceInfo>,
    pub sockets: Vec<SocketInfo>,
}

/// Istantanea completa del sistema per la finestra unificata di ispezione.
#[derive(Debug, Clone)]
pub struct InspectSnapshot {
    pub processes: Vec<UnifiedProcess>,
    pub orphaned_sockets: Vec<SocketInfo>,
    pub total_sockets: usize,
    pub total_services: usize,
}

/// Motore unificato che orchestra la raccolta e correlazione dei dati.
pub struct InspectEngine {
    proc_scanner: ProcessScanner,
    socket_scanner: Option<SocketScanner>,
    service_scanner: Option<ServiceScanner>,
    prev_cpu: BTreeMap<u32, u64>,
    next_prev_cpu: BTreeMap<u32, u64>,
    last_tick_ms: u64,
    num_logical_cpus: u32,
    scratch_procs: Vec<ProcessRecord>,
    scratch_sockets: Vec<SocketInfo>,
    scratch_services: Vec<ServiceInfo>,
    pid_to_idx: BTreeMap<u32, usize>,
    ancestor_cache: BTreeMap<u32, SeenProcess>,
}

impl Default for InspectEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl InspectEngine {
    /// Crea una nuova istanza del motore di ispezione.
    pub fn new() -> InspectEngine {
        let num_logical_cpus = unsafe {
            windows_sys::Win32::System::Threading::GetActiveProcessorCount(
                windows_sys::Win32::System::Threading::ALL_PROCESSOR_GROUPS,
            )
        }
        .max(1);

        InspectEngine {
            proc_scanner: ProcessScanner::new(),
            socket_scanner: SocketScanner::new(),
            service_scanner: ServiceScanner::new(),
            prev_cpu: BTreeMap::new(),
            next_prev_cpu: BTreeMap::new(),
            last_tick_ms: 0,
            num_logical_cpus,
            scratch_procs: Vec::with_capacity(512),
            scratch_sockets: Vec::with_capacity(1024),
            scratch_services: Vec::with_capacity(512),
            pid_to_idx: BTreeMap::new(),
            ancestor_cache: BTreeMap::new(),
        }
    }

    /// Esegue la scansione completa e correla tutti i dati.
    pub fn scan(&mut self) -> InspectSnapshot {
        let now_ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        let delta_ms =
            if self.last_tick_ms > 0 && now_ms > self.last_tick_ms { now_ms - self.last_tick_ms } else { 1000 };
        self.last_tick_ms = now_ms;

        // 1. Scansione processi
        self.proc_scanner.scan(&mut self.scratch_procs);

        // 2. Scansione socket
        if let Some(s) = &mut self.socket_scanner {
            s.scan(&mut self.scratch_sockets);
        } else {
            self.scratch_sockets.clear();
        }

        // 3. Scansione servizi
        if let Some(s) = &mut self.service_scanner {
            s.scan(&mut self.scratch_services);
        } else {
            self.scratch_services.clear();
        }

        let total_sockets = self.scratch_sockets.len();
        let total_services = self.scratch_services.len();

        // 4. Calcola CPU % e indicizza i processi
        let mut unified_procs: Vec<UnifiedProcess> = Vec::with_capacity(self.scratch_procs.len());
        self.next_prev_cpu.clear();
        self.pid_to_idx.clear();

        let delta_time_100ns = (delta_ms as f32) * 10_000.0 * (self.num_logical_cpus as f32);

        for (idx, p) in self.scratch_procs.iter().enumerate() {
            self.next_prev_cpu.insert(p.pid, p.cpu_time_100ns);
            self.pid_to_idx.insert(p.pid, idx);
        }

        // Aggiorna la memoria genealogica: archivia i processi usciti e registra i nuovi.
        for (pid, seen) in &mut self.ancestor_cache {
            if !self.pid_to_idx.contains_key(pid) && seen.exit_tick_ms.is_none() {
                seen.exit_tick_ms = Some(now_ms);
            }
        }
        for p in &self.scratch_procs {
            self.ancestor_cache.insert(
                p.pid,
                SeenProcess { name: p.name.clone(), create_time_100ns: p.create_time_100ns, exit_tick_ms: None },
            );
        }
        if self.ancestor_cache.len() > MAX_ANCESTOR_CACHE {
            let mut dead: Vec<(u32, u64)> =
                self.ancestor_cache.iter().filter_map(|(&pid, s)| s.exit_tick_ms.map(|t| (pid, t))).collect();
            dead.sort_by_key(|&(_, t)| t);
            let to_drop = self.ancestor_cache.len().saturating_sub(MAX_ANCESTOR_CACHE);
            for (pid, _) in dead.into_iter().take(to_drop) {
                self.ancestor_cache.remove(&pid);
            }
        }

        for p in &self.scratch_procs {
            let cpu_pct = if let Some(&old_cpu) = self.prev_cpu.get(&p.pid) {
                let cpu_delta = p.cpu_time_100ns.saturating_sub(old_cpu) as f32;
                if delta_time_100ns > 0.0 { ((cpu_delta / delta_time_100ns) * 100.0).clamp(0.0, 100.0) } else { 0.0 }
            } else {
                0.0
            };

            let (is_orphan, dead_parent_label) =
                detect_orphan(p, &self.scratch_procs, &self.pid_to_idx, &self.ancestor_cache, now_ms);

            unified_procs.push(UnifiedProcess {
                pid: p.pid,
                ppid: p.ppid,
                create_time_100ns: p.create_time_100ns,
                name: p.name.clone(),
                threads: p.threads,
                handle_count: p.handle_count,
                gdi_objects: p.gdi_objects,
                user_objects: p.user_objects,
                session_id: p.session_id,
                base_priority: p.base_priority,
                working_set_bytes: p.working_set_bytes,
                private_bytes: p.private_bytes,
                io_read_bytes: p.io_read_bytes,
                io_write_bytes: p.io_write_bytes,
                cpu_percent: cpu_pct,
                is_orphan,
                dead_parent_label,
                services: Vec::new(),
                sockets: Vec::new(),
            });
        }
        std::mem::swap(&mut self.prev_cpu, &mut self.next_prev_cpu);

        // 5. Correlazione Servizi -> Processo (O(1))
        for svc in self.scratch_services.drain(..) {
            if let Some(&idx) = self.pid_to_idx.get(&svc.pid) {
                unified_procs[idx].services.push(svc);
            }
        }

        // 6. Correlazione Socket -> Processo (O(1))
        let mut orphaned_sockets: Vec<SocketInfo> = Vec::new();
        for sock in self.scratch_sockets.drain(..) {
            if let Some(&idx) = self.pid_to_idx.get(&sock.pid) {
                unified_procs[idx].sockets.push(sock);
            } else {
                orphaned_sockets.push(sock);
            }
        }

        InspectSnapshot { processes: unified_procs, orphaned_sockets, total_sockets, total_services }
    }

    /// Termina il processo specificato.
    pub fn kill_process(&self, pid: u32) -> bool {
        ProcessScanner::kill_process(pid)
    }

    /// Termina l'intero albero radicato in `root_pid` (figli prima del padre).
    pub fn kill_tree(&self, root_pid: u32) -> (usize, usize) {
        ProcessScanner::kill_process_tree(root_pid, &self.scratch_procs)
    }

    /// Sospende l'intero albero radicato in `root_pid`.
    pub fn suspend_tree(&self, root_pid: u32) -> (usize, usize) {
        ProcessScanner::suspend_process_tree(root_pid, &self.scratch_procs)
    }

    /// Riprende l'intero albero radicato in `root_pid`.
    pub fn resume_tree(&self, root_pid: u32) -> (usize, usize) {
        ProcessScanner::resume_process_tree(root_pid, &self.scratch_procs)
    }

    /// Espone l'ultimo elenco grezzo dei processi scansionati.
    pub fn last_processes(&self) -> &[ProcessRecord] {
        &self.scratch_procs
    }

    /// Arresta il servizio specificato.
    pub fn stop_service(&self, name: &str) -> bool {
        self.service_scanner.as_ref().is_some_and(|s| s.stop_service(name))
    }

    /// Avvia il servizio specificato.
    pub fn start_service(&self, name: &str) -> bool {
        self.service_scanner.as_ref().is_some_and(|s| s.start_service(name))
    }

    /// Chiude una connessione TCP IPv4 attiva.
    pub fn close_tcp_v4(&self, local_ip: [u8; 4], local_port: u16, remote_ip: [u8; 4], remote_port: u16) -> bool {
        self.socket_scanner.as_ref().is_some_and(|s| s.close_tcp_v4(local_ip, local_port, remote_ip, remote_port))
    }

    /// Esegue la scansione delle applicazioni configurate per l'avvio con Windows.
    pub fn scan_startup(&self, out: &mut Vec<StartupEntry>) {
        StartupScanner::new().scan(out);
    }

    /// Abilita o disabilita l'avvio automatico per una voce di avvio.
    pub fn set_startup_enabled(&self, entry: &StartupEntry, enabled: bool) -> StartupToggleOutcome {
        StartupScanner::new().set_enabled(entry, enabled)
    }

    /// Rilascia tutta la memoria allocata e i buffer del motore.
    pub fn release(&mut self) {
        self.proc_scanner.release();
        self.scratch_procs.clear();
        self.scratch_procs.shrink_to_fit();
        self.scratch_sockets.clear();
        self.scratch_sockets.shrink_to_fit();
        self.scratch_services.clear();
        self.scratch_services.shrink_to_fit();
        self.prev_cpu.clear();
        self.next_prev_cpu.clear();
        self.pid_to_idx.clear();
        self.ancestor_cache.clear();
        self.last_tick_ms = 0;
    }
}

fn detect_orphan(
    child: &ProcessRecord,
    procs: &[ProcessRecord],
    pid_to_idx: &BTreeMap<u32, usize>,
    cache: &BTreeMap<u32, SeenProcess>,
    now_ms: u64,
) -> (bool, Option<String>) {
    if child.pid == 0 || child.pid == 4 || child.ppid == 0 || child.ppid == 4 {
        return (false, None);
    }
    if let Some(&pidx) = pid_to_idx.get(&child.ppid)
        && let Some(parent) = procs.get(pidx)
    {
        let reused = parent.create_time_100ns != 0
            && child.create_time_100ns != 0
            && parent.create_time_100ns > child.create_time_100ns;
        if !reused {
            return (false, None);
        }
    }
    let label = cache.get(&child.ppid).and_then(|seen| {
        let valid_time = seen.create_time_100ns == 0
            || child.create_time_100ns == 0
            || seen.create_time_100ns <= child.create_time_100ns;
        if !valid_time {
            return None;
        }
        let secs = seen.exit_tick_ms.map(|t| now_ms.saturating_sub(t) / 1000);
        match secs {
            Some(s) if s >= 60 => Some(format!("{} (PID {}, -{}m)", seen.name, child.ppid, s / 60)),
            Some(s) => Some(format!("{} (PID {}, -{}s)", seen.name, child.ppid, s)),
            None => Some(format!("{} (PID {})", seen.name, child.ppid)),
        }
    });
    (true, label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_engine_scans_and_correlates() {
        let mut engine = InspectEngine::new();
        let snapshot = engine.scan();

        assert!(!snapshot.processes.is_empty(), "ci devono essere processi attivi");
        assert!(snapshot.total_sockets > 0, "ci devono essere socket attivi");
        assert!(snapshot.total_services > 0, "ci devono essere servizi attivi");

        // Almeno un processo svchost.exe deve avere servizi correlati
        let svchost_with_services = snapshot
            .processes
            .iter()
            .filter(|p| p.name.to_lowercase().contains("svchost"))
            .any(|p| !p.services.is_empty());
        assert!(svchost_with_services, "svchost deve avere servizi correlati");

        // Almeno un processo deve avere socket di rete correlati
        let proc_with_sockets = snapshot.processes.iter().any(|p| !p.sockets.is_empty());
        assert!(proc_with_sockets, "almeno un processo deve avere socket correlati");
    }
}
