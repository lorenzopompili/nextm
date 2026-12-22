//! ClickPaste nativo per Windows: digita il contenuto testuale della clipboard come eventi
//! tastiera reali (`SendInput` / `KEYEVENTF_UNICODE` o fallback `Virtual-Key`), superando i
//! campi password, form web e sessioni RDP/VNC/VM che bloccano `Ctrl+V`.
//!
//! Usa solo `user32.dll` e `kernel32.dll` già linkate staticamente in `nextm.exe`.

use core::mem::{size_of, zeroed};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use nextm_render::canvas::Canvas;
use nextm_render::color::Color;
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SHIFT,
    VK_TAB, VkKeyScanW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, MB_ICONWARNING, MB_OKCANCEL, MessageBoxW, SetForegroundWindow,
};

use crate::sys::crosshair;

const CF_UNICODETEXT: u32 = 13;
const IDOK: i32 = 1;

static CANCEL_TYPING: AtomicBool = AtomicBool::new(false);
static IS_TYPING: AtomicBool = AtomicBool::new(false);

/// Modalità di gestione dei ritorni a capo (`\n`, `\r\n`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewlineMode {
    Enter,
    ShiftEnter,
    Tab,
    Ignore,
}

impl NewlineMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::ShiftEnter,
            2 => Self::Tab,
            3 => Self::Ignore,
            _ => Self::Enter,
        }
    }

    #[cfg(test)]
    pub fn to_u32(self) -> u32 {
        match self {
            Self::Enter => 0,
            Self::ShiftEnter => 1,
            Self::Tab => 2,
            Self::Ignore => 3,
        }
    }

    pub fn label(self, is_it: bool) -> &'static str {
        match (self, is_it) {
            (Self::Enter, _) => "Enter",
            (Self::ShiftEnter, _) => "Shift+Enter",
            (Self::Tab, _) => "Tab",
            (Self::Ignore, true) => "Ignora",
            (Self::Ignore, false) => "Ignore",
        }
    }
}

/// Configurazione completa del modulo ClickPaste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickPasteConfig {
    pub char_delay_ms: u32,
    pub start_delay_ms: u32,
    pub newline_mode: NewlineMode,
    pub trim_trailing_newline: bool,
    pub vk_fallback: bool,
    pub clear_clipboard_after: bool,
    pub max_chars: u32,
}

impl Default for ClickPasteConfig {
    fn default() -> Self {
        Self {
            char_delay_ms: 5,
            start_delay_ms: 300,
            newline_mode: NewlineMode::Enter,
            trim_trailing_newline: true,
            vk_fallback: false,
            clear_clipboard_after: false,
            max_chars: 4096,
        }
    }
}

/// Vero se la digitazione asincrona è attualmente in corso.
pub fn is_typing() -> bool {
    IS_TYPING.load(Ordering::Relaxed)
}

/// Interrompe immediatamente una digitazione in corso.
pub fn cancel_typing() {
    CANCEL_TYPING.store(true, Ordering::Relaxed);
}

/// Vero se l'utente preme l'arresto d'emergenza (`Win+Esc`, `Esc` oppure `Ctrl+Shift+X`).
#[inline]
fn emergency_stop_pressed() -> bool {
    unsafe {
        if GetAsyncKeyState(i32::from(VK_ESCAPE)) < 0 {
            return true;
        }
        let ctrl = GetAsyncKeyState(i32::from(VK_CONTROL)) < 0;
        let shift = GetAsyncKeyState(i32::from(VK_SHIFT)) < 0;
        let x = GetAsyncKeyState(i32::from(b'X')) < 0;
        ctrl && shift && x
    }
}

/// Attende `total_ms` a fettine da 10 ms controllando l'arresto d'emergenza (`Win+Esc` / `Esc` / `Ctrl+Shift+X`).
/// Restituisce `true` se annullato.
fn sleep_interruptible(total_ms: u32) -> bool {
    let mut left = total_ms;
    while left > 0 {
        if CANCEL_TYPING.load(Ordering::Relaxed) || emergency_stop_pressed() {
            CANCEL_TYPING.store(true, Ordering::Relaxed);
            return true;
        }
        let slice = left.min(10);
        thread::sleep(Duration::from_millis(u64::from(slice)));
        left -= slice;
    }
    CANCEL_TYPING.load(Ordering::Relaxed) || emergency_stop_pressed()
}

