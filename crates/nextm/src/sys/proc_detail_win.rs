//! Finestra dedicata di ispezione approfondita del singolo processo.
//!
//! 7 schede interne: Panoramica (cmdline, CWD, controlli priorità/affinità/EcoQoS/albero),
//! PE (parser puro Rust, ASLR/DEP/CFG, import e DLL mancanti), Ambiente (PEB), Thread
//! (`KWAIT_REASON` NT), DLL caricate, Handle (scansione asincrona anti-deadlock) e
//! Servizi & Socket (esplode `svchost.exe` nei suoi servizi reali + socket del PID).

use core::mem::zeroed;
use core::ptr::{null, null_mut};
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use nextm_metrics::inspect::{IpAddrKind, ProcessRecord, ServiceInfo, SocketInfo, SocketProtocol, TcpState};
use nextm_metrics::sys::proc_detail::{
    HandleQueryResult, ProcessDetail, priority_class_name, query_process_detail, query_process_handles,
};
use nextm_metrics::sys::processes::ProcessScanner;
use nextm_metrics::sys::services::ServiceScanner;
use nextm_metrics::sys::sockets::SocketScanner;
use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, GetTextExtentPoint32W, HDC, HFONT, InvalidateRect, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, LoadCursorW, PostMessageW, RegisterClassW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use crate::sys::inspect_win::{copy_to_clipboard, format_bytes};
use crate::sys::shell;
use crate::sys::ui_theme::{self, UiPalette};

const DETAIL_CLASS: &[u16] = &[
    b'n' as u16,
    b'e' as u16,
    b'x' as u16,
    b't' as u16,
    b'm' as u16,
    b'D' as u16,
    b'e' as u16,
    b't' as u16,
    b'a' as u16,
    b'i' as u16,
    b'l' as u16,
    0,
];
const WM_HANDLES_READY: u32 = WM_APP + 42;
const VK_ESCAPE: u32 = 0x1B;
const VK_F5: u32 = 0x74;
const MAX_HANDLES_FETCH: usize = 256;

const PRIO_OPTIONS: &[(u32, &str, &str)] = &[
    (0x0000_0040, "Idle", "Idle"),
    (0x0000_4000, "Bassa", "Below"),
    (0x0000_0020, "Normale", "Normal"),
    (0x0000_8000, "Alta+", "Above"),
    (0x0000_0080, "Alta", "High"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailTab {
    Overview,
    Pe,
    Env,
    Threads,
    Modules,
    Handles,
    ServicesSockets,
}

const ALL_TABS: [DetailTab; 7] = [
    DetailTab::Overview,
    DetailTab::Pe,
    DetailTab::Env,
    DetailTab::Threads,
    DetailTab::Modules,
    DetailTab::Handles,
    DetailTab::ServicesSockets,
];

/// Contesto snapshot passato dalla finestra principale di ispezione.
#[derive(Clone, Debug)]
pub struct ProcessDetailContext {
    pub pid: u32,
    pub name: String,
    pub parent_label: String,
    pub is_orphan: bool,
    pub session_id: u32,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub handle_count: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub services: Vec<ServiceInfo>,
    pub sockets: Vec<SocketInfo>,
    pub all_procs: Vec<ProcessRecord>,
}

struct DetailFonts {
    title: HFONT,
    body: HFONT,
    mono: HFONT,
    small: HFONT,
}

impl DetailFonts {
    unsafe fn new(dpi: u32) -> Self {
        let mk = |pt: i32, weight: i32, face: &[u16]| unsafe {
            let h = -((pt * dpi as i32 + 36) / 72);
            CreateFontW(h, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr())
        };
        let segoe: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let cons: Vec<u16> = "Consolas\0".encode_utf16().collect();
        Self {
            title: mk(10, 600, &segoe),
            body: mk(9, 400, &segoe),
            mono: mk(9, 400, &cons),
            small: mk(8, 600, &segoe),
        }
    }

    unsafe fn destroy(&mut self) {
        unsafe {
            for f in [self.title, self.body, self.mono, self.small] {
                if !f.is_null() {
                    DeleteObject(f.cast());
                }
            }
        }
        self.title = null_mut();
        self.body = null_mut();
        self.mono = null_mut();
        self.small = null_mut();
    }
}

impl Drop for DetailFonts {
    fn drop(&mut self) {
        unsafe { self.destroy() };
    }
}

impl DetailTab {
    fn info_text(self, is_it: bool) -> (&'static str, &'static str) {
        match (self, is_it) {
            (Self::Overview, true) => (
                "Cos'è: riepilogo identità, risorse (RAM/VRAM/Handle/GDI/USER/I/O) e controlli diretti del processo.",
                "Come si usa: usa i pulsanti per priorità, EcoQoS, sospensione/kill (singolo o albero) e selezione core CPU.",
            ),
            (Self::Overview, false) => (
                "What: process identity, live resources (RAM/VRAM/Handle/GDI/USER/I/O) and direct control actions.",
                "How: use the buttons for priority, EcoQoS, suspend/kill (single or tree) and CPU affinity cores.",
            ),
            (Self::Pe, true) => (
                "Cos'è: ispezione statica dell'eseguibile PE/PE32+ (architettura, hardening ASLR/DEP/CFG, import e DLL mancanti).",
                "Come si usa: controlla subito se mancano DLL esterne o se l'exe ha protezioni di sicurezza attive.",
            ),
            (Self::Pe, false) => (
                "What: static PE/PE32+ binary inspection (arch, ASLR/DEP/CFG hardening, imports and missing DLLs).",
                "How: quickly spot missing DLL dependencies or security flags on the executable.",
            ),
            (Self::Env, true) => (
                "Cos'è: variabili d'ambiente lette direttamente dal PEB del processo.",
                "Come si usa: scorri per verificare PATH, variabili di build o configurazioni ereditate (serve Admin per processi elevati).",
            ),
            (Self::Env, false) => (
                "What: environment variables read directly from the process PEB.",
                "How: scroll to inspect PATH, build flags or inherited config (Admin needed for elevated processes).",
            ),
            (Self::Threads, true) => (
                "Cos'è: elenco thread del processo con stato, motivo di attesa kernel (KWAIT_REASON), context switch e tempo CPU.",
                "Come si usa: utile per individuare thread bloccati su I/O, lock o loop CPU ad alto consumo.",
            ),
            (Self::Threads, false) => (
                "What: process threads with kernel state, wait reason (KWAIT_REASON), context switches and CPU time.",
                "How: useful to spot threads stuck on I/O, locks or busy CPU loops.",
            ),
            (Self::Modules, true) => (
                "Cos'è: librerie DLL e moduli mappati in memoria dal processo con indirizzo base e dimensione.",
                "Come si usa: verifica quale versione esatta di una DLL è stata caricata e da quale cartella.",
            ),
            (Self::Modules, false) => (
                "What: DLL libraries and modules loaded into the process with base address and size.",
                "How: verify the exact DLL version and path currently loaded by the process.",
            ),
            (Self::Handles, true) => (
                "Cos'è: handle aperti (file, chiavi registro, mutex, pipe) scansionati in background senza bloccare la UI.",
                "Come si usa: premi Ricarica handle per aggiornare la lista; pipe a rischio deadlock vengono saltate in sicurezza.",
            ),
            (Self::Handles, false) => (
                "What: open kernel handles (files, registry keys, mutexes, pipes) scanned asynchronously.",
                "How: click Reload handles to refresh; deadlock-prone pipes are skipped safely.",
            ),
            (Self::ServicesSockets, true) => (
                "Cos'è: servizi Windows ospitati (esplode svchost.exe) e connessioni TCP/UDP aperte da questo PID.",
                "Come si usa: avvia o ferma direttamente i servizi associati oppure verifica IP e porte remote.",
            ),
            (Self::ServicesSockets, false) => (
                "What: hosted Windows services (explodes svchost.exe) and TCP/UDP sockets owned by this PID.",
                "How: start/stop services directly or inspect remote IPs and ports.",
            ),
        }
    }
}

#[derive(Clone, Debug)]
enum ClickAction {
    OpenLocation,
    CopyCmdLine,
    CopyExePath,
    Refresh,
    SetPriority(u32),
    EcoQos(bool),
    Suspend,
    Resume,
    Kill,
    KillTree,
    SuspendTree,
    ResumeTree,
    ToggleAffinityBit(usize),
    AffinityAll,
    AffinityApply,
    ReloadHandles,
    ServiceStart(String),
    ServiceStop(String),
    CloseTcpV4 { local_ip: [u8; 4], local_port: u16, remote_ip: [u8; 4], remote_port: u16 },
}

impl ClickAction {
    fn hint(&self, is_it: bool) -> &'static str {
        match (self, is_it) {
            (Self::OpenLocation, true) => "Apre Esplora File selezionando l'eseguibile del processo",
            (Self::OpenLocation, false) => "Open Explorer selecting the process executable",
            (Self::CopyCmdLine, true) => "Copia la command line completa negli appunti",
            (Self::CopyCmdLine, false) => "Copy full command line to clipboard",
            (Self::CopyExePath, true) => "Copia il percorso dell'eseguibile negli appunti",
            (Self::CopyExePath, false) => "Copy executable path to clipboard",
            (Self::Refresh, true) => "Rilegge dettagli, VRAM, thread, moduli e priorità del processo",
            (Self::Refresh, false) => "Reload process detail, VRAM, threads, modules and priority",
            (Self::SetPriority(_), true) => "Cambia la classe di priorità di scheduling Windows",
            (Self::SetPriority(_), false) => "Change Windows scheduling priority class",
            (Self::EcoQos(true), true) => "Attiva Efficiency Mode (EcoQoS) per ridurre consumi e priorità",
            (Self::EcoQos(true), false) => "Enable Efficiency Mode (EcoQoS) to lower power and priority",
            (Self::EcoQos(false), true) => "Disattiva Efficiency Mode (EcoQoS) ripristinando piena velocità",
            (Self::EcoQos(false), false) => "Disable Efficiency Mode (EcoQoS)",
            (Self::Suspend, true) => "Congela temporaneamente tutti i thread del processo",
            (Self::Suspend, false) => "Temporarily freeze all process threads",
            (Self::Resume, true) => "Sblocca un processo precedentemente sospeso",
            (Self::Resume, false) => "Resume a previously suspended process",
            (Self::Kill, true) => "Termina forzatamente solo questo PID",
            (Self::Kill, false) => "Forcefully terminate only this PID",
            (Self::SuspendTree, true) => "Congela questo processo e tutti i suoi figli",
            (Self::SuspendTree, false) => "Freeze this process and all child processes",
            (Self::ResumeTree, true) => "Riprende questo processo e tutti i suoi figli",
            (Self::ResumeTree, false) => "Resume this process and all child processes",
            (Self::KillTree, true) => "Termina questo processo e l'intero albero di processi figli",
            (Self::KillTree, false) => "Terminate this process and its entire child tree",
            (Self::ToggleAffinityBit(_), true) => "Attiva/disattiva questo core logico (poi premi Applica)",
            (Self::ToggleAffinityBit(_), false) => "Toggle this logical core (then click Apply)",
            (Self::AffinityAll, true) => "Seleziona tutti i core logici disponibili",
            (Self::AffinityAll, false) => "Select all available logical CPU cores",
            (Self::AffinityApply, true) => "Applica la maschera core CPU selezionata al processo",
            (Self::AffinityApply, false) => "Apply selected CPU core affinity mask to process",
            (Self::ReloadHandles, true) => "Riavvia la scansione asincrona degli handle kernel",
            (Self::ReloadHandles, false) => "Restart asynchronous kernel handle scan",
            (Self::ServiceStart(_), true) => "Avvia questo servizio Windows (può richiedere Admin)",
            (Self::ServiceStart(_), false) => "Start this Windows service (may require Admin)",
            (Self::ServiceStop(_), true) => "Arresta questo servizio Windows (può richiedere Admin)",
            (Self::ServiceStop(_), false) => "Stop this Windows service (may require Admin)",
            (Self::CloseTcpV4 { .. }, true) => "Chiude questa connessione TCP (IPv4) tramite SetTcpEntry",
            (Self::CloseTcpV4 { .. }, false) => "Close this TCP (IPv4) connection via SetTcpEntry",
        }
    }
}

struct DetailState {
    hwnd: HWND,
    ctx: ProcessDetailContext,
    detail: ProcessDetail,
    handles: Option<HandleQueryResult>,
    handles_loading: bool,
    handles_rx: Option<Receiver<(u32, HandleQueryResult)>>,
    active_tab: DetailTab,
    scroll_y: i32,
    is_dark: bool,
    is_it: bool,
    dpi: u32,
    fonts: DetailFonts,
    tab_rects: [RECT; 7],
    info_btn_rect: RECT,
    show_info: bool,
    hover_tab: Option<usize>,
    hover_idx: Option<usize>,
    hover_info: bool,
    hit_regions: Vec<(RECT, ClickAction)>,
    pending_affinity: usize,
    vram_bytes: Option<u64>,
    child_sockets: Vec<(u32, String, SocketInfo)>,
    status_msg: Option<String>,
}

/// Raccoglie i discendenti (figli, nipoti, …) di `root_pid` con guardia su `create_time_100ns`
/// contro il riutilizzo dei PID di Windows (usa solo `Vec` per zero codice `BTreeMap`/`HashMap`).
fn collect_descendant_pids(root_pid: u32, all_procs: &[ProcessRecord]) -> Vec<(u32, String)> {
    let root_ct = all_procs.iter().find(|p| p.pid == root_pid).map_or(0, |p| p.create_time_100ns);
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut queue: Vec<(u32, u64)> = vec![(root_pid, root_ct)];
    let mut head = 0usize;
    while head < queue.len() {
        let (pid, parent_ct) = queue[head];
        head += 1;
        for k in all_procs {
            if k.ppid != pid || k.pid == root_pid || k.pid == 0 || out.iter().any(|(d, _)| *d == k.pid) {
                continue;
            }
            if parent_ct > 0 && k.create_time_100ns > 0 && k.create_time_100ns < parent_ct {
                continue;
            }
            out.push((k.pid, k.name.clone()));
            queue.push((k.pid, k.create_time_100ns));
        }
    }
    out
}

fn scan_process_and_child_sockets(
    root_pid: u32,
    all_procs: &[ProcessRecord],
) -> (Vec<SocketInfo>, Vec<(u32, String, SocketInfo)>) {
    let Some(mut sc) = SocketScanner::new() else {
        return (Vec::new(), Vec::new());
    };
    let mut all = Vec::new();
    sc.scan(&mut all);
    let desc = collect_descendant_pids(root_pid, all_procs);
    let own = all.iter().filter(|s| s.pid == root_pid).cloned().collect();
    let mut kids: Vec<(u32, String, SocketInfo)> = if desc.is_empty() {
        Vec::new()
    } else {
        all.into_iter()
            .filter_map(|s| desc.iter().find(|(dp, _)| *dp == s.pid).map(|(_, n)| (s.pid, n.clone(), s)))
            .collect()
    };
    kids.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)).then_with(|| a.2.local_port.cmp(&b.2.local_port)));
    (own, kids)
}

