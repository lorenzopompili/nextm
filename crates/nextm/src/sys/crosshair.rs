//! Mirino di selezione finestra/punto a schermo condiviso tra:
//! - **Mirino Window → Processo** (apre i dettagli della finestra/processo puntato)
//! - **ClickPaste nativo** (sceglie il campo di testo dove digitare la clipboard)
//!
//! Usa una finestra di cattura trasparente sul desktop virtuale (`alpha = 1`, cursore `IDC_CROSS`)
//! e una cornice vuota `WS_EX_TRANSPARENT` blu Windows 11 attorno alla finestra puntata.
//! Nessun hook globale a basso livello (zero overhead a riposo).

use core::mem::zeroed;
use core::ptr::{null, null_mut};
use std::cell::RefCell;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CombineRgn, CreateFontW, CreateRectRgn, CreateSolidBrush, DeleteObject, FillRgn, RGN_DIFF, SelectObject, SetBkMode,
    SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GetClassNameW, GetCursorPos, GetTopWindow, GetWindow,
    GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, LoadCursorW,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetCursor,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
};

use crate::sys::shell;
use crate::sys::ui_theme::{self, UiPalette};

const CAPTURE_CLASS: &[u16] =
    &[b'n' as u16, b'e' as u16, b'x' as u16, b't' as u16, b'm' as u16, b'C' as u16, b'a' as u16, b'p' as u16, 0];
const FRAME_CLASS: &[u16] =
    &[b'n' as u16, b'e' as u16, b'x' as u16, b't' as u16, b'm' as u16, b'F' as u16, b'r' as u16, b'm' as u16, 0];

const LWA_ALPHA: u32 = 0x02;
const VK_ESCAPE: u32 = 0x1B;
const IDC_CROSS: *const u16 = 32515 as *const u16;
const FRAME_THICKNESS: i32 = 3;
/// Dimensione compatta dell'overlay di cattura che segue il cursore:
/// evita di coprire l'intero monitor e non attiva mai il "Non disturbare / schermo intero" di Windows 11.
const CAPTURE_SIZE: i32 = 220;
const CAPTURE_HALF: i32 = CAPTURE_SIZE / 2;
const GWL_EXSTYLE: i32 = -20;

/// Esito della selezione col mirino.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TargetHit {
    pub hwnd: HWND,
    pub pid: u32,
    pub x: i32,
    pub y: i32,
    pub title: String,
    pub class_name: String,
}

type PickCallback = Box<dyn FnOnce(TargetHit)>;

struct CrosshairState {
    capture_hwnd: HWND,
    frame_hwnd: HWND,
    banner_hwnd: HWND,
    last_target: HWND,
    callback: Option<PickCallback>,
}

