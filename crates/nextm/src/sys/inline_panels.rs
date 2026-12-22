//! Sotto-pannelli inline renderizzati direttamente dentro `InspectWindow` (ZERO finestre popup extra!).
//!
//! Filosofia KISS: una voce per argomento, campi numerici reali modificabili a mano (non solo tasti ciclici)
//! e un pulsante **`? Info`** su ogni clip/strumento che spiega cos'è e come si usa.
//!
//! - **Rete**: `[Connessioni]` (tabella), `[Feed Live]`, `[Interfacce & IP]`
//! - **Sistema**: `[Servizi]` (tabella), `[Avvio]` (tabella), `[Dischi & SMART]`, `[Privacy (Mic/Cam)]`, `[Eventi & Crash]`
//! - **Strumenti**: `[ClickPaste]`, `[Tieni Sveglio]`, `[Azioni rapide]`, `[Diagnostica]`
//! - **Cerca ovunque**: vista unificata inline sotto **Impostazioni** (`Ctrl+K`, include Lock Finder file/porte)

use core::cell::Cell;
use core::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use nextm_metrics::disk::MountedDisk;
use nextm_metrics::inspect::SocketInfo;
use nextm_metrics::sys::disk::scan_mounted_disks;
use nextm_metrics::sys::event_log::{self, EventLogEntry};
use nextm_metrics::sys::inspect_engine::InspectEngine;
use nextm_metrics::sys::installer_diff::{InstallerDiff, InstallerSnapshot};
use nextm_metrics::sys::net_diag::{self, NetDiagSnapshot};
use nextm_metrics::sys::privacy::{self, PrivacyStatus};
use nextm_metrics::sys::proc_history::ProcHistoryCatcher;
use nextm_metrics::sys::smart::{self, SmartScanResult};
use nextm_metrics::sys::sockets::{SocketDeltaTracker, SocketEventKind, SocketScanner};
use nextm_metrics::sys::startup::StartupScanner;
use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HDC, HFONT, InvalidateRect, ScreenToClient, SelectObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, ES_AUTOHSCROLL, ES_NUMBER, GWLP_WNDPROC, GetParent, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, IsWindowVisible, PostMessageW, SW_HIDE, SW_SHOW, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WM_CHAR, WM_KEYDOWN, WM_SETFONT, WNDPROC, WS_BORDER,
    WS_CHILD,
};

use crate::app::{CMD_CLICKPASTE_CLEAR_AFTER, CMD_CLICKPASTE_TRIM, CMD_CLICKPASTE_VK_FALLBACK};
use crate::sys::clickpaste::{self, ClickPasteConfig, NewlineMode};
use crate::sys::crosshair;
use crate::sys::inspect_win::{copy_to_clipboard, format_bytes};
use crate::sys::power_tools::{self, CaffeineMode};
use crate::sys::quick_search::{self, HitItem, HitTarget};
use crate::sys::spike::{self, SpikeRecord};
use crate::sys::ui_theme::{self, ScrollbarSpec, UiPalette};

/// Messaggio postato su `InspectWindow` al termine di operazioni async (ping, event log, spike).
pub const WM_INLINE_ASYNC: u32 = 0x8000 + 77;
/// Messaggio postato da `qs_edit_wndproc` per `↑`, `↓` o `Invio` senza rientrare su `STATE`.
pub const WM_INLINE_SEARCH_KEY: u32 = 0x8000 + 78;

const IDC_CP_DELAY: usize = 2001;
const IDC_CP_START: usize = 2002;
const IDC_CP_MAX: usize = 2003;
const IDC_CAF_MINS: usize = 2004;
pub const IDC_QS_EDIT: usize = 2005;

thread_local! {
    static PREV_QS_EDIT_PROC: Cell<WNDPROC> = const { Cell::new(None) };
}

unsafe extern "system" fn qs_edit_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN if matches!(wparam as u32, 0x0D | 0x26 | 0x28) => {
            let parent = unsafe { GetParent(hwnd) };
            if !parent.is_null() {
                unsafe { PostMessageW(parent, WM_INLINE_SEARCH_KEY, wparam, 0) };
            }
            return 0;
        }
        WM_CHAR if matches!(wparam as u32, 0x0A | 0x0D) => return 0,
        _ => {}
    }
    let prev = PREV_QS_EDIT_PROC.get();
    unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
}

/// Quale vista inline è attiva dentro `InspectWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineView {
    None,
    NetFeed,
    NetWifi,
    Smart,
    Events,
    ClickPaste,
    Caffeine,
    Privacy,
    QuickActions,
    Diagnostics,
    Search,
}

impl InlineView {
    pub fn info_text(self, is_it: bool) -> (&'static str, &'static str) {
        match (self, is_it) {
            (Self::NetFeed, true) => (
                "Cos'è: feed in tempo reale delle connessioni TCP/UDP appena aperte (+) o chiuse (-).",
                "Come si usa: lascialo aperto mentre avvii un'app per vedere subito a quali IP/porte si collega. Usa Pausa per leggere.",
            ),
            (Self::NetFeed, false) => (
                "What: real-time feed of TCP/UDP connections as they open (+) or close (-).",
                "How: leave it open while launching an app to see which IPs/ports it contacts. Use Pause to inspect.",
            ),
            (Self::NetWifi, true) => (
                "Cos'è: mostra IP pubblico Internet, ping verso gateway/DNS e tutte le interfacce di rete attive.",
                "Come si usa: premi Aggiorna per rilevare IP pubblico, gateway, server DNS in uso e velocità di ogni scheda (Ethernet/Wi-Fi/VPN).",
            ),
            (Self::NetWifi, false) => (
                "What: shows public Internet IP, gateway/DNS ping RTT, and every active network adapter.",
                "How: click Refresh to detect your public IP, gateways, active DNS servers and link speed (Ethernet/Wi-Fi/VPN).",
            ),
            (Self::Smart, true) => (
                "Cos'è: stato di salute hardware S.M.A.R.T. dei dischi NVMe e spazio libero sui volumi.",
                "Come si usa: controlla vita residua %, temperatura ed errori media. Per leggere i log NVMe avvia nextm come Admin.",
            ),
            (Self::Smart, false) => (
                "What: NVMe S.M.A.R.T. hardware health metrics and free space across mounted volumes.",
                "How: monitor remaining life %, temperature and media errors. Run nextm as Admin to read NVMe health logs.",
            ),
            (Self::Events, true) => (
                "Cos'è: ultimi crash applicativi, blocchi e spegnimenti anomali dal registro Eventi di Windows.",
                "Come si usa: premi Aggiorna per rileggere gli eventi (ID 1000/1002, Kernel-Power 41, Disk, WHEA) o Copia report.",
            ),
            (Self::Events, false) => (
                "What: recent app crashes, hangs and unexpected shutdowns from the Windows Event Log.",
                "How: click Refresh to reload events (ID 1000/1002, Kernel-Power 41, Disk, WHEA) or Copy report.",
            ),
            (Self::ClickPaste, true) => (
                "Cos'è: digita il testo negli appunti come tasti reali (funziona dove Ctrl+V è bloccato).",
                "Come si usa: imposta i valori a mano, premi Applica, poi usa Mirino ora (o clicca l'icona tray). STOP immediato: Win+Esc / Esc.",
            ),
            (Self::ClickPaste, false) => (
                "What: types clipboard text as real keystrokes (works where Ctrl+V is blocked).",
                "How: enter values manually, click Apply, then click Target now (or the tray icon). Instant STOP: Win+Esc / Esc.",
            ),
            (Self::Caffeine, true) => (
                "Cos'è: impedisce al PC e allo schermo di andare in sospensione tramite Windows Power API.",
                "Come si usa: scrivi i minuti desiderati (0 = sempre attivo finché non lo disattivi) e premi Attiva.",
            ),
            (Self::Caffeine, false) => (
                "What: prevents the PC and screen from sleeping via Windows Power API.",
                "How: type the duration in minutes (0 = always on until stopped) and click Activate.",
            ),
            (Self::Privacy, true) => (
                "Cos'è: controlla quali app stanno usando microfono o webcam secondo il ConsentStore di Windows.",
                "Come si usa: premi Aggiorna per controllare i processi attivi in tempo reale. È in sola lettura.",
            ),
            (Self::Privacy, false) => (
                "What: checks which apps are using your microphone or webcam via Windows ConsentStore.",
                "How: click Refresh to check active apps right now. Read-only monitoring.",
            ),
            (Self::QuickActions, true) => (
                "Cos'è: scorciatoie rapide di sistema e rete raccolte in un unico punto.",
                "Come si usa: scegli l'azione (Mirino Finestra→PID per ispezionare un programma, Flush DNS, copia IPv4).",
            ),
            (Self::QuickActions, false) => (
                "What: handy one-click system and network shortcuts in one place.",
                "How: trigger Window→PID crosshair to inspect an app, Flush DNS, or copy local IPv4.",
            ),
            (Self::Search, true) => (
                "Cos'è: ricerca globale unificata su processi, :porte, reti/IP, file bloccati, servizi, avvio, dischi, privacy, crash e viste.",
                "Come si usa: scrivi testo libero, :8080 per porta esatta, o C:\\percorso\\file per trovare chi lo blocca. Usa ↑↓ e Invio (o clic).",
            ),
            (Self::Search, false) => (
                "What: unified search across processes, :ports, net/IP, locked files, services, startup, disks, privacy, crashes and views.",
                "How: type text, :8080 for exact port, or C:\\path\\file to find lockers. Use ↑↓ and Enter (or click).",
            ),
            _ => ("", ""),
        }
    }
}

/// Gestisce posizionamento/visibilità di un controllo `EDIT` figlio fuori dal borrow di `STATE`.
pub type PendingEditOp = (HWND, Option<(i32, i32, i32, i32)>);

/// Controlli `EDIT` reali per ClickPaste, Tieni Sveglio e Cerca ovunque.
struct InlineEditors {
    cp_delay: HWND,
    cp_start: HWND,
    cp_max: HWND,
    caf_mins: HWND,
    qs_edit: HWND,
}

impl InlineEditors {
    fn create(parent: HWND, font: HFONT) -> Self {
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let make = |id: usize, initial: &str, numeric: bool| -> HWND {
            let wide: Vec<u16> = initial.encode_utf16().chain(core::iter::once(0)).collect();
            let style = WS_CHILD | WS_BORDER | (ES_AUTOHSCROLL as u32) | if numeric { ES_NUMBER as u32 } else { 0 };
            let hw = unsafe {
                CreateWindowExW(
                    0,
                    wide!("EDIT").as_ptr(),
                    wide.as_ptr(),
                    style,
                    0,
                    0,
                    60,
                    22,
                    parent,
                    id as _,
                    hinst,
                    null(),
                )
            };
            if !hw.is_null() && !font.is_null() {
                unsafe { SendMessageW(hw, WM_SETFONT, font as usize, 1) };
            }
            hw
        };
        let s = crate::app::get_settings_snapshot().map(|(x, _, _)| x).unwrap_or_default();
        let qs_edit = make(IDC_QS_EDIT, "", false);
        if !qs_edit.is_null() {
            let prev =
                unsafe { SetWindowLongPtrW(qs_edit, GWLP_WNDPROC, qs_edit_wndproc as *const () as usize as isize) };
            if prev != 0 {
                PREV_QS_EDIT_PROC.set(unsafe { core::mem::transmute::<isize, WNDPROC>(prev) });
            }
        }
        Self {
            cp_delay: make(IDC_CP_DELAY, &s.clickpaste_delay_ms.to_string(), true),
            cp_start: make(IDC_CP_START, &s.clickpaste_start_delay_ms.to_string(), true),
            cp_max: make(IDC_CP_MAX, &s.clickpaste_max_chars.to_string(), true),
            caf_mins: make(IDC_CAF_MINS, "60", true),
            qs_edit,
        }
    }

    fn all(&self) -> [HWND; 5] {
        [self.cp_delay, self.cp_start, self.cp_max, self.caf_mins, self.qs_edit]
    }
}

