//! Taskbar, DPI, avvio di programmi e finestre di messaggio.
//!
//! Niente ShellExecute: caricherebbe nel processo DLL della shell che poi restano in memoria.
//! Programmi, file e URI si aprono con CreateProcessW, delegando a explorer.exe quando serve.

use core::mem::zeroed;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ELEVATION_REQUIRED, FreeLibrary, GetLastError, HWND, POINT, RECT,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows_sys::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetCursorPos, IsWindow, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW, SM_CXSMICON,
    SPI_GETWORKAREA, SystemParametersInfoW,
};

/// La finestra della taskbar principale (`Shell_TrayWnd`), nulla se Explorer non c'è.
pub fn taskbar() -> HWND {
    // SAFETY: nome di classe terminato da zero.
    unsafe { FindWindowW(wide!("Shell_TrayWnd").as_ptr(), null()) }
}

/// `true` se la finestra esiste ancora.
#[allow(dead_code)]
pub fn is_window(hwnd: HWND) -> bool {
    // SAFETY: IsWindow accetta qualunque valore.
    !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0
}

/// DPI della finestra; 96 se non disponibile.
pub fn dpi_of(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 96;
    }
    // SAFETY: finestra valida o nulla (gestita sopra).
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        d => d,
    }
}

/// Area di lavoro (`rcWork`) e DPI effettivo di un monitor.
#[derive(Clone, Copy)]
pub struct MonitorMetrics {
    pub work: RECT,
    pub dpi: u32,
}

/// Posizione fisica corrente del cursore in coordinate virtuali dello schermo.
pub fn cursor_pos() -> Option<POINT> {
    let mut pt: POINT = unsafe { zeroed() };
    // SAFETY: puntatore a struttura locale valida.
    if unsafe { GetCursorPos(&mut pt) } != 0 { Some(pt) } else { None }
}

/// Area di lavoro del monitor primario, con fallback sicuro.
pub fn primary_work_area() -> RECT {
    let mut rc: RECT = unsafe { zeroed() };
    // SAFETY: `rc` è una struttura RECT valida.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut rc).cast(), 0) } != 0;
    if ok && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
    }
}

/// Query dinamica del DPI effettivo (`MDT_EFFECTIVE_DPI`) di uno specifico `HMONITOR` tramite `shcore.dll`.
/// Carica ed effettua sempre `FreeLibrary` per mantenere zero DLL esterne bloccate in memoria.
fn dpi_for_monitor(hmon: HMONITOR) -> Option<u32> {
    if hmon.is_null() {
        return None;
    }
    // SAFETY: carica solo da System32 e libera sempre l'handle prima di uscire.
    unsafe {
        let shcore = LoadLibraryExW(wide!("shcore.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if shcore.is_null() {
            return None;
        }
        let mut out = None;
        if let Some(proc_addr) = GetProcAddress(shcore, c"GetDpiForMonitor".as_ptr().cast()) {
            type FnGetDpiForMonitor = unsafe extern "system" fn(HMONITOR, u32, *mut u32, *mut u32) -> i32;
            let get_dpi: FnGetDpiForMonitor = core::mem::transmute(proc_addr);
            let mut dx: u32 = 0;
            let mut dy: u32 = 0;
            // MDT_EFFECTIVE_DPI = 0, S_OK = 0
            if get_dpi(hmon, 0, &mut dx, &mut dy) == 0 && dx >= 96 {
                out = Some(dx);
            }
        }
        FreeLibrary(shcore);
        out
    }
}

fn query_monitor_metrics(hmon: HMONITOR, fallback_dpi: u32) -> MonitorMetrics {
    if !hmon.is_null() {
        // SAFETY: `MONITORINFO` inizializzato a zero con `cbSize` corretto.
        unsafe {
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) != 0
                && mi.rcWork.right > mi.rcWork.left
                && mi.rcWork.bottom > mi.rcWork.top
            {
                let dpi = dpi_for_monitor(hmon).unwrap_or(fallback_dpi).max(96);
                return MonitorMetrics { work: mi.rcWork, dpi };
            }
        }
    }
    MonitorMetrics { work: primary_work_area(), dpi: fallback_dpi.max(96) }
}

/// Area di lavoro e DPI effettivo del monitor che contiene (o è più vicino a) `pt`.
pub fn monitor_at_point(pt: POINT) -> MonitorMetrics {
    // SAFETY: `MonitorFromPoint` restituisce il monitor più vicino.
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    query_monitor_metrics(hmon, 96)
}

/// Area di lavoro e DPI effettivo del monitor su cui risiede `hwnd`.
pub fn monitor_for_window(hwnd: HWND) -> MonitorMetrics {
    let win_dpi = dpi_of(hwnd);
    if hwnd.is_null() {
        return MonitorMetrics { work: primary_work_area(), dpi: win_dpi };
    }
    // SAFETY: `hwnd` non nullo; `MonitorFromWindow` accetta qualunque handle valido o nullo.
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    query_monitor_metrics(hmon, win_dpi)
}