fn query_descendant_sockets(root_pid: u32, all_procs: &[ProcessRecord]) -> Vec<(u32, String, SocketInfo)> {
    scan_process_and_child_sockets(root_pid, all_procs).1
}

fn query_proc_vram(pid: u32) -> Option<u64> {
    let sampler = nextm_metrics::sys::gpu::GpuMetricsSampler::new()?;
    let luid = sampler.first_adapter_luid()?;
    sampler.sample_process_vram(pid, luid)
}

impl DetailState {
    #[inline]
    fn scale(&self, v: i32) -> i32 {
        (v * self.dpi as i32 + 48) / 96
    }

    fn reload_detail(&mut self) {
        self.detail = query_process_detail(self.ctx.pid);
        self.pending_affinity = self.detail.affinity_mask.unwrap_or(0);
        self.vram_bytes = query_proc_vram(self.ctx.pid);
        let (own, kids) = scan_process_and_child_sockets(self.ctx.pid, &self.ctx.all_procs);
        self.ctx.sockets = own;
        self.child_sockets = kids;
    }

    fn start_handles_load(&mut self) {
        if self.handles_loading {
            return;
        }
        let pid = self.ctx.pid;
        let hwnd_raw = self.hwnd as usize;
        let (tx, rx) = mpsc::channel();
        self.handles_loading = true;
        self.handles_rx = Some(rx);
        thread::spawn(move || {
            let res = query_process_handles(pid, MAX_HANDLES_FETCH);
            let _ = tx.send((pid, res));
            unsafe { PostMessageW(hwnd_raw as HWND, WM_HANDLES_READY, 0, 0) };
        });
    }

    fn max_scroll_for_lines(&self, h: i32, line_count: usize) -> i32 {
        let top = self.scale(84);
        let bottom = self.scale(34);
        let view_h = (h - top - bottom).max(1);
        let total = line_count as i32 * self.scale(20).max(18);
        (total - view_h).max(0)
    }