thread_local! {
    static STATE: RefCell<Option<CrosshairState>> = const { RefCell::new(None) };
    static REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_classes() {
    REGISTERED.with(|flag| {
        if *flag.borrow() {
            return;
        }
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let wc_cap = WNDCLASSW {
            lpfnWndProc: Some(capture_wndproc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(null_mut(), IDC_CROSS) },
            lpszClassName: CAPTURE_CLASS.as_ptr(),
            ..unsafe { zeroed() }
        };
        let wc_frm = WNDCLASSW {
            lpfnWndProc: Some(frame_wndproc),
            hInstance: hinst,
            lpszClassName: FRAME_CLASS.as_ptr(),
            ..unsafe { zeroed() }
        };
        let wc_bnr = WNDCLASSW {
            lpfnWndProc: Some(banner_wndproc),
            hInstance: hinst,
            lpszClassName: BANNER_CLASS.as_ptr(),
            ..unsafe { zeroed() }
        };
        unsafe {
            RegisterClassW(&wc_cap);
            RegisterClassW(&wc_frm);
            RegisterClassW(&wc_bnr);
        }
        *flag.borrow_mut() = true;
    });
}

/// Vero se una selezione col mirino è attualmente attiva.
pub fn is_active() -> bool {
    STATE.with(|c| c.try_borrow().ok().is_some_and(|g| g.is_some()))
}

/// Annulla immediatamente un'eventuale selezione col mirino in corso.
pub fn cancel() {
    let taken = STATE.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(st) = taken {
        unsafe {
            ReleaseCapture();
            if !st.banner_hwnd.is_null() {
                DestroyWindow(st.banner_hwnd);
            }
            if !st.frame_hwnd.is_null() {
                DestroyWindow(st.frame_hwnd);
            }
            if !st.capture_hwnd.is_null() {
                DestroyWindow(st.capture_hwnd);
            }
        }
    }
}

/// Banner compatto in alto che rende immediatamente visibile la modalità mirino attiva.
const BANNER_CLASS: &[u16] =
    &[b'n' as u16, b'e' as u16, b'x' as u16, b't' as u16, b'm' as u16, b'B' as u16, b'n' as u16, b'r' as u16, 0];

unsafe extern "system" fn banner_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = unsafe { zeroed() };
        let hdc = unsafe { windows_sys::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
        let mut rc: RECT = unsafe { zeroed() };
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc) };
        let pal = UiPalette::for_theme(true);
        unsafe {
            ui_theme::draw_card(hdc, &rc, pal.header_bg, pal.accent);
            SetBkMode(hdc, TRANSPARENT as i32);
            let segoe: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(-15, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 5, 0, segoe.as_ptr());
            let old = SelectObject(hdc, font.cast());
            ui_theme::draw_text(
                hdc,
                16,
                10,
                "Mirino attivo — Clicca il campo/finestra  •  Esc / Tasto destro annulla",
                pal.accent_text,
            );
            SelectObject(hdc, old);
            DeleteObject(font.cast());
            windows_sys::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Avvia la modalità mirino su tutto il desktop virtuale (multi-monitor).
/// Alla conferma con clic sinistro esegue `on_pick`; `Esc` o clic destro annullano.
pub fn start(on_pick: impl FnOnce(TargetHit) + 'static) {
    cancel();
    ensure_classes();

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let cursor = shell::cursor_pos().unwrap_or(POINT { x: 400, y: 400 });

    let frame_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            FRAME_CLASS.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if !frame_hwnd.is_null() {
        unsafe { SetLayeredWindowAttributes(frame_hwnd, 0, 230, LWA_ALPHA) };
    }

    let mon = shell::cursor_pos().map_or_else(|| shell::monitor_for_window(null_mut()), shell::monitor_at_point);
    let b_w = ui_theme::scale_dpi(500, mon.dpi);
    let b_h = ui_theme::scale_dpi(38, mon.dpi);
    let b_x = mon.work.left + ((mon.work.right - mon.work.left) - b_w) / 2;
    let b_y = mon.work.top + ui_theme::scale_dpi(14, mon.dpi);
    let banner_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            BANNER_CLASS.as_ptr(),
            null(),
            WS_POPUP,
            b_x,
            b_y,
            b_w,
            b_h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if !banner_hwnd.is_null() {
        unsafe {
            SetLayeredWindowAttributes(banner_hwnd, 0, 240, LWA_ALPHA);
            ShowWindow(banner_hwnd, SW_SHOWNOACTIVATE);
        }
    }

    let capture_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CAPTURE_CLASS.as_ptr(),
            null(),
            WS_POPUP,
            cursor.x - CAPTURE_HALF,
            cursor.y - CAPTURE_HALF,
            CAPTURE_SIZE,
            CAPTURE_SIZE,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if capture_hwnd.is_null() {
        unsafe {
            if !banner_hwnd.is_null() {
                DestroyWindow(banner_hwnd);
            }
            if !frame_hwnd.is_null() {
                DestroyWindow(frame_hwnd);
            }
        }
        return;
    }

    unsafe {
        // Quasi invisibile ma intercetta clic su tutto lo schermo senza alterare la vista.
        SetLayeredWindowAttributes(capture_hwnd, 0, 1, LWA_ALPHA);
        ShowWindow(capture_hwnd, SW_SHOWNOACTIVATE);
        SetForegroundWindow(capture_hwnd);
        SetCapture(capture_hwnd);
        SetCursor(LoadCursorW(null_mut(), IDC_CROSS));
    }

    STATE.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            *g = Some(CrosshairState {
                capture_hwnd,
                frame_hwnd,
                banner_hwnd,
                last_target: null_mut(),
                callback: Some(Box::new(on_pick)),
            });
        }
    });
}