/// Legge il testo Unicode attualmente presente nella clipboard di Windows.
pub fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let handle: HANDLE = GetClipboardData(CF_UNICODETEXT);
        let text = if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                // Limite prudenziale a 1M UTF-16 unit.
                while len < 1_048_576 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(core::slice::from_raw_parts(ptr, len));
                GlobalUnlock(handle);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        text
    }
}

/// Svuota la clipboard di Windows (utile dopo aver digitato password).
pub fn clear_clipboard() {
    unsafe {
        if OpenClipboard(null_mut()) != 0 {
            EmptyClipboard();
            CloseClipboard();
        }
    }
}

/// Prepara il testo secondo le opzioni (trim a capo finale + normalizzazione `\r\n`).
pub fn prepare_text(raw: &str, trim_trailing: bool) -> String {
    let mut s = raw.replace("\r\n", "\n").replace('\r', "\n");
    if trim_trailing {
        while s.ends_with('\n') {
            s.pop();
        }
    }
    s
}

fn is_shell_surface(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return true;
    }
    let mut cls = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&cls[..len as usize]);
    matches!(
        name.as_str(),
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" | "Progman" | "WorkerW"
    )
}

/// Avvia la modalità mirino per ClickPaste: al clic nel campo target, attende il rilascio fisico
/// del pulsante, ripristina il focus sulla finestra reale (escludendo taskbar/tray) e digita.
pub fn start_target_mode(cfg: ClickPasteConfig, is_it: bool) {
    if crosshair::is_active() {
        crosshair::cancel();
        return;
    }
    if is_typing() {
        cancel_typing();
        return;
    }
    crosshair::start(move |hit| {
        if hit.hwnd.is_null() {
            return;
        }
        let root = unsafe {
            let anc = GetAncestor(hit.hwnd, GA_ROOT);
            if anc.is_null() { hit.hwnd } else { anc }
        };
        // Non iniettare mai clic o tasti sulla barra delle applicazioni o sulla tray di Windows.
        if is_shell_surface(hit.hwnd) || is_shell_surface(root) {
            return;
        }
        spawn_typing(cfg, is_it, cfg.start_delay_ms, Some(root as usize));
    });
}

/// Digita la clipboard nella finestra attualmente in focus dopo un conto alla rovescia (es. 3000 ms).
pub fn start_countdown(cfg: ClickPasteConfig, is_it: bool, countdown_ms: u32) {
    if is_typing() {
        cancel_typing();
        return;
    }
    spawn_typing(cfg, is_it, countdown_ms, None);
}