    fn content_line_count(&self) -> usize {
        let bonus = if self.show_info { 4 } else { 0 };
        bonus
            + match self.active_tab {
                DetailTab::Overview => 28,
                DetailTab::Pe => match &self.detail.pe_info {
                    Some(Ok(pe)) => 12 + pe.missing_imports.len() + pe.imports.len() + pe.delay_imports.len(),
                    _ => 6,
                },
                DetailTab::Env => self.detail.env_vars.len().max(2) + 1,
                DetailTab::Threads => self.detail.threads.len().max(2) + 1,
                DetailTab::Modules => self.detail.modules.len().max(2) + 1,
                DetailTab::Handles => self.handles.as_ref().map_or(2, |h| h.handles.len() + 3),
                DetailTab::ServicesSockets => {
                    self.ctx.services.len() + self.ctx.sockets.len() + self.child_sockets.len() + 9
                }
            }
    }
}

thread_local! {
    static DETAIL_STATE: RefCell<Option<DetailState>> = const { RefCell::new(None) };
    static CLASS_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_class() {
    CLASS_REGISTERED.with(|flag| {
        if *flag.borrow() {
            return;
        }
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(detail_wndproc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(null_mut(), 32512 as *const u16) },
            lpszClassName: DETAIL_CLASS.as_ptr(),
            ..unsafe { zeroed() }
        };
        unsafe { RegisterClassW(&wc) };
        *flag.borrow_mut() = true;
    });
}

/// Apre o aggiorna la finestra dei dettagli per il processo indicato sulla scheda Panoramica.
pub fn show_for_process(owner: HWND, ctx: ProcessDetailContext, is_dark: bool, is_it: bool) {
    show_for_process_tab(owner, ctx, is_dark, is_it, DetailTab::Overview);
}

/// Apre o aggiorna la finestra dei dettagli direttamente sulla scheda **Servizi & Socket**.
pub fn show_for_process_sockets(owner: HWND, ctx: ProcessDetailContext, is_dark: bool, is_it: bool) {
    show_for_process_tab(owner, ctx, is_dark, is_it, DetailTab::ServicesSockets);
}

fn show_for_process_tab(owner: HWND, ctx: ProcessDetailContext, is_dark: bool, is_it: bool, initial_tab: DetailTab) {
    ensure_class();
    let detail = query_process_detail(ctx.pid);
    let pid_copy = ctx.pid;
    let pending_affinity = detail.affinity_mask.unwrap_or(0);
    let title = if is_it {
        format!("Dettagli processo — {} (PID {})", ctx.name, ctx.pid)
    } else {
        format!("Process details — {} (PID {})", ctx.name, ctx.pid)
    };
    let title_w: Vec<u16> = title.encode_utf16().chain(core::iter::once(0)).collect();

    let existing_hwnd = DETAIL_STATE.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)));
    if let Some(hwnd) = existing_hwnd
        && !hwnd.is_null()
    {
        DETAIL_STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.ctx = ctx;
                st.detail = detail;
                st.handles = None;
                st.handles_loading = false;
                st.handles_rx = None;
                st.active_tab = initial_tab;
                st.scroll_y = 0;
                st.is_dark = is_dark;
                st.is_it = is_it;
                st.show_info = false;
                st.hover_tab = None;
                st.hover_idx = None;
                st.hover_info = false;
                st.pending_affinity = pending_affinity;
                st.vram_bytes = query_proc_vram(st.ctx.pid);
                st.child_sockets = query_descendant_sockets(st.ctx.pid, &st.ctx.all_procs);
                st.status_msg = None;
            }
        });
        unsafe {
            SetWindowTextW(hwnd, title_w.as_ptr());
            ui_theme::apply_dwm_styling(hwnd, is_dark);
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            InvalidateRect(hwnd, null(), 0);
        }
        return;
    }

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let mon = shell::monitor_for_window(owner);
    let dpi = mon.dpi.max(96);
    let scale = |v: i32| (v * dpi as i32 + 48) / 96;
    let work_w = (mon.work.right - mon.work.left).max(400);
    let work_h = (mon.work.bottom - mon.work.top).max(300);
    let win_w = scale(920).min(work_w - 40);
    let win_h = scale(620).min(work_h - 40);
    let x = mon.work.left + (work_w - win_w) / 2;
    let y = mon.work.top + (work_h - win_h) / 2;

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            DETAIL_CLASS.as_ptr(),
            title_w.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            win_w,
            win_h,
            owner,
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    let eff_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let child_sockets = query_descendant_sockets(ctx.pid, &ctx.all_procs);
    let state = DetailState {
        hwnd,
        ctx,
        detail,
        handles: None,
        handles_loading: false,
        handles_rx: None,
        active_tab: initial_tab,
        scroll_y: 0,
        is_dark,
        is_it,
        dpi: eff_dpi,
        fonts: unsafe { DetailFonts::new(eff_dpi) },
        tab_rects: unsafe { [zeroed(); 7] },
        info_btn_rect: unsafe { zeroed() },
        show_info: false,
        hover_tab: None,
        hover_idx: None,
        hover_info: false,
        hit_regions: Vec::new(),
        pending_affinity,
        vram_bytes: query_proc_vram(pid_copy),
        child_sockets,
        status_msg: None,
    };

    DETAIL_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            *guard = Some(state);
        }
    });

    unsafe {
        ui_theme::apply_dwm_styling(hwnd, is_dark);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
}

