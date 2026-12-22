//! Tooltip flottante ultraleggero e nativo per `nextm` (zero `comctl32.dll`, zero import extra).
//!
//! Usa una micro-finestra `WS_POPUP | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`
//! stilizzata con `ui_theme.rs` che appare accanto al cursore su qualsiasi pulsante, toggle,
//! stepper o voce di menu senza mai rubare il focus.

use core::mem::zeroed;
use core::ptr::{null, null_mut};
use std::cell::RefCell;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, DeleteObject, EndPaint, GetTextExtentPoint32W, HFONT, InvalidateRect, PAINTSTRUCT,
    SelectObject, SetBkMode, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetCursorPos, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SetWindowPos, ShowWindow, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::sys::shell;
use crate::sys::ui_theme::{self, UiPalette};

const HINT_CLASS: &[u16] =
    &[b'n' as u16, b'e' as u16, b'x' as u16, b't' as u16, b'm' as u16, b'H' as u16, b'n' as u16, b't' as u16, 0];

struct HintState {
    hwnd: HWND,
    text: String,
    is_dark: bool,
    dpi: u32,
    font: HFONT,
    visible: bool,
}

impl Drop for HintState {
    fn drop(&mut self) {
        if !self.font.is_null() {
            unsafe { DeleteObject(self.font.cast()) };
        }
    }
}

thread_local! {
    static HINT: RefCell<Option<HintState>> = const { RefCell::new(None) };
    static REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_class() {
    REGISTERED.with(|flag| {
        if *flag.borrow() {
            return;
        }
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(hint_wndproc),
            hInstance: hinst,
            lpszClassName: HINT_CLASS.as_ptr(),
            ..unsafe { zeroed() }
        };
        unsafe { RegisterClassW(&wc) };
        *flag.borrow_mut() = true;
    });
}

fn make_font(dpi: u32) -> HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let h = -((9 * dpi.max(96) as i32 + 36) / 72);
    unsafe { CreateFontW(h, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) }
}

/// Mostra o aggiorna il tooltip flottante vicino al cursore.
/// Se `text` è `None` (o vuoto), nasconde subito il tooltip.
pub fn show_near_cursor(text: Option<&str>, is_dark: bool, dpi: u32) {
    let Some(msg) = text.filter(|t| !t.is_empty()) else {
        hide();
        return;
    };
    ensure_class();
    let dpi = dpi.max(96);

    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return;
    }

    let existing = HINT.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)));
    if existing.is_none() {
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT,
                HINT_CLASS.as_ptr(),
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
        if hwnd.is_null() {
            return;
        }
        let font = make_font(dpi);
        HINT.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                *g = Some(HintState { hwnd, text: String::new(), is_dark, dpi, font, visible: false });
            }
        });
    }

    let mut target_hwnd: HWND = null_mut();
    let mut need_move = false;
    let mut need_repaint = false;
    let mut win_w = 0i32;
    let mut win_h = 0i32;

    HINT.with(|cell| {
        let Ok(mut g) = cell.try_borrow_mut() else { return };
        let Some(st) = g.as_mut() else { return };
        target_hwnd = st.hwnd;
        if st.dpi != dpi {
            if !st.font.is_null() {
                unsafe { DeleteObject(st.font.cast()) };
            }
            st.font = make_font(dpi);
            st.dpi = dpi;
            need_repaint = true;
        }
        if st.is_dark != is_dark {
            st.is_dark = is_dark;
            need_repaint = true;
        }
        if st.text != msg {
            st.text = msg.to_string();
            need_repaint = true;
            need_move = true;
        }
        if !st.visible {
            st.visible = true;
            need_move = true;
            need_repaint = true;
        }
        // Misura esatta della label con GDI
        let pad_x = ui_theme::scale_dpi(10, dpi);
        let pad_y = ui_theme::scale_dpi(6, dpi);
        let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(st.hwnd) };
        let mut sz = SIZE { cx: 120, cy: 16 };
        if !dc.is_null() {
            let wide: Vec<u16> = st.text.encode_utf16().collect();
            unsafe {
                let old = SelectObject(dc, st.font.cast());
                GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut sz);
                SelectObject(dc, old);
                windows_sys::Win32::Graphics::Gdi::ReleaseDC(st.hwnd, dc);
            }
        }
        win_w = (sz.cx + pad_x * 2).min(ui_theme::scale_dpi(460, dpi));
        win_h = sz.cy + pad_y * 2;
    });

    if target_hwnd.is_null() {
        return;
    }

    let mon = shell::monitor_at_point(pt);
    let ox = ui_theme::scale_dpi(14, dpi);
    let oy = ui_theme::scale_dpi(20, dpi);
    let mut x = pt.x + ox;
    let mut y = pt.y + oy;
    if x + win_w > mon.work.right - 4 {
        x = (mon.work.right - win_w - 4).max(mon.work.left + 4);
    }
    if y + win_h > mon.work.bottom - 4 {
        y = (pt.y - win_h - ui_theme::scale_dpi(8, dpi)).max(mon.work.top + 4);
    }

    unsafe {
        if need_move {
            SetWindowPos(target_hwnd, (-1isize) as HWND, x, y, win_w, win_h, SWP_NOACTIVATE);
            ShowWindow(target_hwnd, SW_SHOWNOACTIVATE);
        } else {
            // Segue dolcemente solo se visibile? Meglio fermo vicino al bottone (meno jitter!)
        }
        if need_repaint {
            InvalidateRect(target_hwnd, null(), 0);
        }
    }
}

/// Nasconde immediatamente il tooltip flottante.
pub fn hide() {
    HINT.with(|cell| {
        if let Ok(mut g) = cell.try_borrow_mut()
            && let Some(st) = g.as_mut()
            && st.visible
        {
            st.visible = false;
            unsafe { ShowWindow(st.hwnd, SW_HIDE) };
        }
    });
}

unsafe extern "system" fn hint_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = unsafe { zeroed() };
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        let mut rc: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(hwnd, &mut rc) };
        HINT.with(|cell| {
            let Ok(g) = cell.try_borrow() else { return };
            let Some(st) = g.as_ref() else { return };
            let pal = UiPalette::for_theme(st.is_dark);
            let pad_x = ui_theme::scale_dpi(10, st.dpi);
            let pad_y = ui_theme::scale_dpi(6, st.dpi);
            unsafe {
                ui_theme::draw_card(hdc, &rc, pal.header_bg, pal.accent);
                SetBkMode(hdc, TRANSPARENT as i32);
                SelectObject(hdc, st.font.cast());
                ui_theme::draw_text(hdc, pad_x, pad_y, &st.text, pal.text);
            }
        });
        unsafe { EndPaint(hwnd, &ps) };
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
