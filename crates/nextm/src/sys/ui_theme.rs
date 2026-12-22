//! Palette, styling DWM e helper GDI condivisi tra tutte le finestre e pannelli di nextm
//! (`inspect_win`, `proc_detail_win`, Lock Finder, ClickPaste, Event Log, SMART, `Ctrl+K`).

use core::ffi::c_void;
use core::mem::zeroed;

use nextm_metrics::sys::dll::Library;
use windows_sys::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, FrameRect, GetTextExtentPoint32W, HDC, SetTextColor, TextOutW,
};

/// Palette unificata Windows 11 in formato BGR (`COLORREF`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct UiPalette {
    pub bg: COLORREF,
    pub header_bg: COLORREF,
    pub surface: COLORREF,
    pub table_header: COLORREF,
    pub row_even: COLORREF,
    pub row_odd: COLORREF,
    pub row_hover: COLORREF,
    pub row_sel: COLORREF,
    pub btn_bg: COLORREF,
    pub btn_hover: COLORREF,
    pub accent: COLORREF,
    pub accent_text: COLORREF,
    pub border: COLORREF,
    pub text: COLORREF,
    pub text_dim: COLORREF,
    pub cyan: COLORREF,
    pub green: COLORREF,
    pub yellow: COLORREF,
    pub red: COLORREF,
}

impl UiPalette {
    /// Restituisce la palette canonica chiara o scura di `nextm`.
    pub const fn for_theme(is_dark: bool) -> Self {
        if is_dark {
            Self {
                bg: 0x001F_1F1F,
                header_bg: 0x0018_1818,
                surface: 0x0024_2424,
                table_header: 0x0025_2525,
                row_even: 0x001F_1F1F,
                row_odd: 0x0023_2323,
                row_hover: 0x002D_2D2D,
                row_sel: 0x0071_4709,
                btn_bg: 0x002B_2B2B,
                btn_hover: 0x0038_3838,
                accent: 0x00D7_7800, // #0078D7 in BGR
                accent_text: 0x00FF_FFFF,
                border: 0x0033_3333,
                text: 0x00E0_E0E0,
                text_dim: 0x0088_8888,
                cyan: 0x00B0_C94E,
                green: 0x005B_B84D,
                yellow: 0x000A_ADCD,
                red: 0x0033_33FF,
            }
        } else {
            Self {
                bg: 0x00F3_F3F3,
                header_bg: 0x00E5_E5E5,
                surface: 0x00FF_FFFF,
                table_header: 0x00E0_E0E0,
                row_even: 0x00FF_FFFF,
                row_odd: 0x00F8_F8F8,
                row_hover: 0x00EA_EAEA,
                row_sel: 0x00CE_E5FF,
                btn_bg: 0x00DC_DCDC,
                btn_hover: 0x00CE_CECE,
                accent: 0x00D7_7800,
                accent_text: 0x00FF_FFFF,
                border: 0x00CC_CCCC,
                text: 0x001A_1A1A,
                text_dim: 0x0066_6666,
                cyan: 0x0088_7818,
                green: 0x0026_7E1C,
                yellow: 0x0000_78A0,
                red: 0x0022_22CC,
            }
        }
    }
}

/// Scala un valore logico in pixel al DPI corrente.
#[allow(dead_code)]
#[inline]
pub const fn scale_dpi(val: i32, dpi: u32) -> i32 {
    (val * dpi as i32 + 48) / 96
}

/// Calcola l'altezza sicura del thumb della scrollbar senza violare `min <= max`.
#[inline]
pub fn scrollbar_thumb_height(viewport_h: i32, total_h: i32, min_h: i32) -> i32 {
    if viewport_h <= 0 || total_h <= 0 {
        return 0;
    }
    let raw = (((viewport_h as f32) / (total_h as f32)) * viewport_h as f32) as i32;
    let clamped_min = min_h.max(1).min(viewport_h);
    raw.clamp(clamped_min, viewport_h)
}

/// Applica barra del titolo scura/chiara e angoli arrotondati di Windows 11 caricando
/// dinamicamente `dwmapi.dll` da System32 (con `FreeLibrary` automatico via `Library`).
pub fn apply_dwm_styling(hwnd: HWND, is_dark: bool) {
    let Some(dwm) = Library::load("dwmapi.dll") else {
        return;
    };
    let Some(proc_ptr) = dwm.proc(b"DwmSetWindowAttribute\0") else {
        return;
    };
    type FnDwmSetWindowAttribute = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
    let set_attr: FnDwmSetWindowAttribute = unsafe { core::mem::transmute(proc_ptr) };

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;

    let dark_val: i32 = i32::from(is_dark);
    let round_val: u32 = DWMWCP_ROUND;
    unsafe {
        set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark_val).cast(), size_of::<i32>() as u32);
        set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round_val).cast(), size_of::<u32>() as u32);
    }
}