unsafe extern "system" fn detail_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            crate::sys::ui_hint::hide();
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        WM_DESTROY => {
            crate::sys::ui_hint::hide();
            DETAIL_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    *guard = None;
                }
            });
            0
        }
        WM_GETMINMAXINFO => {
            #[repr(C)]
            struct Point {
                x: i32,
                y: i32,
            }
            #[repr(C)]
            struct MinMaxInfo {
                reserved: Point,
                max_size: Point,
                max_pos: Point,
                min_track: Point,
                max_track: Point,
            }
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let mmi = unsafe { &mut *(lparam as *mut MinMaxInfo) };
            mmi.min_track.x = (660 * dpi as i32 + 48) / 96;
            mmi.min_track.y = (420 * dpi as i32 + 48) / 96;
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            let suggested = unsafe { *(lparam as *const RECT) };
            if new_dpi > 0 {
                DETAIL_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                        && st.dpi != new_dpi
                    {
                        st.dpi = new_dpi;
                        st.fonts = unsafe { DetailFonts::new(new_dpi) };
                    }
                });
            }
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    (suggested.right - suggested.left).max(400),
                    (suggested.bottom - suggested.top).max(300),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_HANDLES_READY => {
            let mut repaint = false;
            DETAIL_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                    && let Some(rx) = st.handles_rx.take()
                {
                    st.handles_loading = false;
                    if let Ok((pid, res)) = rx.try_recv()
                        && pid == st.ctx.pid
                    {
                        st.handles = Some(res);
                        repaint = true;
                    }
                }
            });
            if repaint {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_SIZE => {
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16 as i16) as i32;
            let mut rc: RECT = unsafe { zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc) };
            DETAIL_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    let step = st.scale(60);
                    let lines = st.content_line_count();
                    let max_s = st.max_scroll_for_lines(rc.bottom, lines);
                    let d = if delta > 0 { -step } else { step };
                    st.scroll_y = (st.scroll_y + d).clamp(0, max_s);
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_KEYDOWN => {
            let key = wparam as u32;
            let mut hide = false;
            let mut repaint = false;
            DETAIL_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    if key == VK_ESCAPE {
                        hide = true;
                    } else if key == VK_F5 {
                        st.reload_detail();
                        if st.active_tab == DetailTab::Handles {
                            st.start_handles_load();
                        }
                        st.status_msg = Some(if st.is_it { "Aggiornato".into() } else { "Refreshed".into() });
                        repaint = true;
                    }
                }
            });
            if hide {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
            } else if repaint {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            let mut repaint = false;
            let mut hint_info: Option<(Option<&'static str>, bool, u32)> = None;
            DETAIL_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    let ht = st
                        .tab_rects
                        .iter()
                        .position(|r| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y));
                    let hi = (st.info_btn_rect.left..st.info_btn_rect.right).contains(&x)
                        && (st.info_btn_rect.top..st.info_btn_rect.bottom).contains(&y);
                    let ha = st
                        .hit_regions
                        .iter()
                        .position(|(r, _)| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y));
                    let is_it = st.is_it;
                    let htxt = if let Some(idx) = ha {
                        st.hit_regions.get(idx).map(|(_, a)| a.hint(is_it))
                    } else if hi {
                        Some(if is_it {
                            "Mostra o nasconde la guida di questa scheda"
                        } else {
                            "Show or hide help for this tab"
                        })
                    } else {
                        ht.map(|ti| ALL_TABS[ti].info_text(is_it).0)
                    };
                    hint_info = Some((htxt, st.is_dark, st.dpi));
                    if st.hover_tab != ht || st.hover_info != hi || st.hover_idx != ha {
                        st.hover_tab = ht;
                        st.hover_info = hi;
                        st.hover_idx = ha;
                        repaint = true;
                    }
                }
            });
            if let Some((htxt, dark, dpi)) = hint_info {
                crate::sys::ui_hint::show_near_cursor(htxt, dark, dpi);
            }
            if repaint {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_LBUTTONDOWN => {
            crate::sys::ui_hint::hide();
            let x = (lparam & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            on_click(hwnd, x, y);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            unsafe { paint_detail(hwnd, hdc) };
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn on_click(hwnd: HWND, x: i32, y: i32) {
    let mut repaint = false;
    DETAIL_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(st) = guard.as_mut() else { return };

        // 0. Toggle "? Info"
        let ir = &st.info_btn_rect;
        if ir.right > ir.left && (ir.left..ir.right).contains(&x) && (ir.top..ir.bottom).contains(&y) {
            st.show_info = !st.show_info;
            repaint = true;
            return;
        }

        // 1. Tabs
        for (i, rc) in st.tab_rects.iter().enumerate() {
            if (rc.left..rc.right).contains(&x) && (rc.top..rc.bottom).contains(&y) {
                st.active_tab = ALL_TABS[i];
                st.scroll_y = 0;
                st.hover_idx = None;
                st.status_msg = None;
                if st.active_tab == DetailTab::Handles && st.handles.is_none() && !st.handles_loading {
                    st.start_handles_load();
                }
                repaint = true;
                return;
            }
        }

        // 2. Azioni cliccabili
        let action = st
            .hit_regions
            .iter()
            .find(|(rc, _)| (rc.left..rc.right).contains(&x) && (rc.top..rc.bottom).contains(&y))
            .map(|(_, a)| a.clone());

        let Some(action) = action else { return };
        let pid = st.ctx.pid;
        let is_it = st.is_it;
        match action {
            ClickAction::OpenLocation => {
                if let Some(path) = &st.detail.exe_path {
                    let cmd = format!("/select,\"{path}\"");
                    let w: Vec<u16> = cmd.encode_utf16().chain(core::iter::once(0)).collect();
                    shell::open_with_explorer(&w);
                    st.status_msg =
                        Some(if is_it { "Apertura cartella…".into() } else { "Opening folder…".into() });
                }
            }
            ClickAction::CopyCmdLine => {
                if let Some(cmd) = st.detail.command_line.clone() {
                    copy_to_clipboard(hwnd, &cmd);
                    st.status_msg =
                        Some(if is_it { "Command line copiata".into() } else { "Command line copied".into() });
                }
            }
            ClickAction::CopyExePath => {
                if let Some(p) = st.detail.exe_path.clone() {
                    copy_to_clipboard(hwnd, &p);
                    st.status_msg = Some(if is_it { "Percorso copiato".into() } else { "Path copied".into() });
                }
            }
            ClickAction::Refresh => {
                st.reload_detail();
                st.status_msg = Some(if is_it { "Aggiornato".into() } else { "Refreshed".into() });
            }
            ClickAction::SetPriority(prio) => {
                let ok = ProcessScanner::set_priority_class(pid, prio);
                st.reload_detail();
                st.status_msg = Some(if ok {
                    format!("{} → {}", if is_it { "Priorità" } else { "Priority" }, priority_class_name(prio))
                } else if is_it {
                    "Accesso negato (serve Admin)".into()
                } else {
                    "Access denied (Admin required)".into()
                });
            }
            ClickAction::EcoQos(en) => {
                let ok = ProcessScanner::set_process_ecoqos(pid, en);
                st.reload_detail();
                st.status_msg = Some(if ok {
                    if en { "EcoQoS ON".into() } else { "EcoQoS OFF".into() }
                } else if is_it {
                    "Impossibile cambiare EcoQoS".into()
                } else {
                    "Unable to change EcoQoS".into()
                });
            }
            ClickAction::Suspend => {
                let ok = ProcessScanner::suspend_process(pid);
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Processo sospeso",
                    "Process suspended",
                    "Impossibile sospendere",
                    "Unable to suspend",
                ));
            }
            ClickAction::Resume => {
                let ok = ProcessScanner::resume_process(pid);
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Processo ripreso",
                    "Process resumed",
                    "Impossibile riprendere",
                    "Unable to resume",
                ));
            }
            ClickAction::Kill => {
                let ok = ProcessScanner::kill_process(pid);
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Processo terminato",
                    "Process terminated",
                    "Impossibile terminare",
                    "Unable to terminate",
                ));
            }
            ClickAction::KillTree => {
                let (ok, fail) = ProcessScanner::kill_process_tree(pid, &st.ctx.all_procs);
                st.status_msg = Some(if is_it {
                    format!("Kill albero: {ok} terminati, {fail} falliti")
                } else {
                    format!("Kill tree: {ok} terminated, {fail} failed")
                });
            }
            ClickAction::SuspendTree => {
                let (ok, fail) = ProcessScanner::suspend_process_tree(pid, &st.ctx.all_procs);
                st.status_msg = Some(if is_it {
                    format!("Sospesi {ok} ({fail} falliti)")
                } else {
                    format!("Suspended {ok} ({fail} failed)")
                });
            }
            ClickAction::ResumeTree => {
                let (ok, fail) = ProcessScanner::resume_process_tree(pid, &st.ctx.all_procs);
                st.status_msg = Some(if is_it {
                    format!("Ripresi {ok} ({fail} falliti)")
                } else {
                    format!("Resumed {ok} ({fail} failed)")
                });
            }
            ClickAction::ToggleAffinityBit(bit) => {
                if bit < usize::BITS as usize {
                    st.pending_affinity ^= 1usize << bit;
                }
            }
            ClickAction::AffinityAll => {
                st.pending_affinity = st.detail.system_affinity_mask.unwrap_or(st.pending_affinity);
            }
            ClickAction::AffinityApply => {
                let ok = ProcessScanner::set_affinity_mask(pid, st.pending_affinity);
                st.reload_detail();
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Affinità CPU aggiornata",
                    "CPU affinity updated",
                    "Impossibile applicare affinità",
                    "Unable to set affinity",
                ));
            }
            ClickAction::ReloadHandles => {
                st.handles = None;
                st.start_handles_load();
            }
            ClickAction::ServiceStart(name) => {
                let ok = ServiceScanner::new().is_some_and(|s| s.start_service(&name));
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Servizio avviato",
                    "Service started",
                    "Impossibile avviare",
                    "Unable to start",
                ));
            }
            ClickAction::ServiceStop(name) => {
                let ok = ServiceScanner::new().is_some_and(|s| s.stop_service(&name));
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Servizio arrestato",
                    "Service stopped",
                    "Impossibile arrestare",
                    "Unable to stop",
                ));
            }
            ClickAction::CloseTcpV4 { local_ip, local_port, remote_ip, remote_port } => {
                let ok = SocketScanner::new()
                    .is_some_and(|sc| sc.close_tcp_v4(local_ip, local_port, remote_ip, remote_port));
                if ok {
                    let (own, kids) = scan_process_and_child_sockets(st.ctx.pid, &st.ctx.all_procs);
                    st.ctx.sockets = own;
                    st.child_sockets = kids;
                }
                st.status_msg = Some(status_bool(
                    ok,
                    is_it,
                    "Connessione TCP chiusa",
                    "TCP connection closed",
                    "Impossibile chiudere la connessione (può richiedere Admin)",
                    "Unable to close connection (may require Admin)",
                ));
            }
        }
        repaint = true;
    });
    if repaint {
        unsafe { InvalidateRect(hwnd, null(), 0) };
    }
}

fn status_bool(ok: bool, is_it: bool, it_ok: &str, en_ok: &str, it_err: &str, en_err: &str) -> String {
    match (ok, is_it) {
        (true, true) => it_ok.into(),
        (true, false) => en_ok.into(),
        (false, true) => it_err.into(),
        (false, false) => en_err.into(),
    }
}

unsafe fn draw_text(dc: HDC, x: i32, y: i32, text: &str, color: COLORREF) {
    unsafe { ui_theme::draw_text(dc, x, y, text, color) };
}

unsafe fn draw_button(dc: HDC, rc: RECT, label: &str, bg: COLORREF, border: COLORREF, fg: COLORREF) {
    unsafe { ui_theme::draw_button(dc, &rc, label, bg, border, fg) };
}