/// Applica visibilità e posizione dei controlli `EDIT` inline fuori dal borrow di `STATE`.
/// Restituisce `true` se almeno un controllo è stato spostato/mostrato/nascosto (così il parent
/// ridisegna una sola volta pulendo le vecchie aree `WS_CLIPCHILDREN`).
pub fn apply_pending_edits(ops: &[PendingEditOp]) -> bool {
    let mut changed = false;
    for &(hwnd, rect) in ops {
        if hwnd.is_null() {
            continue;
        }
        unsafe {
            let currently_vis = IsWindowVisible(hwnd) != 0;
            match rect {
                Some((x, y, w, h)) => {
                    let tw = w.max(24);
                    let th = h.max(18);
                    let mut wr: RECT = core::mem::zeroed();
                    let mut same_pos = false;
                    if GetWindowRect(hwnd, &mut wr) != 0 {
                        let parent = GetParent(hwnd);
                        let mut pt = POINT { x: wr.left, y: wr.top };
                        if !parent.is_null() {
                            ScreenToClient(parent, &mut pt);
                        }
                        same_pos = pt.x == x && pt.y == y && (wr.right - wr.left) == tw && (wr.bottom - wr.top) == th;
                    }
                    if currently_vis && same_pos {
                        continue;
                    }
                    changed = true;
                    // SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS
                    SetWindowPos(hwnd, null_mut(), x, y, tw, th, 0x0004 | 0x0010 | 0x0100);
                    ShowWindow(hwnd, SW_SHOW);
                    InvalidateRect(hwnd, null(), 1);
                }
                None => {
                    if !currently_vis {
                        continue;
                    }
                    changed = true;
                    ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }
    changed
}

fn read_edit_text(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let got = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..got.max(0) as usize])
}

fn read_edit_u32(hwnd: HWND) -> Option<u32> {
    if hwnd.is_null() {
        return None;
    }
    let txt = read_edit_text(hwnd);
    if txt.trim().is_empty() { Some(0) } else { txt.trim().parse::<u32>().ok() }
}

fn set_edit_text(hwnd: HWND, text: &str) {
    if hwnd.is_null() {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    unsafe { SetWindowTextW(hwnd, wide.as_ptr()) };
}

enum AsyncResult {
    Net(NetDiagSnapshot),
    Events(Result<Vec<EventLogEntry>, String>),
    SpikeDone,
}

#[derive(Clone, Debug)]
enum PanelAction {
    ToggleInfo,
    ToggleDiagInfo(usize),
    ToggleFeedPause,
    ClearFeed,
    CopyFeed,
    RunNetPing,
    CopyNetSummary,
    RefreshEvents,
    CopyEvents,
    RefreshSmart,
    RefreshPrivacy,
    ApplyClickPaste,
    SetClickPasteNewline(u32),
    StartClickPasteTarget,
    StartClickPasteCountdown,
    StopClickPaste,
    ToggleCaffeine,
    FlushDns,
    CopyLocalIp,
    StartCrosshair,
    SettingsCmd(u32),
    CaptureSpike,
    ClearSpikes,
    ToggleFlash,
    ClearFlash,
    InstallerBaseline,
    InstallerCompare,
    RefreshSearch,
    OpenSearchHit(usize),
}

impl PanelAction {
    fn hint(&self, is_it: bool) -> &'static str {
        match (self, is_it) {
            (Self::ToggleInfo, true) => "Mostra o nasconde la guida di questa scheda",
            (Self::ToggleInfo, false) => "Toggle help guide for this view",
            (Self::ToggleDiagInfo(0), true) => {
                "Spiega cosa cattura lo Snapshot di picco (CPU, RAM, I/O) e quando usarlo"
            }
            (Self::ToggleDiagInfo(0), false) => "Explains what Spike Snapshot records and when to use it",
            (Self::ToggleDiagInfo(1), true) => "Spiega come intercettare processi brevi che si chiudono in pochi ms",
            (Self::ToggleDiagInfo(1), false) => "Explains how to catch short-lived processes exiting in ms",
            (Self::ToggleDiagInfo(_), true) => {
                "Spiega come confrontare avvio, servizi e porte prima e dopo un'installazione"
            }
            (Self::ToggleDiagInfo(_), false) => "Explains how to diff startup, services and ports around installs",
            (Self::ToggleFeedPause, true) => "Mette in pausa o riprende il flusso live TCP/UDP",
            (Self::ToggleFeedPause, false) => "Pause or resume the live TCP/UDP event feed",
            (Self::ClearFeed, true) => "Svuota lo storico del feed live",
            (Self::ClearFeed, false) => "Clear live feed history",
            (Self::CopyFeed, true) => "Copia tutte le righe del feed TCP/UDP negli appunti",
            (Self::CopyFeed, false) => "Copy all TCP/UDP feed entries to clipboard",
            (Self::RunNetPing, true) => "Rilegge IP pubblico, interfacce, DNS ed esegue nuovi ping ICMP",
            (Self::RunNetPing, false) => "Refresh public IP, adapters, DNS and run fresh ICMP pings",
            (Self::CopyNetSummary, true) => "Copia negli appunti IP pubblico, gateway, DNS e tutte le schede attive",
            (Self::CopyNetSummary, false) => "Copy public IP, gateway, DNS and all active adapters to clipboard",
            (Self::RefreshEvents, true) => "Rilegge gli ultimi crash e blocchi dal registro Eventi",
            (Self::RefreshEvents, false) => "Reload recent crashes and hangs from Event Log",
            (Self::CopyEvents, true) => "Copia tutti gli eventi elencati negli appunti",
            (Self::CopyEvents, false) => "Copy all listed events to clipboard",
            (Self::RefreshSmart, true) => "Rilegge salute S.M.A.R.T. NVMe e spazio dei volumi",
            (Self::RefreshSmart, false) => "Refresh NVMe S.M.A.R.T. health and disk space",
            (Self::RefreshPrivacy, true) => "Ricontrolla le app con microfono o webcam attivi",
            (Self::RefreshPrivacy, false) => "Recheck apps currently using mic or webcam",
            (Self::ApplyClickPaste, true) => "Salva velocità, ritardo avvio e limite caratteri inseriti sopra",
            (Self::ApplyClickPaste, false) => "Save typed delay, start delay and max chars values",
            (Self::SetClickPasteNewline(0), true) => {
                "Ogni riga invia il tasto Invio reale (ideale per editor e console)"
            }
            (Self::SetClickPasteNewline(0), false) => "Sends real Enter for each newline (best for editors/terminals)",
            (Self::SetClickPasteNewline(1), true) => {
                "Va a capo con Shift+Enter senza inviare il messaggio (es. chat Teams/Slack)"
            }
            (Self::SetClickPasteNewline(1), false) => "Inserts line break via Shift+Enter without sending (chats)",
            (Self::SetClickPasteNewline(2), true) => {
                "Sostituisce ogni 'a capo' con Tab per passare al campo successivo"
            }
            (Self::SetClickPasteNewline(2), false) => "Replaces newlines with Tab to jump across form fields",
            (Self::SetClickPasteNewline(_), true) => "Ignora i ritorni a capo digitando tutto su una sola riga",
            (Self::SetClickPasteNewline(_), false) => "Skips newlines and types everything on a single line",
            (Self::StartClickPasteTarget, true) => {
                "Attiva il mirino: clicca il campo target per digitare (Win+Esc = STOP)"
            }
            (Self::StartClickPasteTarget, false) => "Activate crosshair: click target field to type (Win+Esc = STOP)",
            (Self::StartClickPasteCountdown, true) => {
                "Attende 3 secondi poi digita nel campo in focus (Win+Esc = STOP)"
            }
            (Self::StartClickPasteCountdown, false) => "Wait 3 seconds then type into focused field (Win+Esc = STOP)",
            (Self::StopClickPaste, true) => "Interrompe subito la digitazione o annulla il mirino",
            (Self::StopClickPaste, false) => "Immediately abort typing or cancel crosshair",
            (Self::ToggleCaffeine, true) => "Attiva o ferma Tieni Sveglio con la durata in minuti indicata",
            (Self::ToggleCaffeine, false) => "Activate or stop Keep Awake using the specified minutes",
            (Self::FlushDns, true) => "Svuota la cache DNS di Windows (utile dopo cambi IP/host)",
            (Self::FlushDns, false) => "Flush Windows DNS resolver cache",
            (Self::CopyLocalIp, true) => "Copia il primo indirizzo IPv4 locale negli appunti",
            (Self::CopyLocalIp, false) => "Copy first active local IPv4 address to clipboard",
            (Self::StartCrosshair, true) => "Clicca una finestra qualsiasi per aprire i dettagli del suo processo",
            (Self::StartCrosshair, false) => "Click any window to open its process detail inspector",
            (Self::SettingsCmd(CMD_CLICKPASTE_TRIM), true) => {
                "Rimuove eventuali 'a capo' finali dagli appunti prima di iniziare a digitare"
            }
            (Self::SettingsCmd(CMD_CLICKPASTE_TRIM), false) => "Strips trailing newlines from clipboard before typing",
            (Self::SettingsCmd(CMD_CLICKPASTE_VK_FALLBACK), true) => {
                "Invia tasti virtuali al posto di Unicode: compatibile con VM, RDP o console vecchie"
            }
            (Self::SettingsCmd(CMD_CLICKPASTE_VK_FALLBACK), false) => {
                "Sends virtual keys instead of Unicode: fixes some VM/RDP/legacy consoles"
            }
            (Self::SettingsCmd(CMD_CLICKPASTE_CLEAR_AFTER), true) => {
                "Svuota gli appunti a digitazione completata (utile dopo password sensibili)"
            }
            (Self::SettingsCmd(CMD_CLICKPASTE_CLEAR_AFTER), false) => {
                "Clears clipboard automatically after typing (safer for passwords)"
            }
            (Self::SettingsCmd(_), true) => "Modifica e salva questa preferenza",
            (Self::SettingsCmd(_), false) => "Updates and saves this preference",
            (Self::CaptureSpike, true) => "Salva subito la classifica CPU/RAM/I/O dei processi correnti",
            (Self::CaptureSpike, false) => "Capture top CPU/RAM/I/O offenders right now",
            (Self::ClearSpikes, true) => "Cancella gli snapshot di picco salvati",
            (Self::ClearSpikes, false) => "Clear captured spike snapshots",
            (Self::ToggleFlash, true) => "Avvia/ferma il rilevamento di processi brevi ogni 200 ms",
            (Self::ToggleFlash, false) => "Start/stop capturing short-lived processes every 200 ms",
            (Self::ClearFlash, true) => "Svuota l'elenco dei processi lampo catturati",
            (Self::ClearFlash, false) => "Clear captured flash processes",
            (Self::InstallerBaseline, true) => "Scatta una foto di avvio, servizi e porte PRIMA di installare",
            (Self::InstallerBaseline, false) => "Snapshot startup, services and ports BEFORE installing",
            (Self::InstallerCompare, true) => "Confronta lo stato attuale con la Baseline per vedere cosa è cambiato",
            (Self::InstallerCompare, false) => "Compare current state to Baseline to list additions",
            (Self::RefreshSearch, true) => "Riscansiona processi, porte, reti, servizi, avvio, dischi, privacy e crash",
            (Self::RefreshSearch, false) => "Rescan processes, ports, net, services, startup, disks, privacy & crashes",
            (Self::OpenSearchHit(_), true) => {
                "Apre questo processo nei dettagli 7-tab oppure salta alla vista indicata"
            }
            (Self::OpenSearchHit(_), false) => "Open this process in 7-tab detail or jump to the target view",
        }
    }
}

/// Stato dei pannelli inline posseduto direttamente da `InspectState`.
pub struct InlineState {
    pub scroll_y: i32,
    pub status: Option<String>,
    hit_regions: Vec<(RECT, PanelAction)>,
    hover_idx: Option<usize>,
    rx: Option<Receiver<AsyncResult>>,
    editors: Option<InlineEditors>,
    last_view: InlineView,
    show_info: bool,
    diag_info: [bool; 3],
    // Net Feed
    sock_scanner: Option<SocketScanner>,
    sock_buf: Vec<SocketInfo>,
    delta_tracker: SocketDeltaTracker,
    feed_paused: bool,
    // Wi-Fi & Ping
    net_diag: Option<NetDiagSnapshot>,
    net_loading: bool,
    // Event Log
    events: Vec<EventLogEntry>,
    events_error: Option<String>,
    events_loading: bool,
    // SMART & Disks
    smart: SmartScanResult,
    disks: Vec<MountedDisk>,
    smart_loaded: bool,
    // Privacy
    privacy: PrivacyStatus,
    // Diagnostics
    spikes: Vec<SpikeRecord>,
    spike_loading: bool,
    pub flash: ProcHistoryCatcher,
    inst_before: Option<InstallerSnapshot>,
    inst_diff: Option<InstallerDiff>,
    // Cerca ovunque inline
    qs_corpus: Vec<HitItem>,
    qs_dynamic: Vec<HitItem>,
    qs_matches: Vec<(bool, usize)>,
    qs_selected: usize,
    qs_loaded: bool,
    qs_pending_focus: bool,
    pending_target: Option<HitTarget>,
    // Trascinamento scrollbar inline
    sb_rect: RECT,
    sb_top: i32,
    sb_view_h: i32,
    sb_max_scroll: i32,
    sb_thumb_h: i32,
    sb_dragging: bool,
    sb_drag_start_y: i32,
    sb_drag_start_scroll: i32,
}

impl Default for InlineState {
    fn default() -> Self {
        Self {
            scroll_y: 0,
            status: None,
            hit_regions: Vec::new(),
            hover_idx: None,
            rx: None,
            editors: None,
            last_view: InlineView::None,
            show_info: false,
            diag_info: [false; 3],
            sock_scanner: None,
            sock_buf: Vec::with_capacity(256),
            delta_tracker: SocketDeltaTracker::default(),
            feed_paused: false,
            net_diag: None,
            net_loading: false,
            events: Vec::new(),
            events_error: None,
            events_loading: false,
            smart: SmartScanResult::default(),
            disks: Vec::new(),
            smart_loaded: false,
            privacy: PrivacyStatus::default(),
            spikes: Vec::new(),
            spike_loading: false,
            flash: ProcHistoryCatcher::new(),
            inst_before: None,
            inst_diff: None,
            qs_corpus: Vec::new(),
            qs_dynamic: Vec::new(),
            qs_matches: Vec::new(),
            qs_selected: 0,
            qs_loaded: false,
            qs_pending_focus: false,
            pending_target: None,
            sb_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            sb_top: 0,
            sb_view_h: 0,
            sb_max_scroll: 0,
            sb_thumb_h: 0,
            sb_dragging: false,
            sb_drag_start_y: 0,
            sb_drag_start_scroll: 0,
        }
    }
}

impl InlineState {
    fn ensure_editors(&mut self, parent: HWND, font: HFONT) -> &InlineEditors {
        self.editors.get_or_insert_with(|| InlineEditors::create(parent, font))
    }

    /// Nasconde tutti gli `EDIT` numerici quando si esce dalle viste `ClickPaste` / `Caffeine`.
    pub fn hide_all_edits(&self) -> Vec<PendingEditOp> {
        self.editors.as_ref().map_or_else(Vec::new, |e| e.all().into_iter().map(|hw| (hw, None)).collect())
    }

    /// Aggiorna il font degli `EDIT` al cambio DPI.
    pub fn update_font(&self, font: HFONT) {
        if let Some(ed) = &self.editors {
            for hw in ed.all() {
                if !hw.is_null() {
                    unsafe { SendMessageW(hw, WM_SETFONT, font as usize, 1) };
                }
            }
        }
    }

    /// Richiamato all'ingresso di una vista per caricare i dati su richiesta (zero costo se mai aperta).
    pub fn on_enter(&mut self, view: InlineView, hwnd: HWND, is_it: bool) {
        if self.last_view != view {
            self.scroll_y = 0;
            self.show_info = false;
            self.status = None;
            self.sb_dragging = false;
            self.last_view = view;
        }
        match view {
            InlineView::NetFeed => {
                if self.sock_scanner.is_none() {
                    self.sock_scanner = SocketScanner::new();
                }
                self.tick_feed();
            }
            InlineView::NetWifi if self.net_diag.is_none() => self.trigger_net_ping(hwnd),
            InlineView::Events if self.events.is_empty() && self.events_error.is_none() => self.trigger_events(hwnd),
            InlineView::Smart if !self.smart_loaded => {
                self.smart = smart::scan_nvme_smart();
                self.disks = scan_mounted_disks();
                self.smart_loaded = true;
            }
            InlineView::ClickPaste => {
                if let Some(ed) = &self.editors {
                    let s = crate::app::get_settings_snapshot().map(|(x, _, _)| x).unwrap_or_default();
                    set_edit_text(ed.cp_delay, &s.clickpaste_delay_ms.to_string());
                    set_edit_text(ed.cp_start, &s.clickpaste_start_delay_ms.to_string());
                    set_edit_text(ed.cp_max, &s.clickpaste_max_chars.to_string());
                }
            }
            InlineView::Privacy => {
                self.privacy = privacy::scan_privacy_status();
            }
            InlineView::Diagnostics => {
                self.spikes = spike::list_spikes();
            }
            InlineView::Search => {
                if !self.qs_loaded {
                    self.refresh_search(is_it);
                }
                self.qs_pending_focus = true;
            }
            _ => {}
        }
    }

    pub fn invalidate_search_lang(&mut self) {
        self.qs_loaded = false;
    }

    pub fn refresh_search(&mut self, is_it: bool) {
        self.qs_corpus = quick_search::build_corpus(is_it);
        self.qs_loaded = true;
        self.on_search_edit_changed(is_it);
    }

    pub fn on_search_edit_changed(&mut self, is_it: bool) {
        let q = self.editors.as_ref().map_or_else(String::new, |ed| read_edit_text(ed.qs_edit));
        let (dyn_hits, matches) = quick_search::filter_corpus(&q, &self.qs_corpus, is_it);
        self.qs_dynamic = dyn_hits;
        self.qs_matches = matches;
        self.qs_selected = 0;
        self.scroll_y = 0;
    }

    pub fn on_search_key(&mut self, vk: usize) {
        match vk as u32 {
            0x26 => self.qs_selected = self.qs_selected.saturating_sub(1),
            0x28 => {
                if self.qs_selected + 1 < self.qs_matches.len() {
                    self.qs_selected += 1;
                }
            }
            0x0D => {
                if let Some(&(is_dyn, idx)) = self.qs_matches.get(self.qs_selected) {
                    let item = if is_dyn { self.qs_dynamic.get(idx) } else { self.qs_corpus.get(idx) };
                    if let Some(it) = item {
                        self.pending_target = Some(it.target.clone());
                    }
                }
            }
            _ => {}
        }
    }

    pub fn take_pending_target(&mut self) -> Option<HitTarget> {
        self.pending_target.take()
    }

    pub fn take_pending_focus(&mut self) -> Option<HWND> {
        if self.qs_pending_focus {
            self.qs_pending_focus = false;
            return self.editors.as_ref().map(|e| e.qs_edit).filter(|h| !h.is_null());
        }
        None
    }

    pub fn tick_feed(&mut self) {
        if self.feed_paused {
            return;
        }
        if let Some(sc) = self.sock_scanner.as_mut() {
            sc.scan(&mut self.sock_buf);
            let now = unsafe { GetTickCount64() };
            self.delta_tracker.update(&self.sock_buf, now);
        }
    }

    pub fn on_async_ready(&mut self) {
        if let Some(rx) = self.rx.take()
            && let Ok(res) = rx.try_recv()
        {
            match res {
                AsyncResult::Net(s) => {
                    self.net_diag = Some(s);
                    self.net_loading = false;
                }
                AsyncResult::Events(r) => {
                    self.events_loading = false;
                    match r {
                        Ok(list) => {
                            self.events = list;
                            self.events_error = None;
                        }
                        Err(e) => self.events_error = Some(e),
                    }
                }
                AsyncResult::SpikeDone => {
                    self.spike_loading = false;
                    self.spikes = spike::list_spikes();
                }
            }
        }
    }

    fn trigger_net_ping(&mut self, hwnd: HWND) {
        if self.net_loading {
            return;
        }
        self.net_loading = true;
        let hwnd_raw = hwnd as usize;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(AsyncResult::Net(net_diag::run_net_diag_full()));
            unsafe { PostMessageW(hwnd_raw as HWND, WM_INLINE_ASYNC, 0, 0) };
        });
    }

    fn trigger_events(&mut self, hwnd: HWND) {
        if self.events_loading {
            return;
        }
        self.events_loading = true;
        let hwnd_raw = hwnd as usize;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(AsyncResult::Events(event_log::query_recent_crashes(15)));
            unsafe { PostMessageW(hwnd_raw as HWND, WM_INLINE_ASYNC, 0, 0) };
        });
    }

    fn trigger_spike(&mut self, hwnd: HWND, is_it: bool) {
        if self.spike_loading {
            return;
        }
        self.spike_loading = true;
        let hwnd_raw = hwnd as usize;
        let reason = if is_it { "Manuale" } else { "Manual" };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        thread::spawn(move || {
            let _ = spike::capture_now(reason);
            let _ = tx.send(AsyncResult::SpikeDone);
            unsafe { PostMessageW(hwnd_raw as HWND, WM_INLINE_ASYNC, 0, 0) };
        });
    }

    fn read_clickpaste_config(&self, is_it: bool) -> (ClickPasteConfig, Option<String>) {
        let s = crate::app::get_settings_snapshot().map(|(x, _, _)| x).unwrap_or_default();
        let (delay, start, max_c) = if let Some(ed) = &self.editors {
            let d = read_edit_u32(ed.cp_delay).unwrap_or(s.clickpaste_delay_ms).min(2_000);
            let st = read_edit_u32(ed.cp_start).unwrap_or(s.clickpaste_start_delay_ms).min(30_000);
            let m = read_edit_u32(ed.cp_max).unwrap_or(s.clickpaste_max_chars).min(100_000);
            (d, st, m)
        } else {
            (s.clickpaste_delay_ms, s.clickpaste_start_delay_ms, s.clickpaste_max_chars)
        };
        let cfg = ClickPasteConfig {
            char_delay_ms: delay,
            start_delay_ms: start,
            newline_mode: NewlineMode::from_u32(s.clickpaste_newline_mode),
            trim_trailing_newline: s.clickpaste_trim_newline,
            vk_fallback: s.clickpaste_vk_fallback,
            clear_clipboard_after: s.clickpaste_clear_after,
            max_chars: max_c,
        };
        let note = if is_it {
            format!("Salvato: {delay} ms/char · avvio {start} ms · max {max_c}")
        } else {
            format!("Saved: {delay} ms/char · start {start} ms · max {max_c}")
        };
        (cfg, Some(note))
    }

    pub fn line_count(&self, view: InlineView) -> usize {
        let info_bonus = if self.show_info { 4 } else { 0 };
        match view {
            InlineView::None => 0,
            InlineView::NetFeed => self.delta_tracker.events.len() + 5 + info_bonus,
            InlineView::NetWifi => {
                let ad_lines = self.net_diag.as_ref().map_or(2, |n| {
                    n.adapters
                        .iter()
                        .map(|a| 7 + usize::from(a.wifi.is_some()) + usize::from(!a.ipv6_addrs.is_empty()))
                        .sum::<usize>()
                        .max(2)
                });
                ad_lines + 12 + info_bonus
            }
            InlineView::Smart => self.smart.drives.len() * 3 + self.disks.len() + 7 + info_bonus,
            InlineView::Events => self.events.len() + 5 + info_bonus,
            InlineView::ClickPaste => 18 + info_bonus,
            InlineView::Caffeine => 10 + info_bonus,
            InlineView::Privacy => self.privacy.mic_apps.len() + self.privacy.cam_apps.len() + 9 + info_bonus,
            InlineView::QuickActions => 9 + info_bonus,
            InlineView::Search => self.qs_matches.len() + 7 + info_bonus,
            InlineView::Diagnostics => {
                let d_info: usize = self.diag_info.iter().filter(|&&b| b).count() * 4;
                self.spikes.len() * 2
                    + self.flash.snapshot().len().min(10)
                    + self
                        .inst_diff
                        .as_ref()
                        .map_or(2, |d| d.added_startup.len() + d.added_services.len() + d.added_ports.len() + 3)
                    + 18
                    + d_info
            }
        }
    }

    pub fn scroll(&mut self, view: InlineView, delta: i32, view_h: i32, line_h: i32) {
        let total = self.line_count(view) as i32 * line_h;
        let max_s = (total - view_h.max(1)).max(0);
        self.scroll_y = (self.scroll_y + delta).clamp(0, max_s);
    }

    pub fn is_dragging_scrollbar(&self) -> bool {
        self.sb_dragging
    }

    /// Intercetta clic sulla scrollbar inline (con salto immediato se fuori dal thumb) e avvia drag.
    pub fn on_scrollbar_down(&mut self, x: i32, y: i32) -> bool {
        if self.sb_max_scroll <= 0
            || self.sb_rect.right <= self.sb_rect.left
            || !(self.sb_rect.left..self.sb_rect.right).contains(&x)
            || !(self.sb_rect.top..self.sb_rect.bottom).contains(&y)
        {
            return false;
        }
        let avail = (self.sb_view_h - self.sb_thumb_h).max(1);
        let thumb_y = self.sb_top + ((self.scroll_y as f32 / self.sb_max_scroll as f32) * avail as f32) as i32;
        if !(thumb_y..thumb_y + self.sb_thumb_h).contains(&y) {
            let target_y = (y - self.sb_top - self.sb_thumb_h / 2).clamp(0, avail);
            self.scroll_y = ((target_y as f32 / avail as f32) * self.sb_max_scroll as f32) as i32;
        }
        self.sb_dragging = true;
        self.sb_drag_start_y = y;
        self.sb_drag_start_scroll = self.scroll_y;
        true
    }

    pub fn on_mouse_up(&mut self) -> bool {
        if self.sb_dragging {
            self.sb_dragging = false;
            true
        } else {
            false
        }
    }

    /// Aggiorna trascinamento scrollbar oppure hover sui pulsanti inline; restituisce `true` se serve repaint.
    pub fn on_mouse_move(&mut self, x: i32, y: i32) -> bool {
        if self.sb_dragging {
            if self.sb_max_scroll > 0 {
                let avail = (self.sb_view_h - self.sb_thumb_h).max(1);
                let dy = y - self.sb_drag_start_y;
                let delta = ((dy as f32 / avail as f32) * self.sb_max_scroll as f32) as i32;
                let next = (self.sb_drag_start_scroll + delta).clamp(0, self.sb_max_scroll);
                if next != self.scroll_y {
                    self.scroll_y = next;
                    return true;
                }
            }
            return false;
        }
        let next = self
            .hit_regions
            .iter()
            .position(|(rc, _)| (rc.left..rc.right).contains(&x) && (rc.top..rc.bottom).contains(&y));
        if self.hover_idx != next {
            self.hover_idx = next;
            true
        } else {
            false
        }
    }

    /// Restituisce l'hint testuale del pulsante attualmente sotto il cursore.
    pub fn hover_hint(&self, is_it: bool) -> Option<&'static str> {
        self.hover_idx.and_then(|i| self.hit_regions.get(i)).map(|(_, act)| act.hint(is_it))
    }

    /// Gestisce un click in coordinate content-local `(x, y)` e restituisce `true` se serve repaint.
    pub fn handle_click(
        &mut self,
        hwnd: HWND,
        x: i32,
        y: i32,
        _view: InlineView,
        _search_query: &str,
        is_it: bool,
    ) -> bool {
        let Some(action) = self
            .hit_regions
            .iter()
            .find(|(rc, _)| (rc.left..rc.right).contains(&x) && (rc.top..rc.bottom).contains(&y))
            .map(|(_, a)| a.clone())
        else {
            return false;
        };

        match action {
            PanelAction::ToggleInfo => self.show_info = !self.show_info,
            PanelAction::ToggleDiagInfo(idx) => {
                if let Some(slot) = self.diag_info.get_mut(idx) {
                    *slot = !*slot;
                }
            }
            PanelAction::ToggleFeedPause => self.feed_paused = !self.feed_paused,
            PanelAction::ClearFeed => self.delta_tracker.clear_events(),
            PanelAction::CopyFeed => {
                if self.delta_tracker.events.is_empty() {
                    self.status = Some(if is_it { "Feed vuoto".into() } else { "Feed is empty".into() });
                } else {
                    let mut out = String::new();
                    for ev in self.delta_tracker.events.iter().rev() {
                        let sign = match ev.kind {
                            SocketEventKind::Added => "+",
                            SocketEventKind::Removed => "-",
                        };
                        let rem = match (ev.socket.remote_addr, ev.socket.remote_port) {
                            (Some(a), Some(p)) => format!(" -> {a}:{p}"),
                            _ => String::new(),
                        };
                        let st = ev.socket.state.map_or("UDP", |x| x.as_str());
                        out.push_str(&format!(
                            "{sign}  {:<4} {:<11}  {}:{}{rem}  (PID {})\r\n",
                            ev.socket.protocol.as_str(),
                            st,
                            ev.socket.local_addr,
                            ev.socket.local_port,
                            ev.socket.pid
                        ));
                    }
                    let count = self.delta_tracker.events.len();
                    copy_to_clipboard(hwnd, &out);
                    self.status = Some(if is_it {
                        format!("Feed copiato ({count} righe)")
                    } else {
                        format!("Feed copied ({count} rows)")
                    });
                }
            }
            PanelAction::RunNetPing => self.trigger_net_ping(hwnd),
            PanelAction::CopyNetSummary => {
                if let Some(n) = &self.net_diag {
                    let mut out = String::new();
                    out.push_str(&format!("IP pubblico: {}\r\n", n.public_ip.as_deref().unwrap_or("—")));
                    out.push_str(&format!(
                        "Gateway: {} ({})\r\n",
                        n.gateway_ip.as_deref().unwrap_or("—"),
                        n.gateway_rtt_ms.map_or_else(|| "timeout".into(), |m| format!("{m} ms"))
                    ));
                    out.push_str(&format!(
                        "DNS ping: {} ({})\r\n",
                        n.dns_ping_target.as_deref().unwrap_or("—"),
                        n.dns_rtt_ms.map_or_else(|| "timeout".into(), |m| format!("{m} ms"))
                    ));
                    for ad in &n.adapters {
                        let spd = ad
                            .link_mbps
                            .map_or_else(|| "—".to_string(), |m| net_diag::format_link_speed(m, ad.is_virtual, is_it));
                        let kind = if ad.is_vpn {
                            "VPN"
                        } else if ad.is_virtual {
                            if is_it { "Virtuale" } else { "Virtual" }
                        } else if ad.is_wifi {
                            "Wi-Fi"
                        } else if ad.is_ethernet {
                            "Ethernet"
                        } else {
                            "Altro"
                        };
                        out.push_str(&format!(
                            "\r\n[{}] {} — {} ({spd})\r\n  IPv4: {}\r\n  Gateway: {}\r\n  DNS: {}\r\n",
                            kind,
                            ad.name,
                            ad.description,
                            if ad.ipv4_addrs.is_empty() { "—".into() } else { ad.ipv4_addrs.join(", ") },
                            if ad.gateways.is_empty() { "—".into() } else { ad.gateways.join(", ") },
                            if ad.dns_servers.is_empty() { "—".into() } else { ad.dns_servers.join(", ") },
                        ));
                    }
                    copy_to_clipboard(hwnd, &out);
                    self.status =
                        Some(if is_it { "Riepilogo rete copiato".into() } else { "Network summary copied".into() });
                }
            }
            PanelAction::RefreshEvents => self.trigger_events(hwnd),
            PanelAction::CopyEvents => {
                let mut report = String::new();
                for e in &self.events {
                    report
                        .push_str(&format!("[{}] {} ID {} — {}\r\n", e.time_created, e.channel, e.event_id, e.summary));
                }
                if !report.is_empty() {
                    copy_to_clipboard(hwnd, &report);
                    self.status = Some(if is_it { "Report copiato".into() } else { "Report copied".into() });
                }
            }
            PanelAction::RefreshSmart => {
                self.smart = smart::scan_nvme_smart();
                self.disks = scan_mounted_disks();
                self.smart_loaded = true;
            }
            PanelAction::RefreshPrivacy => self.privacy = privacy::scan_privacy_status(),
            PanelAction::ApplyClickPaste => {
                let (cfg, note) = self.read_clickpaste_config(is_it);
                crate::app::save_clickpaste_config(cfg.char_delay_ms, cfg.start_delay_ms, cfg.max_chars);
                if let Some(ed) = &self.editors {
                    set_edit_text(ed.cp_delay, &cfg.char_delay_ms.to_string());
                    set_edit_text(ed.cp_start, &cfg.start_delay_ms.to_string());
                    set_edit_text(ed.cp_max, &cfg.max_chars.to_string());
                }
                self.status = note;
            }
            PanelAction::SetClickPasteNewline(mode) => {
                crate::app::set_clickpaste_newline(mode);
            }
            PanelAction::StartClickPasteTarget => {
                let (cfg, _) = self.read_clickpaste_config(is_it);
                crate::app::save_clickpaste_config(cfg.char_delay_ms, cfg.start_delay_ms, cfg.max_chars);
                clickpaste::start_target_mode(cfg, is_it);
                self.status = Some(if is_it {
                    "Mirino attivo: clicca il campo target (Win+Esc / Esc = STOP)".into()
                } else {
                    "Crosshair active: click target field (Win+Esc / Esc = STOP)".into()
                });
            }
            PanelAction::StartClickPasteCountdown => {
                let (cfg, _) = self.read_clickpaste_config(is_it);
                crate::app::save_clickpaste_config(cfg.char_delay_ms, cfg.start_delay_ms, cfg.max_chars);
                clickpaste::start_countdown(cfg, is_it, 3000);
                self.status = Some(if is_it {
                    "Focus sul campo entro 3s (Win+Esc / Esc = STOP)".into()
                } else {
                    "Focus target field within 3s (Win+Esc / Esc = STOP)".into()
                });
            }
            PanelAction::StopClickPaste => {
                clickpaste::cancel_typing();
                crosshair::cancel();
                self.status = Some(if is_it { "ClickPaste fermato".into() } else { "ClickPaste stopped".into() });
            }
            PanelAction::ToggleCaffeine => {
                let (cur, _) = power_tools::caffeine_status();
                if cur != CaffeineMode::Off {
                    power_tools::set_caffeine(CaffeineMode::Off);
                    self.status =
                        Some(if is_it { "Tieni Sveglio disattivato".into() } else { "Keep Awake disabled".into() });
                } else {
                    let mins = self.editors.as_ref().and_then(|e| read_edit_u32(e.caf_mins)).unwrap_or(60).min(10_080);
                    power_tools::set_caffeine_minutes(mins);
                    if let Some(ed) = &self.editors {
                        set_edit_text(ed.caf_mins, &mins.to_string());
                    }
                    self.status = Some(if mins == 0 {
                        if is_it {
                            "Attivo senza scadenza finché non lo fermi".into()
                        } else {
                            "Active indefinitely until stopped".into()
                        }
                    } else if is_it {
                        format!("Attivo per {mins} min")
                    } else {
                        format!("Active for {mins} min")
                    });
                }
            }
            PanelAction::FlushDns => {
                let ok = power_tools::flush_dns();
                self.status = Some(if ok { "Cache DNS svuotata".into() } else { "Flush DNS fallito".into() });
            }
            PanelAction::CopyLocalIp => {
                if let Some(ip) = power_tools::local_ipv4() {
                    copy_to_clipboard(hwnd, &ip);
                    self.status = Some(format!("IP copiato: {ip}"));
                }
            }
            PanelAction::StartCrosshair => {
                crosshair::start(move |hit| {
                    if hit.pid != 0 {
                        crate::app::inspect_pid_from_crosshair(hit.pid);
                    }
                });
            }
            PanelAction::SettingsCmd(cmd) => crate::app::execute_command(cmd),
            PanelAction::CaptureSpike => self.trigger_spike(hwnd, is_it),
            PanelAction::ClearSpikes => {
                spike::clear_spikes();
                self.spikes.clear();
            }
            PanelAction::ToggleFlash => {
                if self.flash.is_running() {
                    self.flash.stop();
                } else {
                    self.flash.start();
                }
            }
            PanelAction::ClearFlash => self.flash.clear(),
            PanelAction::InstallerBaseline => {
                self.inst_before = Some(capture_installer_snapshot());
                self.inst_diff = None;
                self.status = Some(if is_it { "Baseline salvata".into() } else { "Baseline saved".into() });
            }
            PanelAction::InstallerCompare => {
                if let Some(before) = &self.inst_before {
                    self.inst_diff = Some(before.diff(&capture_installer_snapshot()));
                    self.status = Some(if is_it { "Confronto completato".into() } else { "Diff complete".into() });
                }
            }
            PanelAction::RefreshSearch => self.refresh_search(is_it),
            PanelAction::OpenSearchHit(pos) => {
                self.qs_selected = pos;
                if let Some(&(is_dyn, idx)) = self.qs_matches.get(pos) {
                    let item = if is_dyn { self.qs_dynamic.get(idx) } else { self.qs_corpus.get(idx) };
                    if let Some(it) = item {
                        self.pending_target = Some(it.target.clone());
                    }
                }
            }
        }
        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
        true
    }

    /// Disegna il pannello inline nell'area content-local `(0..w, top..bottom)`.
    /// Restituisce le operazioni di posizionamento/visibilità dei controlli `EDIT` da applicare
    /// fuori dal borrow di `STATE`.
    ///
    /// # Safety
    /// `dc`, `parent_hwnd` e i font devono essere handle GDI/Win32 validi.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn paint(
        &mut self,
        parent_hwnd: HWND,
        dc: HDC,
        sidebar_w: i32,
        w: i32,
        top: i32,
        bottom: i32,
        dpi: u32,
        is_dark: bool,
        is_it: bool,
        view: InlineView,
        font_title: HFONT,
        font_body: HFONT,
        font_mono: HFONT,
    ) -> Vec<PendingEditOp> {
        let mut edit_ops = Vec::new();
        let needs_edits = matches!(view, InlineView::ClickPaste | InlineView::Caffeine | InlineView::Search);
        if needs_edits {
            self.ensure_editors(parent_hwnd, font_body);
        }
        let mut shown_cp: [Option<(i32, i32, i32, i32)>; 3] = [None; 3];
        let mut shown_caf: Option<(i32, i32, i32, i32)> = None;
        let mut shown_qs: Option<(i32, i32, i32, i32)> = None;

        let pal = UiPalette::for_theme(is_dark);
        let scale = |v: i32| ui_theme::scale_dpi(v, dpi);
        let pad = scale(14);
        let line_h = scale(21).max(19);
        let bh = scale(25).max(22);
        let card_rc = RECT { left: pad, top: top + scale(8), right: w - pad, bottom: bottom - scale(6) };

        self.hit_regions.clear();
        let inner_x = pad + scale(14);
        let inner_r = card_rc.right - scale(14);
        let mut cy = card_rc.top + scale(12) - self.scroll_y;
        let vis = |y: i32| y >= card_rc.top - line_h && y < card_rc.bottom - scale(4);

        let hover_idx = self.hover_idx;
        let mut btn = |x: i32, y: i32, bw: i32, lbl: &str, active: bool, fg: COLORREF, act: PanelAction| {
            let brc = RECT { left: x, top: y, right: x + bw, bottom: y + bh };
            let idx = self.hit_regions.len();
            if vis(y) {
                let hovered = hover_idx == Some(idx);
                unsafe {
                    SelectObject(dc, font_body);
                    ui_theme::draw_button(
                        dc,
                        &brc,
                        lbl,
                        if active {
                            pal.accent
                        } else if hovered {
                            pal.btn_hover
                        } else {
                            pal.btn_bg
                        },
                        if active || hovered { pal.accent } else { pal.border },
                        if active { pal.accent_text } else { fg },
                    );
                }
                self.hit_regions.push((brc, act));
            }
        };

        let draw_info_box = |dc: HDC, x: i32, y: &mut i32, r: i32, line1: &str, line2: &str| {
            let box_h = line_h * 2 + scale(14);
            let box_rc = RECT { left: x, top: *y, right: r, bottom: *y + box_h };
            if vis(*y) {
                unsafe {
                    ui_theme::draw_card(dc, &box_rc, pal.header_bg, pal.accent);
                    SelectObject(dc, font_body);
                    ui_theme::draw_text(dc, x + scale(10), *y + scale(6), line1, pal.text);
                    ui_theme::draw_text(dc, x + scale(10), *y + scale(6) + line_h, line2, pal.text_dim);
                }
            }
            *y += box_h + scale(10);
        };

        type BtnDraw<'a> = dyn FnMut(i32, i32, i32, &str, bool, COLORREF, PanelAction) + 'a;
        let draw_section_header =
            |dc: HDC, title: &str, y: &mut i32, info_open: bool, act: PanelAction, btn_fn: &mut BtnDraw<'_>| {
                if vis(*y) {
                    unsafe {
                        SelectObject(dc, font_title);
                        ui_theme::draw_text(dc, inner_x, *y + scale(3), title, pal.accent);
                    }
                }
                let info_w = scale(72);
                btn_fn(inner_r - info_w, *y, info_w, if is_it { "? Info" } else { "? Help" }, info_open, pal.cyan, act);
                *y += bh + scale(8);
            };

        unsafe {
            // Per Diagnostica usiamo 3 card separate; per tutte le altre viste una card pulita unica.
            if view != InlineView::Diagnostics {
                ui_theme::draw_card(dc, &card_rc, pal.surface, pal.border);
                let title = match view {
                    InlineView::NetFeed => {
                        if is_it {
                            "Feed connessioni live (TCP/UDP)"
                        } else {
                            "Live connections feed (TCP/UDP)"
                        }
                    }
                    InlineView::NetWifi => {
                        if is_it {
                            "Interfacce di rete, IP pubblico & DNS"
                        } else {
                            "Network interfaces, public IP & DNS"
                        }
                    }
                    InlineView::Smart => {
                        if is_it {
                            "Dischi & salute S.M.A.R.T. (NVMe)"
                        } else {
                            "Disks & S.M.A.R.T. health (NVMe)"
                        }
                    }
                    InlineView::Events => {
                        if is_it {
                            "Eventi & Crash di Windows"
                        } else {
                            "Windows Events & Crashes"
                        }
                    }
                    InlineView::ClickPaste => "ClickPaste — digitazione tastiera",
                    InlineView::Caffeine => {
                        if is_it {
                            "Tieni Sveglio (Caffeine)"
                        } else {
                            "Keep Awake (Caffeine)"
                        }
                    }
                    InlineView::Privacy => "Privacy (Microfono / Webcam)",
                    InlineView::QuickActions => {
                        if is_it {
                            "Azioni rapide"
                        } else {
                            "Quick actions"
                        }
                    }
                    InlineView::Search => {
                        if is_it {
                            "Cerca ovunque (Processi · Porte · Reti · File · Servizi · Viste)"
                        } else {
                            "Search all (Processes · Ports · Net · Files · Services · Views)"
                        }
                    }
                    InlineView::None | InlineView::Diagnostics => "",
                };
                draw_section_header(dc, title, &mut cy, self.show_info, PanelAction::ToggleInfo, &mut btn);
                if self.show_info {
                    let (l1, l2) = view.info_text(is_it);
                    draw_info_box(dc, inner_x, &mut cy, inner_r, l1, l2);
                }
            }

            match view {
                InlineView::None => {}
                InlineView::NetFeed => {
                    btn(
                        inner_x,
                        cy,
                        scale(98),
                        if self.feed_paused {
                            if is_it { "Riprendi" } else { "Resume" }
                        } else if is_it {
                            "Pausa"
                        } else {
                            "Pause"
                        },
                        self.feed_paused,
                        pal.text,
                        PanelAction::ToggleFeedPause,
                    );
                    btn(
                        inner_x + scale(106),
                        cy,
                        scale(86),
                        if is_it { "Pulisci" } else { "Clear" },
                        false,
                        pal.text_dim,
                        PanelAction::ClearFeed,
                    );
                    btn(
                        inner_x + scale(200),
                        cy,
                        scale(108),
                        if is_it { "Copia feed" } else { "Copy feed" },
                        false,
                        pal.cyan,
                        PanelAction::CopyFeed,
                    );
                    if let Some(st) = &self.status {
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x + scale(320), cy + scale(4), st, pal.green);
                    }
                    cy += bh + scale(10);
                    SelectObject(dc, font_mono);
                    if self.delta_tracker.events.is_empty() {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it {
                                "In attesa di aperture/chiusure TCP/UDP…"
                            } else {
                                "Waiting for TCP/UDP changes…"
                            },
                            pal.text_dim,
                        );
                    } else {
                        for ev in self.delta_tracker.events.iter().rev() {
                            if vis(cy) {
                                let (sign, col) = match ev.kind {
                                    SocketEventKind::Added => ("+", pal.green),
                                    SocketEventKind::Removed => ("-", pal.red),
                                };
                                let rem = match (ev.socket.remote_addr, ev.socket.remote_port) {
                                    (Some(a), Some(p)) => format!(" -> {a}:{p}"),
                                    _ => String::new(),
                                };
                                let st = ev.socket.state.map_or("UDP", |x| x.as_str());
                                let line = format!(
                                    "{sign}  {:<4} {:<11}  {}:{}{rem}  (PID {})",
                                    ev.socket.protocol.as_str(),
                                    st,
                                    ev.socket.local_addr,
                                    ev.socket.local_port,
                                    ev.socket.pid
                                );
                                ui_theme::draw_text(dc, inner_x, cy, &line, col);
                            }
                            cy += line_h;
                        }
                    }
                }
                InlineView::NetWifi => {
                    btn(
                        inner_x,
                        cy,
                        scale(116),
                        if is_it { "Aggiorna" } else { "Refresh" },
                        true,
                        pal.text,
                        PanelAction::RunNetPing,
                    );
                    if self.net_diag.is_some() {
                        btn(
                            inner_x + scale(124),
                            cy,
                            scale(136),
                            if is_it { "Copia riepilogo" } else { "Copy summary" },
                            false,
                            pal.text,
                            PanelAction::CopyNetSummary,
                        );
                    }
                    if let Some(st) = &self.status {
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x + scale(272), cy + scale(4), st, pal.green);
                    }
                    cy += bh + scale(12);
                    if self.net_loading {
                        SelectObject(dc, font_mono);
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Lettura IP pubblico, interfacce, DNS & ping…"
                            } else {
                                "Reading public IP, adapters, DNS & ping…"
                            },
                            pal.yellow,
                        );
                    } else if let Some(n) = &self.net_diag {
                        let pub_ip =
                            n.public_ip.as_deref().unwrap_or(if is_it { "non disponibile" } else { "unavailable" });
                        let gw_ip = n.gateway_ip.as_deref().unwrap_or("—");
                        let gw_rtt = n.gateway_rtt_ms.map_or_else(|| "timeout".into(), |m| format!("{m} ms"));
                        let dns_target = n.dns_ping_target.as_deref().unwrap_or("1.1.1.1");
                        let dns_rtt = n.dns_rtt_ms.map_or_else(|| "timeout".into(), |m| format!("{m} ms"));

                        // Riga di 3 card KPI strutturate: IP pubblico | Gateway + RTT | DNS + RTT
                        let gap = scale(10);
                        let avail_w = (inner_r - inner_x).max(scale(320));
                        let kpi_w = ((avail_w - gap * 2) / 3).max(scale(110));
                        let kpi_h = scale(58);
                        if cy + kpi_h >= card_rc.top && cy <= card_rc.bottom {
                            let draw_kpi = |idx: i32, title: &str, value: &str, sub: &str, sub_col: COLORREF| {
                                let x0 = inner_x + idx * (kpi_w + gap);
                                let krc = RECT { left: x0, top: cy, right: x0 + kpi_w, bottom: cy + kpi_h };
                                ui_theme::draw_card(dc, &krc, pal.header_bg, pal.border);
                                SelectObject(dc, font_body);
                                ui_theme::draw_text(dc, x0 + scale(10), cy + scale(6), title, pal.text_dim);
                                SelectObject(dc, font_title);
                                ui_theme::draw_text(dc, x0 + scale(10), cy + scale(22), value, pal.text);
                                SelectObject(dc, font_mono);
                                ui_theme::draw_text(dc, x0 + scale(10), cy + scale(41), sub, sub_col);
                            };
                            draw_kpi(
                                0,
                                if is_it { "IP PUBBLICO (INTERNET)" } else { "PUBLIC IP (INTERNET)" },
                                pub_ip,
                                "via api.ipify.org",
                                pal.accent,
                            );
                            draw_kpi(
                                1,
                                if is_it { "GATEWAY PREDEFINITO" } else { "DEFAULT GATEWAY" },
                                gw_ip,
                                &format!("Ping: {gw_rtt}"),
                                if n.gateway_rtt_ms.is_some() { pal.green } else { pal.red },
                            );
                            draw_kpi(
                                2,
                                if is_it { "DNS IN USO" } else { "ACTIVE DNS" },
                                dns_target,
                                &format!("Ping: {dns_rtt}"),
                                if n.dns_rtt_ms.is_some() { pal.green } else { pal.red },
                            );
                        }
                        cy += kpi_h + scale(14);

                        let physical: Vec<&net_diag::NetAdapterInfo> =
                            n.adapters.iter().filter(|a| !a.is_virtual && !a.is_vpn).collect();
                        let virtuals: Vec<&net_diag::NetAdapterInfo> =
                            n.adapters.iter().filter(|a| a.is_virtual || a.is_vpn).collect();

                        let mut draw_adapter_group =
                            |heading: &str, items: &[&net_diag::NetAdapterInfo], muted: bool| {
                                SelectObject(dc, font_title);
                                if vis(cy) {
                                    ui_theme::draw_text(
                                        dc,
                                        inner_x,
                                        cy,
                                        &format!("{heading} ({})", items.len()),
                                        if muted { pal.text_dim } else { pal.cyan },
                                    );
                                }
                                cy += line_h + scale(4);
                                for ad in items {
                                    let has_gw = !ad.gateways.is_empty();
                                    let extra_rows =
                                        usize::from(!ad.ipv6_addrs.is_empty()) + usize::from(ad.wifi.is_some());
                                    let row_step = line_h + 1;
                                    let card_h = scale(48) + (3 + extra_rows as i32) * row_step + scale(8);
                                    if cy + card_h >= card_rc.top && cy <= card_rc.bottom {
                                        let crc = RECT { left: inner_x, top: cy, right: inner_r, bottom: cy + card_h };
                                        let border_col = if has_gw && !muted { pal.accent } else { pal.border };
                                        ui_theme::draw_card(dc, &crc, pal.header_bg, border_col);

                                        let kind = if ad.is_vpn {
                                            "VPN"
                                        } else if ad.is_virtual {
                                            if is_it { "Virtuale" } else { "Virtual" }
                                        } else if ad.is_wifi {
                                            "Wi-Fi"
                                        } else if ad.is_ethernet {
                                            "Ethernet"
                                        } else if is_it {
                                            "Rete"
                                        } else {
                                            "Network"
                                        };
                                        let spd = ad.link_mbps.map_or_else(
                                            || "—".to_string(),
                                            |m| net_diag::format_link_speed(m, ad.is_virtual, is_it),
                                        );
                                        let gw_badge = if has_gw && !muted {
                                            if is_it { " · Predefinita" } else { " · Default" }
                                        } else {
                                            ""
                                        };
                                        let hdr_col = if muted { pal.text_dim } else { pal.green };
                                        SelectObject(dc, font_title);
                                        ui_theme::draw_text(
                                            dc,
                                            inner_x + scale(12),
                                            cy + scale(8),
                                            &format!("{}   [{kind}{gw_badge}]", ad.name),
                                            hdr_col,
                                        );
                                        SelectObject(dc, font_mono);
                                        let spd_txt = format!("Link: {spd}");
                                        ui_theme::draw_text(
                                            dc,
                                            (inner_r - scale(190)).max(inner_x + scale(260)),
                                            cy + scale(10),
                                            &spd_txt,
                                            if ad.is_virtual { pal.text_dim } else { pal.cyan },
                                        );
                                        ui_theme::draw_text(
                                            dc,
                                            inner_x + scale(12),
                                            cy + scale(26),
                                            &ad.description,
                                            pal.text_dim,
                                        );

                                        let mut ry = cy + scale(46);
                                        let lbl_x = inner_x + scale(12);
                                        let val_x = inner_x + scale(96);
                                        let col2_x = inner_x + (avail_w * 58 / 100).max(scale(310));
                                        let col2_vx = col2_x + scale(62);
                                        let show_col2 = inner_r - col2_vx > scale(110);

                                        let v4 = if ad.ipv4_addrs.is_empty() {
                                            "—".into()
                                        } else {
                                            ad.ipv4_addrs.join(", ")
                                        };
                                        let gw =
                                            if ad.gateways.is_empty() { "—".into() } else { ad.gateways.join(", ") };
                                        let dns = if ad.dns_servers.is_empty() {
                                            "—".into()
                                        } else {
                                            ad.dns_servers.join(", ")
                                        };
                                        let mode = if ad.dhcp_enabled {
                                            "DHCP"
                                        } else if is_it {
                                            "Statico"
                                        } else {
                                            "Static"
                                        };

                                        ui_theme::draw_text(dc, lbl_x, ry, "IPv4", pal.text_dim);
                                        ui_theme::draw_text(dc, val_x, ry, &v4, pal.text);
                                        if show_col2 {
                                            ui_theme::draw_text(dc, col2_x, ry, "IP", pal.text_dim);
                                            ui_theme::draw_text(dc, col2_vx, ry, mode, pal.text);
                                        }
                                        ry += row_step;

                                        ui_theme::draw_text(dc, lbl_x, ry, "Gateway", pal.text_dim);
                                        ui_theme::draw_text(dc, val_x, ry, &gw, pal.text);
                                        if show_col2 {
                                            ui_theme::draw_text(dc, col2_x, ry, "MTU", pal.text_dim);
                                            ui_theme::draw_text(
                                                dc,
                                                col2_vx,
                                                ry,
                                                &ad.mtu.map_or_else(|| "—".into(), |m| m.to_string()),
                                                pal.text,
                                            );
                                        }
                                        ry += row_step;

                                        ui_theme::draw_text(dc, lbl_x, ry, "DNS", pal.text_dim);
                                        ui_theme::draw_text(dc, val_x, ry, &dns, pal.text);
                                        if show_col2 && let Some(mac) = &ad.mac {
                                            ui_theme::draw_text(dc, col2_x, ry, "MAC", pal.text_dim);
                                            ui_theme::draw_text(dc, col2_vx, ry, mac, pal.text_dim);
                                        }
                                        ry += row_step;

                                        if !ad.ipv6_addrs.is_empty() {
                                            ui_theme::draw_text(dc, lbl_x, ry, "IPv6", pal.text_dim);
                                            ui_theme::draw_text(dc, val_x, ry, &ad.ipv6_addrs.join(", "), pal.text_dim);
                                            ry += row_step;
                                        }
                                        if let Some(wf) = &ad.wifi {
                                            ui_theme::draw_text(dc, lbl_x, ry, "Wi-Fi", pal.text_dim);
                                            ui_theme::draw_text(
                                                dc,
                                                val_x,
                                                ry,
                                                &format!(
                                                    "{}  ·  {} {}%  ·  ↓{} / ↑{} Mbps",
                                                    wf.ssid,
                                                    if is_it { "Segnale" } else { "Signal" },
                                                    wf.signal_pct,
                                                    wf.rx_mbps,
                                                    wf.tx_mbps
                                                ),
                                                pal.cyan,
                                            );
                                        }
                                    }
                                    cy += card_h + scale(8);
                                }
                                cy += scale(6);
                            };

                        if physical.is_empty() && virtuals.is_empty() {
                            SelectObject(dc, font_mono);
                            if vis(cy) {
                                ui_theme::draw_text(
                                    dc,
                                    inner_x + scale(10),
                                    cy,
                                    if is_it {
                                        "Nessuna interfaccia attiva rilevata."
                                    } else {
                                        "No active interfaces found."
                                    },
                                    pal.text_dim,
                                );
                            }
                        } else {
                            if !physical.is_empty() {
                                draw_adapter_group(
                                    if is_it { "Schede fisiche" } else { "Physical adapters" },
                                    &physical,
                                    false,
                                );
                            }
                            if !virtuals.is_empty() {
                                draw_adapter_group(
                                    if is_it {
                                        "Interfacce virtuali / VPN / Tunnel"
                                    } else {
                                        "Virtual / VPN / Tunnel adapters"
                                    },
                                    &virtuals,
                                    true,
                                );
                            }
                        }
                    }
                }
                InlineView::Smart => {
                    btn(
                        inner_x,
                        cy,
                        scale(104),
                        if is_it { "Aggiorna" } else { "Refresh" },
                        false,
                        pal.accent,
                        PanelAction::RefreshSmart,
                    );
                    cy += bh + scale(10);
                    if self.smart.drives.is_empty() {
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if self.smart.access_denied {
                                if is_it {
                                    "SMART NVMe: richiede avvio come Amministratore."
                                } else {
                                    "NVMe SMART: requires Admin."
                                }
                            } else if is_it {
                                "Nessun log NVMe SMART esposto (SATA o virtuale)."
                            } else {
                                "No NVMe SMART log exposed (SATA or virtual)."
                            },
                            pal.yellow,
                        );
                        cy += line_h + scale(6);
                    } else {
                        for d in &self.smart.drives {
                            let col = if d.critical_warning != 0 || d.media_errors > 0 || d.life_remaining_pct < 20 {
                                pal.red
                            } else {
                                pal.green
                            };
                            SelectObject(dc, font_title);
                            if vis(cy) {
                                ui_theme::draw_text(
                                    dc,
                                    inner_x,
                                    cy,
                                    &format!(
                                        "PhysicalDrive{} (NVMe)  —  {}% {}  |  {}°C",
                                        d.drive_index,
                                        d.life_remaining_pct,
                                        if is_it { "vita residua" } else { "life left" },
                                        d.temp_c
                                    ),
                                    col,
                                );
                            }
                            cy += line_h;
                            SelectObject(dc, font_mono);
                            if vis(cy) {
                                ui_theme::draw_text(
                                    dc,
                                    inner_x + scale(12),
                                    cy,
                                    &format!(
                                        "TBW: {} GB  Read: {} GB  Spare: {}%  Hours: {}  Unsafe: {}  MediaErr: {}",
                                        d.data_written_gb,
                                        d.data_read_gb,
                                        d.available_spare_pct,
                                        d.power_on_hours,
                                        d.unsafe_shutdowns,
                                        d.media_errors
                                    ),
                                    pal.text,
                                );
                            }
                            cy += line_h + scale(6);
                        }
                    }
                    SelectObject(dc, font_title);
                    if vis(cy) {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it { "Volumi montati" } else { "Mounted volumes" },
                            pal.accent,
                        );
                    }
                    cy += line_h;
                    SelectObject(dc, font_mono);
                    for disk in &self.disks {
                        if vis(cy) {
                            let pct = disk.used_percent();
                            let col = if pct >= 90 {
                                pal.red
                            } else if pct >= 80 {
                                pal.yellow
                            } else {
                                pal.text
                            };
                            ui_theme::draw_text(
                                dc,
                                inner_x + scale(10),
                                cy,
                                &format!(
                                    "{}:   {pct:>3}%   {} {} / {}",
                                    disk.letter,
                                    format_bytes(disk.free_bytes),
                                    if is_it { "liberi" } else { "free" },
                                    format_bytes(disk.total_bytes)
                                ),
                                col,
                            );
                        }
                        cy += line_h;
                    }
                }
                InlineView::Events => {
                    btn(
                        inner_x,
                        cy,
                        scale(104),
                        if is_it { "Aggiorna" } else { "Refresh" },
                        false,
                        pal.accent,
                        PanelAction::RefreshEvents,
                    );
                    btn(
                        inner_x + scale(112),
                        cy,
                        scale(122),
                        if is_it { "Copia report" } else { "Copy report" },
                        false,
                        pal.text,
                        PanelAction::CopyEvents,
                    );
                    cy += bh + scale(10);
                    SelectObject(dc, font_mono);
                    if self.events_loading {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it { "Lettura Event Log…" } else { "Reading Event Log…" },
                            pal.yellow,
                        );
                    } else if let Some(err) = &self.events_error {
                        ui_theme::draw_text(dc, inner_x, cy, err, pal.red);
                    } else if self.events.is_empty() {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Nessun crash o errore critico recente."
                            } else {
                                "No recent crashes or critical errors."
                            },
                            pal.green,
                        );
                    } else {
                        for e in &self.events {
                            if vis(cy) {
                                let col = if e.level <= 2 { pal.red } else { pal.yellow };
                                ui_theme::draw_text(
                                    dc,
                                    inner_x,
                                    cy,
                                    &format!("{}  [{} {}]  {}", e.time_created, e.channel, e.event_id, e.summary),
                                    col,
                                );
                            }
                            cy += line_h;
                        }
                    }
                }
                InlineView::ClickPaste => {
                    let s = crate::app::get_settings_snapshot().map(|(x, _, _)| x).unwrap_or_default();
                    let row_h = scale(30).max(26);
                    let lbl_w = scale(250);
                    let edit_w = scale(96);
                    let edit_h = scale(23).max(20);
                    let rows = [
                        if is_it { "Velocità digitazione (ms / carattere):" } else { "Typing delay (ms / char):" },
                        if is_it { "Ritardo prima dell'inizio (ms):" } else { "Start delay before typing (ms):" },
                        if is_it {
                            "Limite caratteri sicurezza (0 = off):"
                        } else {
                            "Max chars safety prompt (0 = off):"
                        },
                    ];
                    for (idx, lbl) in rows.iter().enumerate() {
                        let edit_y = cy + scale(1);
                        let in_card = edit_y >= card_rc.top && edit_y + edit_h <= card_rc.bottom - scale(4);
                        if vis(cy) {
                            SelectObject(dc, font_body);
                            ui_theme::draw_text(dc, inner_x, cy + scale(4), lbl, pal.text);
                        }
                        if in_card {
                            shown_cp[idx] = Some((sidebar_w + inner_x + lbl_w, edit_y, edit_w, edit_h));
                        }
                        cy += row_h;
                    }
                    btn(
                        inner_x + lbl_w,
                        cy,
                        scale(120),
                        if is_it { "Applica valori" } else { "Apply values" },
                        true,
                        pal.text,
                        PanelAction::ApplyClickPaste,
                    );
                    if let Some(st) = &self.status {
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x + lbl_w + scale(132), cy + scale(4), st, pal.green);
                    }
                    cy += bh + scale(12);

                    // Ritorno a capo: scelta diretta a segmenti
                    SelectObject(dc, font_body);
                    ui_theme::draw_text(
                        dc,
                        inner_x,
                        cy + scale(4),
                        if is_it { "Ritorno a capo (\\n):" } else { "Newline mode (\\n):" },
                        pal.text,
                    );
                    let cur_nl = s.clickpaste_newline_mode;
                    let mut nx = inner_x + lbl_w;
                    for (m, bw) in [(0u32, 68), (1, 96), (2, 58), (3, 76)] {
                        let lbl = NewlineMode::from_u32(m).label(is_it);
                        btn(nx, cy, scale(bw), lbl, cur_nl == m, pal.text, PanelAction::SetClickPasteNewline(m));
                        nx += scale(bw + 6);
                    }
                    cy += bh + scale(12);

                    // Opzioni chiare ON/OFF (l'attivazione dell'icona tray sta in Impostazioni → Icone tray)
                    let opts: [(&str, bool, u32); 3] = [
                        (
                            if is_it { "Taglia a capo finali (Trim)" } else { "Trim trailing newlines" },
                            s.clickpaste_trim_newline,
                            CMD_CLICKPASTE_TRIM,
                        ),
                        (
                            if is_it { "Fallback tasti VK (VM/RDP)" } else { "VK key fallback (VM/RDP)" },
                            s.clickpaste_vk_fallback,
                            CMD_CLICKPASTE_VK_FALLBACK,
                        ),
                        (
                            if is_it { "Svuota clipboard dopo l'incolla" } else { "Clear clipboard after typing" },
                            s.clickpaste_clear_after,
                            CMD_CLICKPASTE_CLEAR_AFTER,
                        ),
                    ];
                    for (lbl, on, cmd) in opts {
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x, cy + scale(4), lbl, pal.text);
                        btn(
                            inner_x + lbl_w,
                            cy,
                            scale(92),
                            if on { if is_it { "✓ ATTIVO" } else { "✓ ON" } } else { "OFF" },
                            on,
                            pal.text_dim,
                            PanelAction::SettingsCmd(cmd),
                        );
                        cy += bh + scale(6);
                    }
                    cy += scale(8);

                    // Azioni principali
                    btn(
                        inner_x,
                        cy,
                        scale(120),
                        if is_it { "Mirino ora" } else { "Target now" },
                        true,
                        pal.text,
                        PanelAction::StartClickPasteTarget,
                    );
                    btn(
                        inner_x + scale(128),
                        cy,
                        scale(126),
                        if is_it { "Incolla tra 3s" } else { "Paste in 3s" },
                        false,
                        pal.text,
                        PanelAction::StartClickPasteCountdown,
                    );
                    btn(inner_x + scale(262), cy, scale(92), "STOP", false, pal.red, PanelAction::StopClickPaste);
                    SelectObject(dc, font_mono);
                    ui_theme::draw_text(
                        dc,
                        inner_x + scale(368),
                        cy + scale(4),
                        "Stop: Win+Esc / Esc / Ctrl+Shift+X",
                        pal.text_dim,
                    );
                }
                InlineView::Caffeine => {
                    let (cur_caf, rem) = power_tools::caffeine_status();
                    let active = cur_caf != CaffeineMode::Off;
                    let lbl_w = scale(280);
                    let edit_w = scale(96);
                    let edit_h = scale(23).max(20);
                    SelectObject(dc, font_body);
                    ui_theme::draw_text(
                        dc,
                        inner_x,
                        cy + scale(4),
                        if is_it {
                            "Durata in minuti (0 = sempre attivo):"
                        } else {
                            "Duration in minutes (0 = always on):"
                        },
                        pal.text,
                    );
                    let edit_y = cy + scale(1);
                    if edit_y >= card_rc.top && edit_y + edit_h <= card_rc.bottom - scale(4) {
                        shown_caf = Some((sidebar_w + inner_x + lbl_w, edit_y, edit_w, edit_h));
                    }
                    cy += scale(36);
                    btn(
                        inner_x,
                        cy,
                        scale(136),
                        if active {
                            if is_it { "Disattiva" } else { "Deactivate" }
                        } else if is_it {
                            "Attiva"
                        } else {
                            "Activate"
                        },
                        active,
                        pal.text,
                        PanelAction::ToggleCaffeine,
                    );
                    cy += bh + scale(14);
                    SelectObject(dc, font_mono);
                    let status_txt = match (cur_caf, rem) {
                        (CaffeineMode::Off, _) => if is_it { "Stato: SPENTO" } else { "Status: OFF" }.to_string(),
                        (_, Some(m)) => {
                            if is_it {
                                format!("Stato: ATTIVO — restano {m} min")
                            } else {
                                format!("Status: ACTIVE — {m} min left")
                            }
                        }
                        (_, None) => {
                            if is_it {
                                "Stato: ATTIVO — senza scadenza".into()
                            } else {
                                "Status: ACTIVE — always on".into()
                            }
                        }
                    };
                    ui_theme::draw_text(dc, inner_x, cy, &status_txt, if active { pal.green } else { pal.text_dim });
                    if let Some(st) = &self.status {
                        cy += line_h + scale(4);
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x, cy, st, pal.cyan);
                    }
                }
                InlineView::Privacy => {
                    btn(
                        inner_x,
                        cy,
                        scale(104),
                        if is_it { "Aggiorna" } else { "Refresh" },
                        false,
                        pal.accent,
                        PanelAction::RefreshPrivacy,
                    );
                    cy += bh + scale(12);
                    SelectObject(dc, font_title);
                    ui_theme::draw_text(
                        dc,
                        inner_x,
                        cy,
                        if is_it { "Microfono" } else { "Microphone" },
                        if self.privacy.mic_apps.is_empty() { pal.text_dim } else { pal.red },
                    );
                    cy += line_h;
                    SelectObject(dc, font_mono);
                    if self.privacy.mic_apps.is_empty() {
                        ui_theme::draw_text(dc, inner_x + scale(10), cy, "Idle", pal.text_dim);
                        cy += line_h;
                    } else {
                        for app in &self.privacy.mic_apps {
                            ui_theme::draw_text(dc, inner_x + scale(10), cy, app, pal.red);
                            cy += line_h;
                        }
                    }
                    cy += scale(10);
                    SelectObject(dc, font_title);
                    ui_theme::draw_text(
                        dc,
                        inner_x,
                        cy,
                        "Webcam",
                        if self.privacy.cam_apps.is_empty() { pal.text_dim } else { pal.red },
                    );
                    cy += line_h;
                    SelectObject(dc, font_mono);
                    if self.privacy.cam_apps.is_empty() {
                        ui_theme::draw_text(dc, inner_x + scale(10), cy, "Idle", pal.text_dim);
                    } else {
                        for app in &self.privacy.cam_apps {
                            ui_theme::draw_text(dc, inner_x + scale(10), cy, app, pal.red);
                            cy += line_h;
                        }
                    }
                }
                InlineView::QuickActions => {
                    let actions: [(&str, &str, PanelAction); 3] = [
                        (
                            if is_it { "Mirino Finestra → PID" } else { "Window → PID" },
                            if is_it {
                                "Clicca qualsiasi finestra per aprire il dettaglio del suo processo."
                            } else {
                                "Click any window to open its process detail inspector."
                            },
                            PanelAction::StartCrosshair,
                        ),
                        (
                            "Flush DNS",
                            if is_it {
                                "Svuota la cache DNS di Windows (dnsapi.dll dinamica)."
                            } else {
                                "Flushes the Windows DNS resolver cache."
                            },
                            PanelAction::FlushDns,
                        ),
                        (
                            if is_it { "Copia IP locale" } else { "Copy local IP" },
                            if is_it {
                                "Copia il primo indirizzo IPv4 locale attivo negli appunti."
                            } else {
                                "Copies the first active local IPv4 address to clipboard."
                            },
                            PanelAction::CopyLocalIp,
                        ),
                    ];
                    for (lbl, desc, act) in actions {
                        btn(inner_x, cy, scale(172), lbl, false, pal.text, act);
                        SelectObject(dc, font_body);
                        ui_theme::draw_text(dc, inner_x + scale(186), cy + scale(4), desc, pal.text_dim);
                        cy += bh + scale(12);
                    }
                    if let Some(st) = &self.status {
                        SelectObject(dc, font_mono);
                        ui_theme::draw_text(dc, inner_x, cy + scale(4), st, pal.green);
                    }
                }
                InlineView::Search => {
                    let edit_h = bh;
                    let refresh_w = scale(98);
                    let cnt_w = scale(78);
                    let edit_w = (inner_r - inner_x - refresh_w - cnt_w - scale(18)).max(scale(140));
                    if cy >= card_rc.top && cy + edit_h <= card_rc.bottom - scale(4) {
                        shown_qs = Some((sidebar_w + inner_x, cy, edit_w, edit_h));
                    }
                    btn(
                        inner_x + edit_w + scale(8),
                        cy,
                        refresh_w,
                        if is_it { "Aggiorna" } else { "Refresh" },
                        false,
                        pal.accent,
                        PanelAction::RefreshSearch,
                    );
                    SelectObject(dc, font_mono);
                    let cnt = if is_it {
                        format!("{} voci", self.qs_matches.len())
                    } else {
                        format!("{} hits", self.qs_matches.len())
                    };
                    ui_theme::draw_text(
                        dc,
                        inner_x + edit_w + refresh_w + scale(18),
                        cy + scale(4),
                        &cnt,
                        pal.text_dim,
                    );
                    cy += edit_h + scale(6);
                    SelectObject(dc, font_body);
                    if vis(cy) {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            cy,
                            if is_it {
                                "Scrivi nome, PID, :8080 (porta esatta), IP, disco, C:\\file (chi lo blocca), servizio o vista  ·  ↑↓ seleziona  ·  Invio apri"
                            } else {
                                "Type name, PID, :8080 (exact port), IP, disk, C:\\file (lockers), service or view  ·  ↑↓ select  ·  Enter open"
                            },
                            pal.text_dim,
                        );
                    }
                    cy += line_h + scale(4);

                    if self.qs_matches.is_empty() {
                        SelectObject(dc, font_mono);
                        if vis(cy) {
                            ui_theme::draw_text(
                                dc,
                                inner_x,
                                cy,
                                if is_it { "Nessun risultato corrispondente." } else { "No matching results." },
                                pal.text_dim,
                            );
                        }
                    } else {
                        SelectObject(dc, font_mono);
                        let row_step = line_h + 2;
                        for (pos, &(is_dyn, idx)) in self.qs_matches.iter().enumerate() {
                            if vis(cy) {
                                let rrc =
                                    RECT { left: inner_x, top: cy, right: inner_r - scale(14), bottom: cy + row_step };
                                let hit_i = self.hit_regions.len();
                                let is_sel = pos == self.qs_selected;
                                let is_hov = hover_idx == Some(hit_i);
                                let bg = if is_sel {
                                    pal.row_sel
                                } else if is_hov {
                                    pal.row_hover
                                } else if pos.is_multiple_of(2) {
                                    pal.row_even
                                } else {
                                    pal.row_odd
                                };
                                let br = windows_sys::Win32::Graphics::Gdi::CreateSolidBrush(bg);
                                windows_sys::Win32::Graphics::Gdi::FillRect(dc, &rrc, br);
                                windows_sys::Win32::Graphics::Gdi::DeleteObject(br);

                                let item = if is_dyn { &self.qs_dynamic[idx] } else { &self.qs_corpus[idx] };
                                let bcol = match item.badge {
                                    "LOCK" | "PRIV" => pal.yellow,
                                    "EVNT" => pal.red,
                                    "NET " | "DISK" => pal.green,
                                    "VIEW" => pal.accent,
                                    _ => pal.cyan,
                                };
                                ui_theme::draw_text(dc, inner_x + scale(6), cy + 2, item.badge, bcol);
                                ui_theme::draw_text(dc, inner_x + scale(58), cy + 2, &item.label, pal.text);
                                self.hit_regions.push((rrc, PanelAction::OpenSearchHit(pos)));
                            }
                            cy += row_step;
                        }
                    }
                }
                InlineView::Diagnostics => {
                    let diag_cards: [(&str, &str, &str); 3] = if is_it {
                        [
                            (
                                "Spike Snapshot",
                                "Cos'è: istantanea forense di CPU, RAM, I/O e numero processi in un dato istante.",
                                "Come si usa: premi Cattura ora durante un picco per salvare i primi colpevoli.",
                            ),
                            (
                                "Processi Lampo",
                                "Cos'è: intercetta i processi che nascono e muoiono in frazioni di secondo (scan ogni 200 ms).",
                                "Come si usa: premi Avvia prima di un comando o installer per vederne nome, durata e cmdline.",
                            ),
                            (
                                "Diff Installer",
                                "Cos'è: confronta voci di avvio, servizi e porte in ascolto prima e dopo un'installazione.",
                                "Come si usa: 1) premi Baseline, 2) installa il programma, 3) premi Confronta.",
                            ),
                        ]
                    } else {
                        [
                            (
                                "Spike Snapshot",
                                "What: forensic snapshot of top CPU, RAM, I/O and process count right now.",
                                "How: click Capture now during a spike to record the top offenders.",
                            ),
                            (
                                "Flash Procs",
                                "What: catches short-lived processes spawned and exited quickly (200 ms poll).",
                                "How: click Start before running a command or installer to see name, duration and cmdline.",
                            ),
                            (
                                "Installer Diff",
                                "What: compares startup entries, services and listening ports before/after installing software.",
                                "How: 1) click Baseline, 2) run installer, 3) click Compare.",
                            ),
                        ]
                    };

                    // Card 1: Spike Snapshot
                    let c1_lines = 2 + self.spikes.len().min(2) + if self.diag_info[0] { 3 } else { 0 };
                    let c1_h = bh + scale(18) + c1_lines as i32 * line_h;
                    let c1_rc = RECT { left: pad, top: cy, right: w - pad, bottom: cy + c1_h };
                    ui_theme::draw_card(dc, &c1_rc, pal.surface, pal.border);
                    let mut iy = cy + scale(10);
                    draw_section_header(
                        dc,
                        diag_cards[0].0,
                        &mut iy,
                        self.diag_info[0],
                        PanelAction::ToggleDiagInfo(0),
                        &mut btn,
                    );
                    if self.diag_info[0] {
                        draw_info_box(dc, inner_x, &mut iy, inner_r, diag_cards[0].1, diag_cards[0].2);
                    }
                    btn(
                        inner_x,
                        iy,
                        scale(112),
                        if is_it { "Cattura ora" } else { "Capture now" },
                        true,
                        pal.text,
                        PanelAction::CaptureSpike,
                    );
                    btn(
                        inner_x + scale(120),
                        iy,
                        scale(82),
                        if is_it { "Pulisci" } else { "Clear" },
                        false,
                        pal.text_dim,
                        PanelAction::ClearSpikes,
                    );
                    iy += bh + scale(6);
                    SelectObject(dc, font_mono);
                    if self.spike_loading {
                        ui_theme::draw_text(dc, inner_x, iy, "Capturing…", pal.yellow);
                    } else {
                        for sp in self.spikes.iter().take(2) {
                            if vis(iy) {
                                ui_theme::draw_text(
                                    dc,
                                    inner_x,
                                    iy,
                                    &format!(
                                        "{} (up {}s, {} proc): CPU {} | RAM {} | I/O {}",
                                        sp.reason,
                                        sp.tick_secs,
                                        sp.total_procs,
                                        sp.top_cpu.first().map_or("—", |p| p.0.as_str()),
                                        sp.top_ram.first().map_or("—", |p| p.0.as_str()),
                                        sp.top_io.first().map_or("—", |p| p.0.as_str())
                                    ),
                                    pal.text,
                                );
                            }
                            iy += line_h;
                        }
                    }
                    cy += c1_h + scale(10);

                    // Card 2: Processi Lampo
                    let flash_snap = self.flash.snapshot();
                    let running = self.flash.is_running();
                    let c2_lines = 1 + flash_snap.len().clamp(1, 8) + if self.diag_info[1] { 3 } else { 0 };
                    let c2_h = bh + scale(18) + c2_lines as i32 * line_h;
                    let c2_rc = RECT { left: pad, top: cy, right: w - pad, bottom: cy + c2_h };
                    ui_theme::draw_card(dc, &c2_rc, pal.surface, pal.border);
                    let mut iy = cy + scale(10);
                    draw_section_header(
                        dc,
                        diag_cards[1].0,
                        &mut iy,
                        self.diag_info[1],
                        PanelAction::ToggleDiagInfo(1),
                        &mut btn,
                    );
                    if self.diag_info[1] {
                        draw_info_box(dc, inner_x, &mut iy, inner_r, diag_cards[1].1, diag_cards[1].2);
                    }
                    btn(
                        inner_x,
                        iy,
                        scale(120),
                        if running {
                            if is_it { "Ferma" } else { "Stop" }
                        } else if is_it {
                            "Avvia (200ms)"
                        } else {
                            "Start (200ms)"
                        },
                        running,
                        pal.text,
                        PanelAction::ToggleFlash,
                    );
                    btn(
                        inner_x + scale(128),
                        iy,
                        scale(82),
                        if is_it { "Pulisci" } else { "Clear" },
                        false,
                        pal.text_dim,
                        PanelAction::ClearFlash,
                    );
                    iy += bh + scale(6);
                    SelectObject(dc, font_mono);
                    let now_ms = GetTickCount64();
                    if flash_snap.is_empty() {
                        ui_theme::draw_text(
                            dc,
                            inner_x,
                            iy,
                            if is_it { "Nessun processo catturato." } else { "No processes captured yet." },
                            pal.text_dim,
                        );
                    } else {
                        for ev in flash_snap.iter().rev().take(8) {
                            if vis(iy) {
                                let tag = if ev.ended_tick_ms.is_some() { "EXIT" } else { "LIVE" };
                                ui_theme::draw_text(
                                    dc,
                                    inner_x,
                                    iy,
                                    &format!(
                                        "{tag} {:>5}ms  PID {:<6} {}  {}",
                                        ev.duration_ms(now_ms),
                                        ev.pid,
                                        ev.name,
                                        ev.cmdline
                                    ),
                                    pal.text_dim,
                                );
                            }
                            iy += line_h;
                        }
                    }
                    cy += c2_h + scale(10);

                    // Card 3: Diff Installer
                    let diff_rows = self
                        .inst_diff
                        .as_ref()
                        .map_or(1, |d| (d.added_startup.len() + d.added_services.len() + d.added_ports.len()).max(1));
                    let c3_lines = 1 + diff_rows + if self.diag_info[2] { 3 } else { 0 };
                    let c3_h = bh + scale(18) + c3_lines as i32 * line_h;
                    let c3_rc = RECT { left: pad, top: cy, right: w - pad, bottom: cy + c3_h };
                    ui_theme::draw_card(dc, &c3_rc, pal.surface, pal.border);
                    let mut iy = cy + scale(10);
                    draw_section_header(
                        dc,
                        diag_cards[2].0,
                        &mut iy,
                        self.diag_info[2],
                        PanelAction::ToggleDiagInfo(2),
                        &mut btn,
                    );
                    if self.diag_info[2] {
                        draw_info_box(dc, inner_x, &mut iy, inner_r, diag_cards[2].1, diag_cards[2].2);
                    }
                    btn(inner_x, iy, scale(124), "1. Baseline", true, pal.text, PanelAction::InstallerBaseline);
                    btn(
                        inner_x + scale(132),
                        iy,
                        scale(112),
                        if is_it { "2. Confronta" } else { "2. Compare" },
                        false,
                        pal.text,
                        PanelAction::InstallerCompare,
                    );
                    iy += bh + scale(6);
                    SelectObject(dc, font_mono);
                    if let Some(d) = &self.inst_diff {
                        if d.added_startup.is_empty() && d.added_services.is_empty() && d.added_ports.is_empty() {
                            ui_theme::draw_text(
                                dc,
                                inner_x,
                                iy,
                                if is_it { "Nessuna novità rilevata." } else { "No changes detected." },
                                pal.text_dim,
                            );
                        }
                        for it in &d.added_startup {
                            if vis(iy) {
                                ui_theme::draw_text(dc, inner_x, iy, &format!("+ AUTO: {it}"), pal.green);
                            }
                            iy += line_h;
                        }
                        for it in &d.added_services {
                            if vis(iy) {
                                ui_theme::draw_text(dc, inner_x, iy, &format!("+ SVC:  {it}"), pal.green);
                            }
                            iy += line_h;
                        }
                        for it in &d.added_ports {
                            if vis(iy) {
                                ui_theme::draw_text(dc, inner_x, iy, &format!("+ PORT: {it}"), pal.yellow);
                            }
                            iy += line_h;
                        }
                    } else if let Some(st) = &self.status {
                        ui_theme::draw_text(dc, inner_x, iy, st, pal.cyan);
                    }
                }
            }

            let total_h = self.line_count(view) as i32 * line_h;
            let view_h = (card_rc.bottom - card_rc.top).max(1);
            let max_s = (total_h - view_h).max(0);
            self.scroll_y = self.scroll_y.clamp(0, max_s);
            let sb_w = scale(10).max(8);
            let sb_x = card_rc.right - sb_w - 1;
            let sb_top = card_rc.top + 1;
            let sb_bottom = card_rc.bottom - 1;
            let min_thumb = scale(24).max(20);
            self.sb_top = sb_top;
            self.sb_view_h = (sb_bottom - sb_top).max(1);
            self.sb_max_scroll = max_s;
            self.sb_thumb_h = ui_theme::scrollbar_thumb_height(self.sb_view_h, total_h, min_thumb);
            self.sb_rect = if max_s > 0 {
                RECT { left: sb_x - scale(4), top: sb_top, right: sb_x + sb_w + 2, bottom: sb_bottom }
            } else {
                RECT { left: 0, top: 0, right: 0, bottom: 0 }
            };
            ui_theme::draw_scrollbar(
                dc,
                ScrollbarSpec {
                    x: sb_x,
                    width: sb_w,
                    top: sb_top,
                    bottom: sb_bottom,
                    scroll_y: self.scroll_y,
                    max_scroll: max_s,
                    total_h,
                    min_thumb,
                    is_dark,
                },
            );
        }

        if let Some(ed) = &self.editors {
            edit_ops.push((ed.cp_delay, shown_cp[0]));
            edit_ops.push((ed.cp_start, shown_cp[1]));
            edit_ops.push((ed.cp_max, shown_cp[2]));
            edit_ops.push((ed.caf_mins, shown_caf));
            edit_ops.push((ed.qs_edit, shown_qs));
        }
        edit_ops
    }
}

fn capture_installer_snapshot() -> InstallerSnapshot {
    let mut engine = InspectEngine::new();
    let snap = engine.scan();
    let mut startup = Vec::new();
    StartupScanner::new().scan(&mut startup);
    let mut svcs = Vec::new();
    let mut socks = Vec::new();
    for p in snap.processes {
        svcs.extend(p.services);
        socks.extend(p.sockets);
    }
    InstallerSnapshot::capture(&startup, &svcs, &socks)
}