/// Disegna una card/pannello con sfondo e bordo uniforme.
///
/// # Safety
/// `dc` deve essere un handle GDI valido.
pub unsafe fn draw_card(dc: HDC, rc: &RECT, bg: COLORREF, border: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(bg);
        FillRect(dc, rc, br);
        DeleteObject(br);
        let fb = CreateSolidBrush(border);
        FrameRect(dc, rc, fb);
        DeleteObject(fb);
    }
}

/// Disegna un pulsante piatto uniforme con etichetta centrata.
///
/// # Safety
/// `dc` deve essere un handle GDI valido.
pub unsafe fn draw_button(dc: HDC, rc: &RECT, label: &str, bg: COLORREF, border: COLORREF, fg: COLORREF) {
    unsafe {
        draw_card(dc, rc, bg, border);
        let w: Vec<u16> = label.encode_utf16().collect();
        if w.is_empty() {
            return;
        }
        let mut sz: SIZE = zeroed();
        GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
        let tx = rc.left + (rc.right - rc.left - sz.cx) / 2;
        let ty = rc.top + (rc.bottom - rc.top - sz.cy) / 2;
        SetTextColor(dc, fg);
        TextOutW(dc, tx, ty, w.as_ptr(), w.len() as i32);
    }
}

/// Disegna una tab nello stile identico alla barra superiore della finestra principale.
///
/// # Safety
/// `dc` deve essere un handle GDI valido.
pub unsafe fn draw_tab(dc: HDC, rc: &RECT, label: &str, active: bool, pal: &UiPalette) {
    let bg = if active { pal.accent } else { pal.btn_bg };
    let fg = if active { pal.accent_text } else { pal.text_dim };
    unsafe {
        let br = CreateSolidBrush(bg);
        FillRect(dc, rc, br);
        DeleteObject(br);
        let w: Vec<u16> = label.encode_utf16().collect();
        if w.is_empty() {
            return;
        }
        let mut sz: SIZE = zeroed();
        GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
        let tx = rc.left + (rc.right - rc.left - sz.cx) / 2;
        let ty = rc.top + (rc.bottom - rc.top - sz.cy) / 2;
        SetTextColor(dc, fg);
        TextOutW(dc, tx, ty, w.as_ptr(), w.len() as i32);
    }
}

/// Disegna una stringa UTF-8 a coordinate `(x, y)`.
///
/// # Safety
/// `dc` deve essere un handle GDI valido.
pub unsafe fn draw_text(dc: HDC, x: i32, y: i32, text: &str, color: COLORREF) {
    let w: Vec<u16> = text.encode_utf16().collect();
    if w.is_empty() {
        return;
    }
    unsafe {
        SetTextColor(dc, color);
        TextOutW(dc, x, y, w.as_ptr(), w.len() as i32);
    }
}

/// Parametri geometrici e di stato per il disegno di una scrollbar verticale uniforme.
#[derive(Clone, Copy, Debug)]
pub struct ScrollbarSpec {
    pub x: i32,
    pub width: i32,
    pub top: i32,
    pub bottom: i32,
    pub scroll_y: i32,
    pub max_scroll: i32,
    pub total_h: i32,
    pub min_thumb: i32,
    pub is_dark: bool,
}

/// Disegna una scrollbar verticale uniforme con cursore proporzionato.
///
/// # Safety
/// `dc` deve essere un handle GDI valido.
pub unsafe fn draw_scrollbar(dc: HDC, spec: ScrollbarSpec) {
    if spec.max_scroll <= 0 || spec.bottom <= spec.top || spec.width <= 0 {
        return;
    }
    let viewport_h = (spec.bottom - spec.top).max(1);
    let thumb_h = scrollbar_thumb_height(viewport_h, spec.total_h.max(viewport_h), spec.min_thumb);
    let avail = (viewport_h - thumb_h).max(1);
    let thumb_y =
        spec.top + ((spec.scroll_y.clamp(0, spec.max_scroll) as f32 / spec.max_scroll as f32) * avail as f32) as i32;

    let track_bg: COLORREF = if spec.is_dark { 0x0019_1919 } else { 0x00E8_E8E8 };
    let thumb_bg: COLORREF = if spec.is_dark { 0x0040_4040 } else { 0x00B0_B0B0 };
    let track_rc = RECT { left: spec.x, top: spec.top, right: spec.x + spec.width, bottom: spec.bottom };
    let thumb_rc = RECT { left: spec.x + 1, top: thumb_y, right: spec.x + spec.width - 1, bottom: thumb_y + thumb_h };
    unsafe {
        let t_br = CreateSolidBrush(track_bg);
        FillRect(dc, &track_rc, t_br);
        DeleteObject(t_br);
        let c_br = CreateSolidBrush(thumb_bg);
        FillRect(dc, &thumb_rc, c_br);
        DeleteObject(c_br);
    }
}