unsafe fn paint_detail(hwnd: HWND, hdc: HDC) {
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let w = rc.right.max(1);
    let h = rc.bottom.max(1);

    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, bmp.cast());
        SetBkMode(mem_dc, TRANSPARENT as i32);

        DETAIL_STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(st) = guard.as_mut() else { return };
            st.hit_regions.clear();

            let is_dark = st.is_dark;
            let is_it = st.is_it;
            let pal = UiPalette::for_theme(is_dark);
            let bg = pal.bg;
            let panel = pal.surface;
            let border = pal.border;
            let text = pal.text;
            let dim = pal.text_dim;
            let accent = pal.accent;
            let green = pal.green;
            let red = pal.red;
            let yellow = pal.yellow;

            let bg_br = CreateSolidBrush(bg);
            FillRect(mem_dc, &rc, bg_br);
            DeleteObject(bg_br);

            let pad = st.scale(14);
            let title_h = st.scale(40);
            let tab_h = st.scale(28).max(24);
            let header_total_h = title_h + tab_h + st.scale(10);
            let footer_h = st.scale(34);

            // Barra superiore unificata (identica a inspect_win)
            let top_rc = RECT { left: 0, top: 0, right: w, bottom: header_total_h };
            let hdr_br = CreateSolidBrush(pal.header_bg);
            FillRect(mem_dc, &top_rc, hdr_br);
            DeleteObject(hdr_br);

            // Intestazione
            SelectObject(mem_dc, st.fonts.title.cast());
            let orphan_tag = if st.ctx.is_orphan { if is_it { "  [ORFANO]" } else { "  [ORPHAN]" } } else { "" };
            draw_text(
                mem_dc,
                pad,
                st.scale(11),
                &format!("{}  (PID {}){orphan_tag}", st.ctx.name, st.ctx.pid),
                if st.ctx.is_orphan { yellow } else { text },
            );

            // Tab bar nello stile identico alla finestra principale + pulsante ? Info a destra
            let tab_labels: [&str; 7] = if is_it {
                ["Panoramica", "PE", "Ambiente", "Thread", "DLL", "Handle", "Servizi & Socket"]
            } else {
                ["Overview", "PE", "Environment", "Threads", "DLLs", "Handles", "Services & Sockets"]
            };
            SelectObject(mem_dc, st.fonts.small.cast());
            let mut tx = pad;
            let ty = title_h;
            for (i, label) in tab_labels.iter().enumerate() {
                let lw: Vec<u16> = label.encode_utf16().collect();
                let mut sz: windows_sys::Win32::Foundation::SIZE = zeroed();
                GetTextExtentPoint32W(mem_dc, lw.as_ptr(), lw.len() as i32, &mut sz);
                let tw = sz.cx + st.scale(22);
                let trc = RECT { left: tx, top: ty, right: tx + tw, bottom: ty + tab_h };
                st.tab_rects[i] = trc;
                let active = st.active_tab == ALL_TABS[i];
                if active {
                    ui_theme::draw_tab(mem_dc, &trc, label, true, &pal);
                } else {
                    let hbg = if st.hover_tab == Some(i) { pal.btn_hover } else { pal.btn_bg };
                    ui_theme::draw_button(
                        mem_dc,
                        &trc,
                        label,
                        hbg,
                        if st.hover_tab == Some(i) { pal.accent } else { pal.border },
                        pal.text_dim,
                    );
                }
                tx += tw + st.scale(4);
            }
            let info_w = st.scale(72);
            let irc = RECT { left: w - pad - info_w, top: ty, right: w - pad, bottom: ty + tab_h };
            st.info_btn_rect = irc;
            ui_theme::draw_button(
                mem_dc,
                &irc,
                if is_it { "? Info" } else { "? Help" },
                if st.show_info {
                    accent
                } else if st.hover_info {
                    pal.btn_hover
                } else {
                    pal.btn_bg
                },
                if st.show_info || st.hover_info { accent } else { border },
                if st.show_info { pal.accent_text } else { pal.cyan },
            );

            // Corpo scheda uniforme
            let content_top = header_total_h + st.scale(10);
            let content_bottom = h - footer_h;
            let info_h = if st.show_info { st.scale(50).max(44) } else { 0 };
            if st.show_info {
                let ibox =
                    RECT { left: pad, top: content_top, right: w - pad, bottom: content_top + info_h - st.scale(6) };
                ui_theme::draw_card(mem_dc, &ibox, pal.header_bg, accent);
                let (l1, l2) = st.active_tab.info_text(is_it);
                SelectObject(mem_dc, st.fonts.body.cast());
                draw_text(mem_dc, ibox.left + st.scale(10), ibox.top + st.scale(6), l1, text);
                draw_text(mem_dc, ibox.left + st.scale(10), ibox.top + st.scale(24), l2, dim);
            }
            let body_top = content_top + info_h;
            let panel_rc = RECT { left: pad, top: body_top, right: w - pad, bottom: content_bottom };
            if st.active_tab != DetailTab::Overview {
                ui_theme::draw_card(mem_dc, &panel_rc, panel, border);
            }

            let line_h = st.scale(21).max(19);
            let inner_x = pad + st.scale(14);
            let mut cy = body_top + st.scale(10) - st.scroll_y;
            let pad_bot = st.scale(4);
            let row_visible = |y: i32| y >= body_top - line_h && y < content_bottom - pad_bot;
            let hover_idx = st.hover_idx;
            let draw_action_btn = |dc: HDC,
                                   brc: RECT,
                                   lbl: &str,
                                   active: bool,
                                   fg: COLORREF,
                                   act: ClickAction,
                                   regions: &mut Vec<(RECT, ClickAction)>| {
                let idx = regions.len();
                let hovered = hover_idx == Some(idx);
                let fill = if active {
                    accent
                } else if hovered {
                    pal.btn_hover
                } else {
                    bg
                };
                let bdr = if active || hovered { accent } else { border };
                let tcol = if active { pal.accent_text } else { fg };
                draw_button(dc, brc, lbl, fill, bdr, tcol);
                regions.push((brc, act));
            };

            SelectObject(mem_dc, st.fonts.body.cast());

            let kv = |st: &DetailState, cy: &mut i32, k: &str, v: &str, vc: COLORREF| {
                if row_visible(*cy) {
                    SelectObject(mem_dc, st.fonts.small.cast());
                    draw_text(mem_dc, inner_x, *cy + st.scale(2), k, dim);
                    SelectObject(mem_dc, st.fonts.mono.cast());
                    draw_text(mem_dc, inner_x + st.scale(165), *cy, &truncate_chars(v, 108), vc);
                }
                *cy += line_h;
            };

            let draw_table_hdr = |dc: HDC, y: i32, txt: &str| {
                if row_visible(y) {
                    let hrc = RECT { left: pad + 1, top: y - 2, right: w - pad - st.scale(12), bottom: y + line_h - 1 };
                    let hb = CreateSolidBrush(pal.table_header);
                    FillRect(dc, &hrc, hb);
                    DeleteObject(hb);
                    SelectObject(dc, st.fonts.small.cast());
                    draw_text(dc, inner_x, y + 2, txt, accent);
                }
            };
            let draw_zebra = |dc: HDC, y: i32, idx: usize| {
                let zrc = RECT { left: pad + 1, top: y - 1, right: w - pad - st.scale(12), bottom: y + line_h - 1 };
                let zb = CreateSolidBrush(if idx.is_multiple_of(2) { pal.row_even } else { pal.row_odd });
                FillRect(dc, &zrc, zb);
                DeleteObject(zb);
            };

            match st.active_tab {
                DetailTab::Overview => {
                    // Card 1: Identità & Risorse
                    let c1_h = st.scale(26) + line_h * 8 + st.scale(10);
                    let c1_rc = RECT {
                        left: pad,
                        top: cy - st.scale(8),
                        right: w - pad - st.scale(14),
                        bottom: cy - st.scale(8) + c1_h,
                    };
                    ui_theme::draw_card(mem_dc, &c1_rc, panel, border);
                    if row_visible(cy) {
                        SelectObject(mem_dc, st.fonts.small.cast());
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it { "IDENTITÀ & RISORSE" } else { "IDENTITY & RESOURCES" },
                            accent,
                        );
                    }
                    cy += st.scale(22);

                    let exe = st.detail.exe_path.as_deref().unwrap_or("—");
                    let cmd = st.detail.command_line.as_deref().unwrap_or("—");
                    let cwd = st.detail.current_dir.as_deref().unwrap_or("—");
                    let prio = st.detail.priority_class.map_or("—", priority_class_name);
                    kv(st, &mut cy, if is_it { "Percorso exe:" } else { "Executable:" }, exe, text);
                    kv(st, &mut cy, "Command Line:", cmd, text);
                    kv(st, &mut cy, if is_it { "Cartella:" } else { "Working dir:" }, cwd, text);
                    kv(
                        st,
                        &mut cy,
                        if is_it { "Padre:" } else { "Parent:" },
                        &st.ctx.parent_label,
                        if st.ctx.is_orphan { yellow } else { text },
                    );
                    kv(
                        st,
                        &mut cy,
                        if is_it { "Sessione / Priorità:" } else { "Session / Priority:" },
                        &format!("{}  |  {prio}", st.ctx.session_id),
                        text,
                    );
                    let vram_str = st.vram_bytes.map_or_else(|| "—".into(), format_bytes);
                    kv(
                        st,
                        &mut cy,
                        "RAM (WS / Priv) / VRAM:",
                        &format!(
                            "{}  /  {}  |  VRAM: {vram_str}",
                            format_bytes(st.ctx.working_set_bytes),
                            format_bytes(st.ctx.private_bytes)
                        ),
                        text,
                    );
                    kv(
                        st,
                        &mut cy,
                        "Handle / GDI / USER:",
                        &format!(
                            "{}  |  GDI: {}  |  USER: {}",
                            st.ctx.handle_count, st.ctx.gdi_objects, st.ctx.user_objects
                        ),
                        text,
                    );
                    kv(
                        st,
                        &mut cy,
                        "I/O Read / Write:",
                        &format!("{}  /  {}", format_bytes(st.ctx.io_read_bytes), format_bytes(st.ctx.io_write_bytes)),
                        text,
                    );
                    cy += st.scale(18);

                    // Card 2: Azioni & Controllo
                    let btn_h = st.scale(26);
                    let c2_h = st.scale(28) + (btn_h + st.scale(10)) * 3 + st.scale(8);
                    let c2_rc = RECT {
                        left: pad,
                        top: cy - st.scale(8),
                        right: w - pad - st.scale(14),
                        bottom: cy - st.scale(8) + c2_h,
                    };
                    ui_theme::draw_card(mem_dc, &c2_rc, panel, border);
                    if row_visible(cy) {
                        SelectObject(mem_dc, st.fonts.small.cast());
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it { "AZIONI & CONTROLLO" } else { "ACTIONS & CONTROL" },
                            accent,
                        );
                    }
                    cy += st.scale(22);

                    SelectObject(mem_dc, st.fonts.small.cast());
                    let mut bx = inner_x;
                    let btns: [(&str, ClickAction, COLORREF, i32); 6] = [
                        (if is_it { "Apri percorso" } else { "Open folder" }, ClickAction::OpenLocation, text, 108),
                        (if is_it { "Copia CmdLine" } else { "Copy CmdLine" }, ClickAction::CopyCmdLine, text, 108),
                        (if is_it { "Copia Path" } else { "Copy Path" }, ClickAction::CopyExePath, text, 94),
                        ("EcoQoS ON", ClickAction::EcoQos(true), green, 92),
                        ("EcoQoS OFF", ClickAction::EcoQos(false), dim, 92),
                        (if is_it { "Aggiorna" } else { "Refresh" }, ClickAction::Refresh, accent, 94),
                    ];
                    for (lbl, act, col, bw_base) in btns {
                        let bw = st.scale(bw_base);
                        let brc = RECT { left: bx, top: cy, right: bx + bw, bottom: cy + btn_h };
                        if row_visible(cy) {
                            draw_action_btn(mem_dc, brc, lbl, false, col, act, &mut st.hit_regions);
                        }
                        bx += bw + st.scale(6);
                    }
                    cy += btn_h + st.scale(10);

                    if row_visible(cy) {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy + st.scale(5),
                            if is_it { "Priorità:" } else { "Priority:" },
                            dim,
                        );
                    }
                    let mut px = inner_x + st.scale(80);
                    for &(pval, it_l, en_l) in PRIO_OPTIONS {
                        let lbl = if is_it { it_l } else { en_l };
                        let bw = st.scale(78);
                        let brc = RECT { left: px, top: cy, right: px + bw, bottom: cy + btn_h };
                        let active = st.detail.priority_class == Some(pval);
                        if row_visible(cy) {
                            draw_action_btn(
                                mem_dc,
                                brc,
                                lbl,
                                active,
                                text,
                                ClickAction::SetPriority(pval),
                                &mut st.hit_regions,
                            );
                        }
                        px += bw + st.scale(6);
                    }
                    cy += btn_h + st.scale(10);

                    let mut ax = inner_x;
                    let act_btns: [(&str, ClickAction, COLORREF); 6] = [
                        (if is_it { "Sospendi" } else { "Suspend" }, ClickAction::Suspend, yellow),
                        (if is_it { "Riprendi" } else { "Resume" }, ClickAction::Resume, green),
                        ("Kill PID", ClickAction::Kill, red),
                        (if is_it { "Sospendi Albero" } else { "Suspend Tree" }, ClickAction::SuspendTree, yellow),
                        (if is_it { "Riprendi Albero" } else { "Resume Tree" }, ClickAction::ResumeTree, green),
                        ("Kill Tree", ClickAction::KillTree, red),
                    ];
                    for (lbl, act, col) in act_btns {
                        let bw = st.scale(112);
                        let brc = RECT { left: ax, top: cy, right: ax + bw, bottom: cy + btn_h };
                        if row_visible(cy) {
                            draw_action_btn(mem_dc, brc, lbl, false, col, act, &mut st.hit_regions);
                        }
                        ax += bw + st.scale(6);
                    }
                    cy += btn_h + st.scale(24);

                    // Card 3: Affinità CPU
                    let sys_mask = st.detail.system_affinity_mask.unwrap_or(0);
                    let total_cores = sys_mask.count_ones();
                    let sel_cores = (st.pending_affinity & sys_mask).count_ones();
                    let chip_w = st.scale(34);
                    let chip_h = st.scale(24);
                    let max_x = w - pad - st.scale(28);
                    let per_row = ((max_x - inner_x).max(chip_w) / (chip_w + st.scale(4))).max(1) as u32;
                    let chip_rows = total_cores.max(1).div_ceil(per_row) as i32;
                    let c3_h = st.scale(32) + chip_rows * (chip_h + st.scale(4)) + btn_h + st.scale(20);
                    let c3_rc = RECT {
                        left: pad,
                        top: cy - st.scale(8),
                        right: w - pad - st.scale(14),
                        bottom: cy - st.scale(8) + c3_h,
                    };
                    ui_theme::draw_card(mem_dc, &c3_rc, panel, border);
                    if row_visible(cy) {
                        SelectObject(mem_dc, st.fonts.small.cast());
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            &format!(
                                "{} ({sel_cores}/{total_cores} core)",
                                if is_it { "AFFINITÀ CPU" } else { "CPU AFFINITY" }
                            ),
                            accent,
                        );
                    }
                    cy += st.scale(22);
                    let mut cx = inner_x;
                    for bit in 0..usize::BITS as usize {
                        if (sys_mask & (1usize << bit)) == 0 {
                            continue;
                        }
                        if cx + chip_w > max_x {
                            cx = inner_x;
                            cy += chip_h + st.scale(4);
                        }
                        let on = (st.pending_affinity & (1usize << bit)) != 0;
                        let crc = RECT { left: cx, top: cy, right: cx + chip_w, bottom: cy + chip_h };
                        if row_visible(cy) {
                            draw_action_btn(
                                mem_dc,
                                crc,
                                &bit.to_string(),
                                on,
                                dim,
                                ClickAction::ToggleAffinityBit(bit),
                                &mut st.hit_regions,
                            );
                        }
                        cx += chip_w + st.scale(4);
                    }
                    cy += chip_h + st.scale(10);
                    let all_rc = RECT { left: inner_x, top: cy, right: inner_x + st.scale(84), bottom: cy + btn_h };
                    let app_rc = RECT {
                        left: inner_x + st.scale(92),
                        top: cy,
                        right: inner_x + st.scale(190),
                        bottom: cy + btn_h,
                    };
                    if row_visible(cy) {
                        draw_action_btn(
                            mem_dc,
                            all_rc,
                            if is_it { "Tutti" } else { "All" },
                            false,
                            text,
                            ClickAction::AffinityAll,
                            &mut st.hit_regions,
                        );
                        draw_action_btn(
                            mem_dc,
                            app_rc,
                            if is_it { "Applica" } else { "Apply" },
                            true,
                            text,
                            ClickAction::AffinityApply,
                            &mut st.hit_regions,
                        );
                    }
                }
                DetailTab::Pe => match &st.detail.pe_info {
                    Some(Ok(pe)) => {
                        kv(
                            st,
                            &mut cy,
                            if is_it { "Formato / Arch:" } else { "Format / Arch:" },
                            &format!("{}  |  {}", if pe.is_pe32_plus { "PE32+" } else { "PE32" }, pe.arch_name()),
                            text,
                        );
                        kv(st, &mut cy, if is_it { "Sottosistema:" } else { "Subsystem:" }, pe.subsystem_name(), text);
                        kv(st, &mut cy, "Build timestamp:", &format_unix_utc(pe.timestamp_unix), text);
                        let dlf = pe.dependent_load_flags.map_or_else(|| "—".into(), |f| format!("0x{f:04X}"));
                        kv(
                            st,
                            &mut cy,
                            "Hardening:",
                            &format!(
                                "ASLR:{}  HighEnt:{}  DEP:{}  CFG:{}  DLF:{dlf}",
                                yn(pe.aslr),
                                yn(pe.high_entropy_aslr),
                                yn(pe.dep),
                                yn(pe.cfg)
                            ),
                            if pe.aslr && pe.dep { green } else { yellow },
                        );
                        if !pe.missing_imports.is_empty() {
                            kv(
                                st,
                                &mut cy,
                                if is_it { "DLL MANCANTI:" } else { "MISSING DLLs:" },
                                &format!("{}", pe.missing_imports.len()),
                                red,
                            );
                            for m in &pe.missing_imports {
                                if row_visible(cy) {
                                    SelectObject(mem_dc, st.fonts.mono.cast());
                                    draw_text(mem_dc, inner_x + st.scale(16), cy, &format!("✗ {m}"), red);
                                }
                                cy += line_h;
                            }
                        } else {
                            kv(st, &mut cy, if is_it { "DLL mancanti:" } else { "Missing DLLs:" }, "0 (OK)", green);
                        }
                        kv(
                            st,
                            &mut cy,
                            if is_it { "Import statici:" } else { "Static imports:" },
                            &format!("{}  (delay: {})", pe.imports.len(), pe.delay_imports.len()),
                            accent,
                        );
                        for dll in &pe.imports {
                            if row_visible(cy) {
                                SelectObject(mem_dc, st.fonts.mono.cast());
                                draw_text(mem_dc, inner_x + st.scale(16), cy, dll, text);
                            }
                            cy += line_h;
                        }
                        if !pe.delay_imports.is_empty() {
                            kv(st, &mut cy, "Delay imports:", &format!("{}", pe.delay_imports.len()), dim);
                            for dll in &pe.delay_imports {
                                if row_visible(cy) {
                                    SelectObject(mem_dc, st.fonts.mono.cast());
                                    draw_text(mem_dc, inner_x + st.scale(16), cy, dll, dim);
                                }
                                cy += line_h;
                            }
                        }
                    }
                    Some(Err(e)) => {
                        draw_text(mem_dc, inner_x, cy, &format!("PE error: {e}"), red);
                    }
                    None => {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Percorso eseguibile non accessibile."
                            } else {
                                "Executable path not accessible."
                            },
                            dim,
                        );
                    }
                },
                DetailTab::Env => {
                    if !st.detail.peb_accessible || st.detail.env_vars.is_empty() {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Variabili ambiente non leggibili (processo protetto o serve avvio come Admin)."
                            } else {
                                "Environment variables inaccessible (protected process or Admin required)."
                            },
                            dim,
                        );
                    } else {
                        draw_table_hdr(mem_dc, cy, if is_it { "VARIABILE = VALORE" } else { "VARIABLE = VALUE" });
                        cy += line_h + 2;
                        for (idx, (k, v)) in st.detail.env_vars.iter().enumerate() {
                            if row_visible(cy) {
                                draw_zebra(mem_dc, cy, idx);
                                SelectObject(mem_dc, st.fonts.mono.cast());
                                draw_text(mem_dc, inner_x, cy, &truncate_chars(&format!("{k} = {v}"), 125), text);
                            }
                            cy += line_h;
                        }
                    }
                }
                DetailTab::Threads => {
                    draw_table_hdr(
                        mem_dc,
                        cy,
                        "TID       Prio   Stato              Wait Reason (NT)       CtxSw         CPU ms    StartAddr",
                    );
                    cy += line_h + 2;
                    SelectObject(mem_dc, st.fonts.mono.cast());
                    for (idx, t) in st.detail.threads.iter().enumerate() {
                        if row_visible(cy) {
                            draw_zebra(mem_dc, cy, idx);
                            let line = format!(
                                "{:<9} {:<6} {:<18} {:<22} {:<13} {:<9} 0x{:X}",
                                t.tid,
                                t.priority,
                                t.state_name(),
                                t.wait_reason_name(),
                                t.context_switches,
                                t.cpu_time_100ns / 10_000,
                                t.start_addr
                            );
                            draw_text(mem_dc, inner_x, cy, &line, text);
                        }
                        cy += line_h;
                    }
                }
                DetailTab::Modules => {
                    if st.detail.modules.is_empty() {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Nessun modulo accessibile (serve Admin)."
                            } else {
                                "No modules accessible (Admin required)."
                            },
                            dim,
                        );
                    } else {
                        draw_table_hdr(
                            mem_dc,
                            cy,
                            if is_it {
                                "MODULO                     BASE             DIM         PERCORSO"
                            } else {
                                "MODULE                     BASE             SIZE        PATH"
                            },
                        );
                        cy += line_h + 2;
                        for (idx, m) in st.detail.modules.iter().enumerate() {
                            if row_visible(cy) {
                                draw_zebra(mem_dc, cy, idx);
                                SelectObject(mem_dc, st.fonts.mono.cast());
                                let line = format!(
                                    "{:<26} 0x{:012X}  {:>7} KiB  {}",
                                    truncate_chars(&m.name, 25),
                                    m.base_addr,
                                    m.size_bytes / 1024,
                                    truncate_chars(&m.path, 70)
                                );
                                draw_text(mem_dc, inner_x, cy, &line, text);
                            }
                            cy += line_h;
                        }
                    }
                }
                DetailTab::Handles => {
                    let r_rc =
                        RECT { left: inner_x, top: cy, right: inner_x + st.scale(130), bottom: cy + st.scale(24) };
                    if row_visible(cy) {
                        SelectObject(mem_dc, st.fonts.small.cast());
                        draw_action_btn(
                            mem_dc,
                            r_rc,
                            if is_it { "Ricarica handle" } else { "Reload handles" },
                            false,
                            accent,
                            ClickAction::ReloadHandles,
                            &mut st.hit_regions,
                        );
                    }
                    cy += st.scale(30);

                    if st.handles_loading {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            if is_it { "Scansione handle in corso (async)…" } else { "Scanning handles (async)…" },
                            yellow,
                        );
                    } else if let Some(res) = &st.handles {
                        if res.access_denied {
                            draw_text(
                                mem_dc,
                                inner_x,
                                cy,
                                if is_it {
                                    "Accesso negato: avvia come Amministratore."
                                } else {
                                    "Access denied: restart as Admin."
                                },
                                red,
                            );
                        } else {
                            let summary = if res.truncated {
                                format!("Mostrati {} / {} handle", res.handles.len(), res.total_found)
                            } else {
                                format!("Totale: {} handle", res.total_found)
                            };
                            draw_text(mem_dc, inner_x, cy, &summary, dim);
                            cy += line_h;
                            SelectObject(mem_dc, st.fonts.mono.cast());
                            for hinfo in &res.handles {
                                if row_visible(cy) {
                                    let line = format!(
                                        "0x{:04X}  {:<16}  0x{:06X}  {}",
                                        hinfo.handle_value,
                                        truncate_chars(&hinfo.object_type, 16),
                                        hinfo.granted_access,
                                        truncate_chars(&hinfo.name, 75)
                                    );
                                    draw_text(mem_dc, inner_x, cy, &line, text);
                                }
                                cy += line_h;
                            }
                        }
                    }
                }
                DetailTab::ServicesSockets => {
                    SelectObject(mem_dc, st.fonts.small.cast());
                    if row_visible(cy) {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            &format!(
                                "{} ({})",
                                if is_it { "Servizi Windows ospitati" } else { "Hosted Windows services" },
                                st.ctx.services.len()
                            ),
                            accent,
                        );
                    }
                    cy += line_h;
                    if st.ctx.services.is_empty() {
                        if row_visible(cy) {
                            draw_text(mem_dc, inner_x + st.scale(10), cy, "—", dim);
                        }
                        cy += line_h;
                    } else {
                        for svc in &st.ctx.services {
                            if row_visible(cy) {
                                SelectObject(mem_dc, st.fonts.mono.cast());
                                let running = svc.state.as_str() == "Running";
                                draw_text(
                                    mem_dc,
                                    inner_x + st.scale(8),
                                    cy,
                                    &truncate_chars(
                                        &format!("{}  —  {}  [{}]", svc.name, svc.display_name, svc.state.as_str()),
                                        82,
                                    ),
                                    if running { green } else { dim },
                                );
                                let brc = RECT {
                                    left: w - pad - st.scale(96),
                                    top: cy,
                                    right: w - pad - st.scale(16),
                                    bottom: cy + st.scale(18),
                                };
                                SelectObject(mem_dc, st.fonts.small.cast());
                                if running {
                                    draw_action_btn(
                                        mem_dc,
                                        brc,
                                        "Stop",
                                        false,
                                        red,
                                        ClickAction::ServiceStop(svc.name.clone()),
                                        &mut st.hit_regions,
                                    );
                                } else {
                                    draw_action_btn(
                                        mem_dc,
                                        brc,
                                        "Start",
                                        false,
                                        green,
                                        ClickAction::ServiceStart(svc.name.clone()),
                                        &mut st.hit_regions,
                                    );
                                }
                            }
                            cy += line_h + st.scale(2);
                        }
                    }

                    cy += st.scale(10);
                    SelectObject(mem_dc, st.fonts.small.cast());
                    if row_visible(cy) {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            &format!(
                                "{} ({})",
                                if is_it { "Connessioni TCP/UDP" } else { "TCP/UDP sockets" },
                                st.ctx.sockets.len()
                            ),
                            accent,
                        );
                    }
                    cy += line_h;
                    for s in &st.ctx.sockets {
                        if row_visible(cy) {
                            SelectObject(mem_dc, st.fonts.mono.cast());
                            let loc = format!("{}:{}", s.local_addr, s.local_port);
                            let rem = match (s.remote_addr, s.remote_port) {
                                (Some(a), Some(p)) => format!("{a}:{p} [{}]", a.scope().badge()),
                                _ => "*:*".into(),
                            };
                            let st_name = s.state.map_or("UDP", |x| x.as_str());
                            let line = format!("{:<4} {:<26} -> {:<30} {}", s.protocol.as_str(), loc, rem, st_name);
                            draw_text(mem_dc, inner_x + st.scale(8), cy, &line, text);
                            if s.protocol == SocketProtocol::Tcp
                                && s.state != Some(TcpState::Listening)
                                && let (IpAddrKind::V4(lip), Some(IpAddrKind::V4(rip)), Some(rp)) =
                                    (s.local_addr, s.remote_addr, s.remote_port)
                                && rip != [0, 0, 0, 0]
                            {
                                let brc = RECT {
                                    left: w - pad - st.scale(96),
                                    top: cy,
                                    right: w - pad - st.scale(16),
                                    bottom: cy + st.scale(18),
                                };
                                SelectObject(mem_dc, st.fonts.small.cast());
                                draw_action_btn(
                                    mem_dc,
                                    brc,
                                    if is_it { "Chiudi" } else { "Close" },
                                    false,
                                    red,
                                    ClickAction::CloseTcpV4 {
                                        local_ip: lip,
                                        local_port: s.local_port,
                                        remote_ip: rip,
                                        remote_port: rp,
                                    },
                                    &mut st.hit_regions,
                                );
                            }
                        }
                        cy += line_h + st.scale(2);
                    }

                    cy += st.scale(10);
                    SelectObject(mem_dc, st.fonts.small.cast());
                    if row_visible(cy) {
                        draw_text(
                            mem_dc,
                            inner_x,
                            cy,
                            &format!(
                                "{} ({})",
                                if is_it {
                                    "Connessioni dei processi figli (terminale / albero)"
                                } else {
                                    "Child process connections (terminal / tree)"
                                },
                                st.child_sockets.len()
                            ),
                            accent,
                        );
                    }
                    cy += line_h;
                    if st.child_sockets.is_empty() {
                        if row_visible(cy) {
                            SelectObject(mem_dc, st.fonts.mono.cast());
                            draw_text(
                                mem_dc,
                                inner_x + st.scale(8),
                                cy,
                                if is_it {
                                    "Nessuna connessione attiva nei processi figli."
                                } else {
                                    "No active connections in child processes."
                                },
                                dim,
                            );
                        }
                    } else {
                        for (cpid, cname, s) in &st.child_sockets {
                            if row_visible(cy) {
                                SelectObject(mem_dc, st.fonts.mono.cast());
                                let loc = format!("{}:{}", s.local_addr, s.local_port);
                                let rem = match (s.remote_addr, s.remote_port) {
                                    (Some(a), Some(p)) => format!("{a}:{p}"),
                                    _ => "*:*".into(),
                                };
                                let st_name = s.state.map_or("UDP", |x| x.as_str());
                                let tag = truncate_chars(&format!("{cname}:{cpid}"), 22);
                                let line = format!(
                                    "[{tag:<22}] {:<4} {:<21} -> {:<22} {st_name}",
                                    s.protocol.as_str(),
                                    loc,
                                    rem
                                );
                                draw_text(mem_dc, inner_x + st.scale(8), cy, &line, text);
                                if s.protocol == SocketProtocol::Tcp
                                    && s.state != Some(TcpState::Listening)
                                    && let (IpAddrKind::V4(lip), Some(IpAddrKind::V4(rip)), Some(rp)) =
                                        (s.local_addr, s.remote_addr, s.remote_port)
                                    && rip != [0, 0, 0, 0]
                                {
                                    let brc = RECT {
                                        left: w - pad - st.scale(96),
                                        top: cy,
                                        right: w - pad - st.scale(16),
                                        bottom: cy + st.scale(18),
                                    };
                                    SelectObject(mem_dc, st.fonts.small.cast());
                                    draw_action_btn(
                                        mem_dc,
                                        brc,
                                        if is_it { "Chiudi" } else { "Close" },
                                        false,
                                        red,
                                        ClickAction::CloseTcpV4 {
                                            local_ip: lip,
                                            local_port: s.local_port,
                                            remote_ip: rip,
                                            remote_port: rp,
                                        },
                                        &mut st.hit_regions,
                                    );
                                }
                            }
                            cy += line_h + st.scale(2);
                        }
                    }
                }
            }

            // Scrollbar uniforme sul bordo destro del pannello
            let line_count = st.content_line_count();
            let max_s = st.max_scroll_for_lines(h, line_count);
            let sb_w = st.scale(10).max(8);
            ui_theme::draw_scrollbar(
                mem_dc,
                ui_theme::ScrollbarSpec {
                    x: w - pad - sb_w - 1,
                    width: sb_w,
                    top: content_top + 1,
                    bottom: content_bottom - 1,
                    scroll_y: st.scroll_y,
                    max_scroll: max_s,
                    total_h: line_count as i32 * line_h,
                    min_thumb: st.scale(24).max(20),
                    is_dark,
                },
            );

            // Footer status + hint live al passaggio del mouse su qualsiasi pulsante
            let foot_rc = RECT { left: 0, top: h - footer_h, right: w, bottom: h };
            let f_br = CreateSolidBrush(pal.header_bg);
            FillRect(mem_dc, &foot_rc, f_br);
            DeleteObject(f_br);
            SelectObject(mem_dc, st.fonts.small.cast());
            let hint_owned = st.hover_idx.and_then(|i| st.hit_regions.get(i)).map(|(_, a)| a.hint(is_it));
            let footer_txt = if let Some(hint) = hint_owned {
                hint
            } else if st.hover_info {
                if is_it { "Mostra o nasconde la guida di questa scheda" } else { "Show or hide help for this tab" }
            } else {
                st.status_msg.as_deref().unwrap_or(if is_it {
                    "Rotella per scorrere  •  F5 aggiorna  •  Esc chiude"
                } else {
                    "Mouse wheel to scroll  •  F5 refresh  •  Esc close"
                })
            };
            draw_text(
                mem_dc,
                pad,
                h - footer_h + st.scale(10),
                footer_txt,
                if hint_owned.is_some() || st.hover_info { pal.cyan } else { dim },
            );
        });

        BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(bmp.cast());
        DeleteDC(mem_dc);
    }
}