fn spawn_typing(cfg: ClickPasteConfig, is_it: bool, initial_delay_ms: u32, focus_root: Option<usize>) {
    let Some(raw) = read_clipboard_text() else {
        return;
    };
    let text = prepare_text(&raw, cfg.trim_trailing_newline);
    if text.is_empty() {
        return;
    }
    let char_count = text.chars().count();
    if cfg.max_chars > 0 && char_count > cfg.max_chars as usize {
        let msg = if is_it {
            format!(
                "La clipboard contiene {char_count} caratteri (soglia di sicurezza {}).\nVuoi digitarli comunque?",
                cfg.max_chars
            )
        } else {
            format!("Clipboard contains {char_count} characters (safety limit {}).\nType them anyway?", cfg.max_chars)
        };
        let msg_w: Vec<u16> = msg.encode_utf16().chain(core::iter::once(0)).collect();
        let title_w: Vec<u16> = "nextm — ClickPaste\0".encode_utf16().collect();
        let resp = unsafe { MessageBoxW(null_mut(), msg_w.as_ptr(), title_w.as_ptr(), MB_OKCANCEL | MB_ICONWARNING) };
        if resp != IDOK {
            return;
        }
    }

    CANCEL_TYPING.store(false, Ordering::Relaxed);
    IS_TYPING.store(true, Ordering::Relaxed);
    thread::spawn(move || {
        // Se arriviamo dal mirino: lascia terminare il rilascio fisico del clic sinistro e stabilizza
        // focus/IME prima di fare clic sintetico sul campo scelto (evita flicker taskbar/tray su Win11).
        if let Some(root_raw) = focus_root {
            if sleep_interruptible(80) {
                IS_TYPING.store(false, Ordering::Relaxed);
                return;
            }
            let root = root_raw as HWND;
            if is_shell_surface(root) {
                IS_TYPING.store(false, Ordering::Relaxed);
                return;
            }
            unsafe { SetForegroundWindow(root) };
            if sleep_interruptible(30) {
                IS_TYPING.store(false, Ordering::Relaxed);
                return;
            }
            send_left_click();
            if sleep_interruptible(25) {
                IS_TYPING.store(false, Ordering::Relaxed);
                return;
            }
        }
        if initial_delay_ms > 0 && sleep_interruptible(initial_delay_ms) {
            IS_TYPING.store(false, Ordering::Relaxed);
            return;
        }
        // Quando `char_delay_ms == 0` inviamo in blocchi da 16 caratteri con micro-pausa di 2 ms
        // per evitare di saturare la coda VK_PACKET di Explorer/DWM su Windows 11.
        if cfg.char_delay_ms == 0 && !cfg.vk_fallback {
            let mut batch: Vec<INPUT> = Vec::with_capacity(64);
            let mut in_batch = 0usize;
            for ch in text.chars() {
                if CANCEL_TYPING.load(Ordering::Relaxed) || emergency_stop_pressed() {
                    CANCEL_TYPING.store(true, Ordering::Relaxed);
                    break;
                }
                if ch == '\n' || ch == '\t' {
                    if !batch.is_empty() {
                        unsafe { SendInput(batch.len() as u32, batch.as_ptr(), size_of::<INPUT>() as i32) };
                        batch.clear();
                        in_batch = 0;
                    }
                    if ch == '\n' {
                        match cfg.newline_mode {
                            NewlineMode::Enter => send_vk(VK_RETURN, false, false),
                            NewlineMode::ShiftEnter => send_vk(VK_RETURN, true, false),
                            NewlineMode::Tab => send_vk(VK_TAB, false, false),
                            NewlineMode::Ignore => {}
                        }
                    } else {
                        send_vk(VK_TAB, false, false);
                    }
                    continue;
                }
                push_unicode_char_inputs(&mut batch, ch);
                in_batch += 1;
                if in_batch >= 16 {
                    unsafe { SendInput(batch.len() as u32, batch.as_ptr(), size_of::<INPUT>() as i32) };
                    batch.clear();
                    in_batch = 0;
                    if sleep_interruptible(2) {
                        break;
                    }
                }
            }
            if !batch.is_empty() && !CANCEL_TYPING.load(Ordering::Relaxed) {
                unsafe { SendInput(batch.len() as u32, batch.as_ptr(), size_of::<INPUT>() as i32) };
            }
        } else {
            for ch in text.chars() {
                if CANCEL_TYPING.load(Ordering::Relaxed) || emergency_stop_pressed() {
                    CANCEL_TYPING.store(true, Ordering::Relaxed);
                    break;
                }
                if ch == '\n' {
                    match cfg.newline_mode {
                        NewlineMode::Enter => send_vk(VK_RETURN, false, false),
                        NewlineMode::ShiftEnter => send_vk(VK_RETURN, true, false),
                        NewlineMode::Tab => send_vk(VK_TAB, false, false),
                        NewlineMode::Ignore => {}
                    }
                } else if ch == '\t' {
                    send_vk(VK_TAB, false, false);
                } else if cfg.vk_fallback {
                    send_char_vk_or_unicode(ch);
                } else {
                    send_unicode_char(ch);
                }
                if cfg.char_delay_ms > 0 && sleep_interruptible(cfg.char_delay_ms) {
                    break;
                }
            }
        }
        if cfg.clear_clipboard_after && !CANCEL_TYPING.load(Ordering::Relaxed) {
            clear_clipboard();
        }
        IS_TYPING.store(false, Ordering::Relaxed);
    });
}

fn send_left_click() {
    let down = [INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_LEFTDOWN, time: 0, dwExtraInfo: 0 },
        },
    }];
    let up = [INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_LEFTUP, time: 0, dwExtraInfo: 0 },
        },
    }];
    unsafe {
        SendInput(1, down.as_ptr(), size_of::<INPUT>() as i32);
        thread::sleep(Duration::from_millis(10));
        SendInput(1, up.as_ptr(), size_of::<INPUT>() as i32);
    }
}