/// Lato in pixel delle icone piccole (quelle della tray) a questo DPI.
pub fn small_icon_size(dpi: u32) -> u32 {
    // SAFETY: indice di metrica valido.
    let s = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    if s > 0 { s as u32 } else { (16 * dpi / 96).max(16) }
}

/// Finestra di messaggio informativa, in primo piano. Blocca fino alla chiusura.
pub fn message_box(owner: HWND, title: &[u16], text: &[u16]) {
    // SAFETY: stringhe terminate da zero.
    unsafe { MessageBoxW(owner, text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND) };
}

/// Apre Gestione attività. Per gli amministratori Windows chiede l'elevazione: in quel caso
/// si passa da explorer.exe, che la gestisce senza caricare nulla in nextm.
#[allow(dead_code)]
pub fn open_task_manager() {
    let mut taskmgr = system_dir();
    taskmgr.extend("\\Taskmgr.exe".encode_utf16());
    if let Err(ERROR_ELEVATION_REQUIRED) = spawn(&taskmgr, &quoted(&taskmgr)) {
        open_with_explorer(&taskmgr);
    }
}

/// Apre un file o un URI (es. `ms-settings:taskbar`) con l'azione predefinita, tramite explorer.exe.
/// L'eventuale zero finale di `target` viene ignorato.
pub fn open_with_explorer(target: &[u16]) {
    let target = &target[..target.iter().position(|&c| c == 0).unwrap_or(target.len())];
    let mut explorer = windows_dir();
    explorer.extend("\\explorer.exe".encode_utf16());
    let mut cmd = quoted(&explorer);
    cmd.push(b' ' as u16);
    cmd.extend(quoted(target));
    let _ = spawn(&explorer, &cmd);
}

/// Avvia `app` con la riga di comando `cmdline` (entrambe senza zero finale).
/// Restituisce il codice d'errore di Windows se non parte.
fn spawn(app: &[u16], cmdline: &[u16]) -> Result<(), u32> {
    let app: Vec<u16> = app.iter().copied().chain(core::iter::once(0)).collect();
    // CreateProcessW può modificare la riga di comando: serve un buffer scrivibile.
    let mut cmd: Vec<u16> = cmdline.iter().copied().chain(core::iter::once(0)).collect();
    // SAFETY: strutture azzerate con cb corretto; stringhe terminate da zero; handle chiusi subito.
    unsafe {
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        if CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, 0, null(), null(), &si, &mut pi) == 0 {
            return Err(GetLastError());
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Mette tra virgolette (sempre: i percorsi possono contenere spazi).
fn quoted(s: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len() + 2);
    out.push(b'"' as u16);
    out.extend_from_slice(s);
    out.push(b'"' as u16);
    out
}

fn system_dir() -> Vec<u16> {
    let mut buf = [0u16; 260];
    // SAFETY: buffer valido della dimensione indicata.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf[..n.min(buf.len())].to_vec()
}

fn windows_dir() -> Vec<u16> {
    let mut buf = [0u16; 260];
    // SAFETY: come sopra.
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf[..n.min(buf.len())].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ptr::null_mut;

    #[test]
    fn icon_size_scales_with_dpi() {
        assert_eq!(small_icon_size(96), 16);
        assert!(small_icon_size(144) >= 24);
    }

    #[test]
    fn missing_window_defaults_to_96_dpi() {
        assert_eq!(dpi_of(null_mut()), 96);
        assert!(!is_window(null_mut()));
    }

    #[test]
    fn system_folders_are_found() {
        let sys = String::from_utf16_lossy(&system_dir()).to_ascii_lowercase();
        let win = String::from_utf16_lossy(&windows_dir()).to_ascii_lowercase();
        assert!(sys.ends_with("\\system32"), "{sys}");
        assert!(sys.starts_with(&win), "{sys} / {win}");
    }

    #[test]
    fn quoting() {
        let q = quoted(&"C:\\a b\\c.exe".encode_utf16().collect::<Vec<u16>>());
        assert_eq!(String::from_utf16_lossy(&q), "\"C:\\a b\\c.exe\"");
    }

    #[test]
    fn spawn_reports_missing_programs() {
        let missing: Vec<u16> = "C:\\non\\esiste.exe".encode_utf16().collect();
        assert!(spawn(&missing, &quoted(&missing)).is_err());
    }

    #[test]
    fn monitor_queries_return_valid_work_area_and_dpi() {
        let m_pt = monitor_at_point(POINT { x: 0, y: 0 });
        assert!(m_pt.dpi >= 96);
        assert!(m_pt.work.right > m_pt.work.left);
        assert!(m_pt.work.bottom > m_pt.work.top);

        let m_null = monitor_for_window(null_mut());
        assert!(m_null.dpi >= 96);
        assert!(m_null.work.right > m_null.work.left);
        assert!(m_null.work.bottom > m_null.work.top);
    }
}