fn yn(v: bool) -> &'static str {
    if v { "ON" } else { "off" }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Converte uno Unix timestamp (secondi) in stringa UTC `YYYY-MM-DD HH:MM`.
fn format_unix_utc(secs: u32) -> String {
    if secs == 0 {
        return "—".into();
    }
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_timestamp_utc() {
        assert_eq!(format_unix_utc(0), "—");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14 22:13 UTC");
    }

    #[test]
    fn collects_descendants_and_guards_pid_reuse() {
        let mk = |pid, ppid, ct, name: &str| ProcessRecord {
            pid,
            ppid,
            create_time_100ns: ct,
            name: name.into(),
            threads: 1,
            handle_count: 1,
            gdi_objects: 0,
            user_objects: 0,
            session_id: 1,
            base_priority: 8,
            working_set_bytes: 0,
            private_bytes: 0,
            cpu_time_100ns: 0,
            io_read_bytes: 0,
            io_write_bytes: 0,
        };
        let procs = vec![
            mk(100, 4, 1000, "WindowsTerminal.exe"),
            mk(200, 100, 1050, "pwsh.exe"),
            mk(300, 200, 1100, "claude.exe"),
            mk(400, 100, 900, "reused.exe"), // più vecchio del padre -> PID riutilizzato!
        ];
        let d = collect_descendant_pids(100, &procs);
        assert!(d.iter().any(|(pid, n)| *pid == 200 && n == "pwsh.exe"));
        assert!(d.iter().any(|(pid, n)| *pid == 300 && n == "claude.exe"));
        assert!(!d.iter().any(|(pid, _)| *pid == 400 || *pid == 100));
    }
}