/// Aggiunge down+up dell'intero carattere Unicode (coppie surrogate unite in un solo blocco).
fn push_unicode_char_inputs(out: &mut Vec<INPUT>, ch: char) {
    let mut buf = [0u16; 2];
    for &unit in ch.encode_utf16(&mut buf).iter() {
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: KEYEVENTF_UNICODE, time: 0, dwExtraInfo: 0 },
            },
        });
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
}

fn send_unicode_char(ch: char) {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(4);
    push_unicode_char_inputs(&mut inputs, ch);
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

fn send_vk(vk: u16, shift: bool, ctrl: bool) {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(6);
    let push_key = |list: &mut Vec<INPUT>, key: u16, up: bool| {
        list.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    };
    if ctrl {
        push_key(&mut inputs, VK_CONTROL, false);
    }
    if shift {
        push_key(&mut inputs, VK_SHIFT, false);
    }
    push_key(&mut inputs, vk, false);
    push_key(&mut inputs, vk, true);
    if shift {
        push_key(&mut inputs, VK_SHIFT, true);
    }
    if ctrl {
        push_key(&mut inputs, VK_CONTROL, true);
    }
    let _ = unsafe { zeroed::<INPUT>() };
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

fn send_char_vk_or_unicode(ch: char) {
    let mut buf = [0u16; 2];
    let encoded = ch.encode_utf16(&mut buf);
    if encoded.len() == 1 {
        let mapped = unsafe { VkKeyScanW(encoded[0]) };
        if mapped != -1 {
            let vk = (mapped & 0xFF) as u16;
            let shift = (mapped & 0x0100) != 0;
            let ctrl = (mapped & 0x0200) != 0;
            send_vk(vk, shift, ctrl);
            return;
        }
    }
    send_unicode_char(ch);
}

/// Disegna l'icona tray dedicata di ClickPaste (tavolette clipboard + freccia paste)
/// nello stesso stile nitido delle altre icone di `nextm`.
pub fn draw_clickpaste_icon(canvas: &mut Canvas, color: Color) {
    canvas.clear();
    let w = canvas.width() as i32;
    let h = canvas.height() as i32;
    if w < 8 || h < 8 {
        return;
    }
    let t = (w / 16).max(1) as u32;
    let ti = t as i32;
    let left = (w * 3 / 16).max(1);
    let right = (w * 13 / 16).min(w - 2);
    let top = (h * 3 / 16).max(2);
    let bottom = (h * 14 / 16).min(h - 1);
    let bw = (right - left).max(1) as u32;
    let bh = (bottom - top).max(1) as u32;

    // Clip in alto
    let clip_w = ((right - left) / 2).max(2) as u32;
    let clip_x = left + (right - left - clip_w as i32) / 2;
    canvas.fill_rect(clip_x, (top - ti).max(0), clip_w, t * 2, color);

    // Cornice clipboard
    canvas.fill_rect(left, top, bw, t, color);
    canvas.fill_rect(left, bottom - ti, bw, t, color);
    canvas.fill_rect(left, top, t, bh, color);
    canvas.fill_rect(right - ti, top, t, bh, color);

    // Righe di testo stilizzate ("digitazione")
    let line_x = left + ti * 2;
    let line_w = (right - left - ti * 4).max(2) as u32;
    let y1 = top + (bottom - top) * 3 / 10;
    let y2 = top + (bottom - top) * 5 / 10;
    let y3 = top + (bottom - top) * 7 / 10;
    canvas.fill_rect(line_x, y1, line_w, t, color);
    canvas.fill_rect(line_x, y2, (line_w * 3 / 4).max(1), t, color);
    canvas.fill_rect(line_x, y3, (line_w * 2 / 4).max(1), t, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_and_trims_newlines() {
        assert_eq!(prepare_text("hello\r\nworld\r\n\n", true), "hello\nworld");
        assert_eq!(prepare_text("hello\r\nworld\r\n", false), "hello\nworld\n");
    }

    #[test]
    fn newline_mode_roundtrip() {
        for m in [NewlineMode::Enter, NewlineMode::ShiftEnter, NewlineMode::Tab, NewlineMode::Ignore] {
            assert_eq!(NewlineMode::from_u32(m.to_u32()), m);
        }
    }

    #[test]
    fn draws_clickpaste_tray_icon() {
        let mut c = Canvas::new(16, 16);
        draw_clickpaste_icon(&mut c, Color::rgb(255, 255, 255));
        assert!((0..16).any(|y| (0..16).any(|x| c.pixel(x, y).a > 0)));
    }
}