fn find_target_under(pt: POINT, capture_hwnd: HWND, frame_hwnd: HWND, banner_hwnd: HWND) -> HWND {
    // Cammina lo Z-order delle finestre top-level senza MAI nascondere/rimostrare `capture_hwnd`
    // (evita qualsiasi flicker della taskbar o della campanellina "Non disturbare" su Windows 11).
    unsafe {
        let mut cur = GetTopWindow(null_mut());
        let mut guard = 0usize;
        while !cur.is_null() && guard < 1024 {
            guard += 1;
            if cur != capture_hwnd
                && cur != frame_hwnd
                && cur != banner_hwnd
                && IsWindowVisible(cur) != 0
                && IsIconic(cur) == 0
            {
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TRANSPARENT) == 0 {
                    let mut rc: RECT = zeroed();
                    if GetWindowRect(cur, &mut rc) != 0
                        && pt.x >= rc.left
                        && pt.x < rc.right
                        && pt.y >= rc.top
                        && pt.y < rc.bottom
                        && (rc.right - rc.left) >= 16
                        && (rc.bottom - rc.top) >= 16
                    {
                        return cur;
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
        null_mut()
    }
}

fn update_frame(frame_hwnd: HWND, target: HWND) {
    if frame_hwnd.is_null() {
        return;
    }
    if target.is_null() {
        unsafe { ShowWindow(frame_hwnd, SW_HIDE) };
        return;
    }
    let mut rc: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(target, &mut rc) } == 0 {
        return;
    }
    // Rientro di 2 px così la cornice non coincide mai esattamente col rettangolo intero del monitor.
    rc.left += 2;
    rc.top += 2;
    rc.right -= 2;
    rc.bottom -= 2;
    let w = (rc.right - rc.left).max(0);
    let h = (rc.bottom - rc.top).max(0);
    if w < 10 || h < 10 {
        return;
    }
    unsafe {
        let outer = CreateRectRgn(0, 0, w, h);
        let inner = CreateRectRgn(FRAME_THICKNESS, FRAME_THICKNESS, w - FRAME_THICKNESS, h - FRAME_THICKNESS);
        CombineRgn(outer, outer, inner, RGN_DIFF);
        DeleteObject(inner.cast());
        // Il sistema diventa proprietario di `outer` dopo SetWindowRgn.
        SetWindowRgn(frame_hwnd, outer, 1);
        SetWindowPos(frame_hwnd, (-1isize) as HWND, rc.left, rc.top, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

unsafe extern "system" fn frame_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = unsafe { zeroed() };
        let hdc = unsafe { windows_sys::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
        let mut rc: RECT = unsafe { zeroed() };
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc) };
        let pal = UiPalette::for_theme(true);
        let color: COLORREF = pal.accent;
        let rgn = unsafe { CreateRectRgn(rc.left, rc.top, rc.right, rc.bottom) };
        let br = unsafe { CreateSolidBrush(color) };
        unsafe {
            FillRgn(hdc, rgn, br);
            DeleteObject(br.cast());
            DeleteObject(rgn.cast());
            windows_sys::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn capture_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SETCURSOR => {
            unsafe { SetCursor(LoadCursorW(null_mut(), IDC_CROSS)) };
            1
        }
        WM_MOUSEMOVE => {
            let mut pt = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut pt) };
            let (cap, frm, bnr, last) = STATE
                .with(|c| {
                    c.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|s| (s.capture_hwnd, s.frame_hwnd, s.banner_hwnd, s.last_target)))
                })
                .unwrap_or((null_mut(), null_mut(), null_mut(), null_mut()));
            if !cap.is_null() {
                unsafe {
                    SetWindowPos(
                        cap,
                        (-1isize) as HWND,
                        pt.x - CAPTURE_HALF,
                        pt.y - CAPTURE_HALF,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                let target = find_target_under(pt, cap, frm, bnr);
                if target != last {
                    STATE.with(|c| {
                        if let Ok(mut g) = c.try_borrow_mut()
                            && let Some(s) = g.as_mut()
                        {
                            s.last_target = target;
                        }
                    });
                    update_frame(frm, target);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut pt) };
            let taken = STATE.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.take()));
            if let Some(mut st) = taken {
                unsafe {
                    ReleaseCapture();
                    if !st.banner_hwnd.is_null() {
                        DestroyWindow(st.banner_hwnd);
                    }
                    if !st.frame_hwnd.is_null() {
                        DestroyWindow(st.frame_hwnd);
                    }
                    if !st.capture_hwnd.is_null() {
                        DestroyWindow(st.capture_hwnd);
                    }
                }
                let target = unsafe { WindowFromPoint(pt) };
                let mut pid = 0u32;
                if !target.is_null() {
                    unsafe { GetWindowThreadProcessId(target, &mut pid) };
                }
                let mut title_buf = [0u16; 256];
                let tlen =
                    if target.is_null() { 0 } else { unsafe { GetWindowTextW(target, title_buf.as_mut_ptr(), 256) } };
                let mut cls_buf = [0u16; 128];
                let clen =
                    if target.is_null() { 0 } else { unsafe { GetClassNameW(target, cls_buf.as_mut_ptr(), 128) } };
                let hit = TargetHit {
                    hwnd: target,
                    pid,
                    x: pt.x,
                    y: pt.y,
                    title: if tlen > 0 { String::from_utf16_lossy(&title_buf[..tlen as usize]) } else { String::new() },
                    class_name: if clen > 0 {
                        String::from_utf16_lossy(&cls_buf[..clen as usize])
                    } else {
                        String::new()
                    },
                };
                if let Some(cb) = st.callback.take() {
                    cb(hit);
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            cancel();
            0
        }
        WM_KEYDOWN if wparam as u32 == VK_ESCAPE => {
            cancel();
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
