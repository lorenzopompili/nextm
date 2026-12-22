//! Finestra popup ricca per l'hover sulle icone della tray ("riquadro").
//!
//! Mostra tutte le metriche attive in una scheda moderna di Windows 11:
//! - CPU, saturazione e dettaglio per-core in colonne verticali pulite
//! - RAM (percentuale e GB)
//! - Rete (download e upload con interfaccia)
//! - GPU & VRAM
//! - Temperature (CPU ACPI, GPU con modello, Disco con etichetta)
//! - Dischi montati (spazio e velocità I/O)
//!
//! Adattamento Per-Monitor DPI e area di lavoro:
//! - Risoluzione e DPI vengono letti dinamicamente dal monitor di destinazione sotto il cursore.
//! - Se su monitor più piccoli o con scaling alto la card supera l'altezza disponibile, passa
//!   automaticamente a layout compatto o a 2 colonne per non sforare mai lo schermo.
//!
//! Non prende mai il focus (`WS_EX_NOACTIVATE`), angoli arrotondati e tema scuro/chiaro DWM,
//! doppio buffer GDI senza sfarfallio.

#![allow(unsafe_op_in_unsafe_fn)]

use core::cell::{Cell, RefCell};
use core::mem::zeroed;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, FrameRect, GetStockObject, GetTextExtentPoint32W, HDC, HFONT, IntersectClipRect,
    InvalidateRect, LineTo, MoveToEx, NULL_PEN, PAINTSTRUCT, PS_DOT, PS_SOLID, Polygon, Polyline, RestoreDC, SRCCOPY,
    SaveDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW, UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect, HWND_TOPMOST, IsWindowVisible,
    MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowPos, ShowWindow,
    WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::sys::shell::{self, MonitorMetrics};
use crate::wide::WBuf;
use nextm_metrics::saturation::SatState;

pub const HOVER_CLASS: &[u16] = wide!("nextm-hover");
const WM_DPICHANGED_MSG: u32 = 0x02E0;

#[derive(Clone, Debug)]
pub struct HoverSnapshot {
    pub is_dark: bool,
    pub is_it: bool,
    pub dpi: u32,

    pub cpu_active: bool,
    pub cpu_percent: Option<u8>,
    pub cpu_utility: Option<u8>,
    pub sat_state: SatState,
    pub sat_top_proc: Option<(String, u32)>,
    pub cpu_cores: Option<Vec<u8>>,

    pub ram_active: bool,
    pub ram_percent: Option<u8>,
    pub ram_used_x10: Option<u32>,
    pub ram_total_x10: Option<u32>,

    pub net_active: bool,
    pub net_label: Option<String>,
    pub net_down: Option<String>,
    pub net_up: Option<String>,

    pub temp_acpi_active: bool,
    pub temp_acpi_c: Option<i16>,
    pub temp_acpi_fixed: bool,

    pub temp_gpu_active: bool,
    pub temp_gpu_c: Option<i16>,
    pub temp_gpu_name: Option<String>,

    pub temp_disk_active: bool,
    pub temp_disk_c: Option<i16>,
    pub temp_disk_label: Option<String>,

    pub disk_space_active: bool,
    pub mounted_disks: Vec<nextm_metrics::disk::MountedDisk>,

    pub top_cpu_procs: Vec<(String, String)>,
    pub top_ram_procs: Vec<(String, String)>,
    pub top_net_procs: Vec<(String, String)>,

    pub cpu_sparkline: Vec<u8>,
    pub ram_sparkline: Vec<u8>,
    pub net_sparkline: Vec<u8>,
    pub net_spark_min: Option<String>,
    pub net_spark_avg: Option<String>,
    pub net_spark_max: Option<String>,

    pub gpu_active: bool,
    pub gpu_name: Option<String>,
    pub gpu_3d_pct: Option<u8>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,

    pub cpu_throttled: bool,
    pub cpu_mhz: Option<u32>,

    pub net_diag_active: bool,
    pub net_wifi_ssid: Option<String>,
    pub net_wifi_signal: Option<u32>,
    pub net_gw_rtt_ms: Option<u32>,
    pub net_dns_rtt_ms: Option<u32>,

    pub privacy_active: bool,
    pub mic_apps: Vec<String>,
    pub cam_apps: Vec<String>,

    pub smart_active: bool,
    pub smart_drives: Vec<(u32, u8, i32)>,

    pub health_active: bool,
    pub health_hung: usize,
    pub health_leaks: usize,
    pub health_orphans: usize,
}

impl Default for HoverSnapshot {
    fn default() -> Self {
        HoverSnapshot {
            is_dark: true,
            is_it: true,
            dpi: 96,
            cpu_active: true,
            cpu_percent: None,
            cpu_utility: None,
            sat_state: SatState::Normal,
            sat_top_proc: None,
            cpu_cores: None,
            ram_active: false,
            ram_percent: None,
            ram_used_x10: None,
            ram_total_x10: None,
            net_active: false,
            net_label: None,
            net_down: None,
            net_up: None,
            temp_acpi_active: false,
            temp_acpi_c: None,
            temp_acpi_fixed: false,
            temp_gpu_active: false,
            temp_gpu_c: None,
            temp_gpu_name: None,
            temp_disk_active: false,
            temp_disk_c: None,
            temp_disk_label: None,
            disk_space_active: true,
            mounted_disks: Vec::new(),
            top_cpu_procs: Vec::new(),
            top_ram_procs: Vec::new(),
            top_net_procs: Vec::new(),
            cpu_sparkline: Vec::new(),
            ram_sparkline: Vec::new(),
            net_sparkline: Vec::new(),
            net_spark_min: None,
            net_spark_avg: None,
            net_spark_max: None,
            gpu_active: false,
            gpu_name: None,
            gpu_3d_pct: None,
            vram_used_mb: None,
            vram_total_mb: None,
            cpu_throttled: false,
            cpu_mhz: None,
            net_diag_active: false,
            net_wifi_ssid: None,
            net_wifi_signal: None,
            net_gw_rtt_ms: None,
            net_dns_rtt_ms: None,
            privacy_active: false,
            mic_apps: Vec::new(),
            cam_apps: Vec::new(),
            smart_active: false,
            smart_drives: Vec::new(),
            health_active: false,
            health_hung: 0,
            health_leaks: 0,
            health_orphans: 0,
        }
    }
}

struct HoverFonts {
    dpi: u32,
    title: HFONT,
    body: HFONT,
    mono: HFONT,
}

impl HoverFonts {
    unsafe fn new(dpi: u32) -> Self {
        Self {
            dpi,
            title: create_gdi_font(dpi, 9, 600, false),
            body: create_gdi_font(dpi, 9, 400, false),
            mono: create_gdi_font(dpi, 9, 400, true),
        }
    }

    unsafe fn destroy(&mut self) {
        if !self.title.is_null() {
            DeleteObject(self.title);
            self.title = null_mut();
        }
        if !self.body.is_null() {
            DeleteObject(self.body);
            self.body = null_mut();
        }
        if !self.mono.is_null() {
            DeleteObject(self.mono);
            self.mono = null_mut();
        }
    }
}

impl Drop for HoverFonts {
    fn drop(&mut self) {
        unsafe {
            self.destroy();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupKind {
    Cpu,
    Ram,
    Net,
    Gpu,
    Temp,
    Disks,
    Extras,
}

#[derive(Clone, Copy, Debug)]
struct LayoutStyle {
    pad_x: i32,
    pad_y: i32,
    sub_indent: i32,
    proc_indent: i32,
    line_h: i32,
    core_line_h: i32,
    small_gap: i32,
    spark_pad: i32,
    group_gap: i32,
    col_gap: i32,
    spark_h: i32,
    max_top_procs: usize,
    show_sparklines: bool,
}

impl LayoutStyle {
    fn normal(dpi: u32) -> Self {
        let s = dpi.max(96) as f32 / 96.0;
        Self {
            pad_x: (14.0 * s) as i32,
            pad_y: (12.0 * s) as i32,
            sub_indent: (8.0 * s) as i32,
            proc_indent: (8.0 * s) as i32,
            line_h: (16.0 * s) as i32,
            core_line_h: (14.0 * s) as i32,
            small_gap: (4.0 * s) as i32,
            spark_pad: (2.0 * s) as i32,
            group_gap: (12.0 * s) as i32,
            col_gap: (14.0 * s) as i32,
            spark_h: (30.0 * s) as i32,
            max_top_procs: 5,
            show_sparklines: true,
        }
    }

    fn compact(dpi: u32, max_top_procs: usize, show_sparklines: bool) -> Self {
        let s = dpi.max(96) as f32 / 96.0;
        Self {
            pad_x: (12.0 * s) as i32,
            pad_y: (8.0 * s) as i32,
            sub_indent: (6.0 * s) as i32,
            proc_indent: (6.0 * s) as i32,
            line_h: (14.0 * s).round().max(13.0) as i32,
            core_line_h: (13.0 * s).round().max(12.0) as i32,
            small_gap: (2.0 * s) as i32,
            spark_pad: (2.0 * s) as i32,
            group_gap: (6.0 * s) as i32,
            col_gap: (12.0 * s) as i32,
            spark_h: (18.0 * s) as i32,
            max_top_procs,
            show_sparklines,
        }
    }
}

#[derive(Clone, Debug)]
struct PlacedGroup {
    kind: GroupKind,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Debug)]
struct HoverLayout {
    width: i32,
    height: i32,
    style: LayoutStyle,
    divider_x: Option<i32>,
    groups: Vec<PlacedGroup>,
}

struct HoverRenderState {
    snapshot: HoverSnapshot,
    layout: HoverLayout,
}

thread_local! {
    static CURRENT_DATA: RefCell<Option<HoverRenderState>> = const { RefCell::new(None) };
    static HOVER_FONTS: RefCell<Option<HoverFonts>> = const { RefCell::new(None) };
    static ANCHOR_POS: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static IN_SET_POS: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn hover_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_DPICHANGED_MSG => {
            if !IN_SET_POS.with(|c| c.get()) && IsWindowVisible(hwnd) != 0 {
                let new_dpi = ((wparam & 0xFFFF) as u32).max(96);
                let mon = shell::monitor_for_window(hwnd);
                let target_dpi = new_dpi.max(96);
                let (ax, ay) = ANCHOR_POS.with(|c| c.get());
                let mut target_pos: Option<(i32, i32, i32, i32)> = None;
                CURRENT_DATA.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.snapshot.dpi = target_dpi;
                        st.layout = compute_layout_in_work(&st.snapshot, mon.work);
                        let (px, py) =
                            calculate_position_in_work(ax, ay, st.layout.width, st.layout.height, mon.work, target_dpi);
                        target_pos = Some((px, py, st.layout.width, st.layout.height));
                    }
                });
                if let Some((px, py, w, h)) = target_pos {
                    IN_SET_POS.with(|c| c.set(true));
                    SetWindowPos(hwnd, HWND_TOPMOST, px, py, w, h, SWP_NOACTIVATE);
                    IN_SET_POS.with(|c| c.set(false));
                    InvalidateRect(hwnd, null(), 1);
                }
            }
            0
        }
        WM_DISPLAYCHANGE => {
            if IsWindowVisible(hwnd) != 0 {
                ShowWindow(hwnd, SW_HIDE);
            }
            CURRENT_DATA.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    *guard = None;
                }
            });
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_null() {
                CURRENT_DATA.with(|cell| {
                    if let Ok(guard) = cell.try_borrow()
                        && let Some(state) = guard.as_ref()
                    {
                        paint_hover(hwnd, hdc, state);
                    }
                });
                EndPaint(hwnd, &ps);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn rect_eq(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

pub struct HoverWindow {
    hwnd: HWND,
    width: i32,
    height: i32,
    pos_x: i32,
    pos_y: i32,
    anchor_x: i32,
    anchor_y: i32,
    monitor_dpi: u32,
    monitor_work: RECT,
    is_dark: Option<bool>,
}

impl HoverWindow {
    pub fn new(parent: HWND) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let mut wc: WNDCLASSEXW = zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(hover_wndproc);
            wc.hInstance = instance;
            wc.lpszClassName = HOVER_CLASS.as_ptr();
            let _ = RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                HOVER_CLASS.as_ptr(),
                wide!("nextm-hover").as_ptr(),
                WS_POPUP,
                0,
                0,
                300,
                200,
                parent,
                null_mut(),
                instance,
                null(),
            );

            if hwnd.is_null() {
                return None;
            }

            Some(HoverWindow {
                hwnd,
                width: 300,
                height: 200,
                pos_x: 0,
                pos_y: 0,
                anchor_x: 0,
                anchor_y: 0,
                monitor_dpi: 0,
                monitor_work: zeroed(),
                is_dark: None,
            })
        }
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    pub fn hide(&mut self) {
        if self.is_visible() {
            unsafe {
                ShowWindow(self.hwnd, SW_HIDE);
            }
            CURRENT_DATA.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    *guard = None;
                }
            });
        }
        // Forza ricalcolo completo alla prossima apparizione (utile dopo cambio schermo/DPI).
        self.monitor_dpi = 0;
        self.monitor_work = unsafe { zeroed() };
    }

    pub fn contains_point(&self, pt: POINT, tolerance: i32) -> bool {
        let mut rc: RECT = unsafe { zeroed() };
        unsafe {
            GetWindowRect(self.hwnd, &mut rc);
        }
        pt.x >= rc.left - tolerance
            && pt.x <= rc.right + tolerance
            && pt.y >= rc.top - tolerance
            && pt.y <= rc.bottom + tolerance
    }

    pub fn anchor_distance(&self, pt: POINT) -> i32 {
        let dx = (pt.x - self.anchor_x).abs();
        let dy = (pt.y - self.anchor_y).abs();
        dx.max(dy)
    }

    pub fn monitor_changed(&self, pt: POINT) -> bool {
        let mon = shell::monitor_at_point(pt);
        self.monitor_dpi != mon.dpi || !rect_eq(self.monitor_work, mon.work)
    }

    pub fn show_or_update(&mut self, data: HoverSnapshot, x: i32, y: i32) {
        let mon = shell::monitor_at_point(POINT { x, y });
        let was_visible = self.is_visible();
        let anchor_moved = (x - self.anchor_x).abs() > 30 || (y - self.anchor_y).abs() > 30;
        self.anchor_x = x;
        self.anchor_y = y;
        ANCHOR_POS.with(|c| c.set((x, y)));

        self.apply_snapshot_on_monitor(data, mon, was_visible, anchor_moved, true);
    }

    pub fn refresh_if_visible(&mut self, data: HoverSnapshot) {
        if self.is_visible() {
            let mon = shell::monitor_at_point(POINT { x: self.anchor_x, y: self.anchor_y });
            self.apply_snapshot_on_monitor(data, mon, true, false, false);
        }
    }

    fn apply_snapshot_on_monitor(
        &mut self,
        mut data: HoverSnapshot,
        mon: MonitorMetrics,
        was_visible: bool,
        anchor_moved: bool,
        show_if_hidden: bool,
    ) {
        data.dpi = mon.dpi;
        let is_dark = data.is_dark;
        let layout = compute_layout_in_work(&data, mon.work);
        let req_w = layout.width;
        let req_h = layout.height;

        let mon_changed = self.monitor_dpi != mon.dpi || !rect_eq(self.monitor_work, mon.work);
        let size_changed = self.width != req_w || self.height != req_h || self.window_size_mismatch(req_w, req_h);

        self.width = req_w;
        self.height = req_h;
        self.monitor_dpi = mon.dpi;
        self.monitor_work = mon.work;

        CURRENT_DATA.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                *guard = Some(HoverRenderState { snapshot: data, layout });
            }
        });

        unsafe {
            if self.is_dark != Some(is_dark) || mon_changed {
                crate::sys::ui_theme::apply_dwm_styling(self.hwnd, is_dark);
                self.is_dark = Some(is_dark);
            }
            if !was_visible || anchor_moved || size_changed || mon_changed {
                let (pos_x, pos_y) =
                    calculate_position_in_work(self.anchor_x, self.anchor_y, req_w, req_h, mon.work, mon.dpi);
                self.pos_x = pos_x;
                self.pos_y = pos_y;
                IN_SET_POS.with(|c| c.set(true));
                SetWindowPos(self.hwnd, HWND_TOPMOST, pos_x, pos_y, req_w, req_h, SWP_NOACTIVATE);
                IN_SET_POS.with(|c| c.set(false));
            }

            if show_if_hidden && !was_visible {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            InvalidateRect(self.hwnd, null(), 0);
            UpdateWindow(self.hwnd);
        }
    }

    fn window_size_mismatch(&self, req_w: i32, req_h: i32) -> bool {
        let mut wr: RECT = unsafe { zeroed() };
        unsafe {
            if GetWindowRect(self.hwnd, &mut wr) == 0 {
                return true;
            }
        }
        (wr.right - wr.left) != req_w || (wr.bottom - wr.top) != req_h
    }
}

impl Drop for HoverWindow {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }
        CURRENT_DATA.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                *guard = None;
            }
        });
    }
}

fn top_procs_row_count(len: usize, max_items: usize) -> usize {
    if len == 0 || max_items == 0 {
        0
    } else if len <= max_items {
        len
    } else {
        max_items + 1
    }
}

fn extras_line_count(data: &HoverSnapshot) -> usize {
    let mut lines = 0;
    if data.net_diag_active {
        if data.net_wifi_ssid.is_some() {
            lines += 1;
        }
        if data.net_gw_rtt_ms.is_some() || data.net_dns_rtt_ms.is_some() {
            lines += 1;
        }
    }
    if data.privacy_active {
        lines += 1;
    }
    if data.smart_active {
        lines += data.smart_drives.len().min(3);
    }
    if data.health_active {
        lines += 1;
    }
    lines
}

fn active_groups(data: &HoverSnapshot) -> Vec<GroupKind> {
    let mut out = Vec::with_capacity(7);
    if data.cpu_active || !data.top_cpu_procs.is_empty() {
        out.push(GroupKind::Cpu);
    }
    if data.ram_active || !data.top_ram_procs.is_empty() {
        out.push(GroupKind::Ram);
    }
    if data.net_active || !data.top_net_procs.is_empty() {
        out.push(GroupKind::Net);
    }
    let has_gpu =
        data.gpu_active && (data.gpu_name.is_some() || data.gpu_3d_pct.is_some() || data.vram_used_mb.is_some());
    if has_gpu {
        out.push(GroupKind::Gpu);
    }
    if data.temp_acpi_active || data.temp_gpu_active || data.temp_disk_active {
        out.push(GroupKind::Temp);
    }
    if data.disk_space_active && !data.mounted_disks.is_empty() {
        out.push(GroupKind::Disks);
    }
    if extras_line_count(data) > 0 {
        out.push(GroupKind::Extras);
    }
    out
}

fn group_base_width(kind: GroupKind, data: &HoverSnapshot) -> f32 {
    match kind {
        GroupKind::Cpu => {
            if data.cpu_cores.as_ref().is_some_and(|c| c.len() > 16) {
                360.0
            } else if !data.top_cpu_procs.is_empty() {
                340.0
            } else {
                300.0
            }
        }
        GroupKind::Ram => {
            if !data.top_ram_procs.is_empty() {
                340.0
            } else {
                300.0
            }
        }
        GroupKind::Net => {
            if !data.top_net_procs.is_empty() {
                340.0
            } else {
                300.0
            }
        }
        GroupKind::Gpu => {
            if data.gpu_name.is_some() {
                340.0
            } else {
                300.0
            }
        }
        GroupKind::Temp => {
            let wide_gpu = data.temp_gpu_name.as_ref().is_some_and(|n| n.len() > 14);
            let wide_disk = data.temp_disk_label.as_ref().is_some_and(|n| n.len() > 14);
            if wide_gpu || wide_disk { 340.0 } else { 300.0 }
        }
        GroupKind::Disks => 480.0,
        GroupKind::Extras => 340.0,
    }
}

fn cpu_core_grid_dims(n: usize) -> (usize, usize) {
    let cols = if n <= 16 {
        2
    } else if n <= 24 {
        3
    } else {
        4
    };
    (cols, n.div_ceil(cols))
}

fn measure_group(kind: GroupKind, data: &HoverSnapshot, st: &LayoutStyle) -> i32 {
    let mut h = 0;
    let sparkline_block = || st.spark_h + st.spark_pad * 2 + st.line_h;
    match kind {
        GroupKind::Cpu => {
            if data.cpu_active {
                h += st.line_h;
                if data.cpu_throttled {
                    h += st.line_h;
                }
                if data.sat_top_proc.is_some() {
                    h += st.core_line_h;
                }
                if st.show_sparklines && !data.cpu_sparkline.is_empty() {
                    h += sparkline_block();
                }
                if let Some(cores) = &data.cpu_cores
                    && !cores.is_empty()
                {
                    let (_, rows) = cpu_core_grid_dims(cores.len());
                    h += rows as i32 * st.core_line_h + st.small_gap;
                }
                if !data.top_cpu_procs.is_empty() {
                    h += st.line_h;
                    h += top_procs_row_count(data.top_cpu_procs.len(), st.max_top_procs) as i32 * st.line_h;
                }
            } else if !data.top_cpu_procs.is_empty() {
                h += st.line_h;
                h += top_procs_row_count(data.top_cpu_procs.len(), st.max_top_procs) as i32 * st.line_h;
            }
        }
        GroupKind::Ram => {
            if data.ram_active {
                h += st.line_h;
                if data.ram_used_x10.is_some() && data.ram_total_x10.is_some() {
                    h += st.line_h;
                }
                if st.show_sparklines && !data.ram_sparkline.is_empty() {
                    h += sparkline_block();
                }
                if !data.top_ram_procs.is_empty() {
                    h += st.line_h;
                    h += top_procs_row_count(data.top_ram_procs.len(), st.max_top_procs) as i32 * st.line_h;
                }
            } else if !data.top_ram_procs.is_empty() {
                h += st.line_h;
                h += top_procs_row_count(data.top_ram_procs.len(), st.max_top_procs) as i32 * st.line_h;
            }
        }
        GroupKind::Net => {
            if data.net_active {
                h += st.line_h * 3;
                if st.show_sparklines && !data.net_sparkline.is_empty() {
                    h += st.spark_h + st.spark_pad;
                    if data.net_spark_min.is_some() && data.net_spark_avg.is_some() && data.net_spark_max.is_some() {
                        h += st.line_h + st.spark_pad;
                    }
                }
                if !data.top_net_procs.is_empty() {
                    h += st.line_h;
                    h += top_procs_row_count(data.top_net_procs.len(), st.max_top_procs) as i32 * st.line_h;
                }
            } else if !data.top_net_procs.is_empty() {
                h += st.line_h;
                h += top_procs_row_count(data.top_net_procs.len(), st.max_top_procs) as i32 * st.line_h;
            }
        }
        GroupKind::Gpu => {
            h += st.line_h;
            if data.gpu_3d_pct.is_some() {
                h += st.line_h;
            }
            if data.vram_used_mb.is_some() && data.vram_total_mb.is_some() {
                h += st.line_h;
            }
        }
        GroupKind::Temp => {
            h += st.line_h;
            if data.temp_acpi_active {
                h += st.line_h;
            }
            if data.temp_gpu_active {
                h += st.line_h;
            }
            if data.temp_disk_active {
                h += st.line_h;
            }
        }
        GroupKind::Disks => {
            h += st.line_h;
            h += data.mounted_disks.len() as i32 * st.line_h;
        }
        GroupKind::Extras => {
            let n = extras_line_count(data);
            if n > 0 {
                h += st.line_h * (1 + n as i32);
            }
        }
    }
    h
}

fn build_single_col_layout(data: &HoverSnapshot, kinds: &[GroupKind], st: LayoutStyle, dpi: u32) -> HoverLayout {
    let scale = dpi.max(96) as f32 / 96.0;
    let base_w = kinds.iter().map(|&k| group_base_width(k, data)).fold(300.0_f32, f32::max);
    let width = (base_w * scale) as i32;

    let mut cur_y = st.pad_y;
    let mut placed = Vec::with_capacity(kinds.len());
    for (idx, &kind) in kinds.iter().enumerate() {
        if idx > 0 {
            cur_y += st.group_gap;
        }
        let gh = measure_group(kind, data, &st);
        placed.push(PlacedGroup { kind, x: 0, y: cur_y, w: width, h: gh });
        cur_y += gh;
    }
    let min_h = (50.0 * scale) as i32;
    let height = (cur_y + st.pad_y).max(min_h);
    HoverLayout { width, height, style: st, divider_x: None, groups: placed }
}

fn build_two_col_layout(
    data: &HoverSnapshot,
    kinds: &[GroupKind],
    st: LayoutStyle,
    dpi: u32,
    max_w: i32,
) -> Option<HoverLayout> {
    if kinds.len() < 2 {
        return None;
    }
    let scale = dpi.max(96) as f32 / 96.0;
    let heights: Vec<i32> = kinds.iter().map(|&k| measure_group(k, data, &st)).collect();

    let mut best: Option<(usize, i32, i32, i32)> = None; // (split, left_w, right_w, total_h)
    for split in 1..kinds.len() {
        let left_base = kinds[..split].iter().map(|&k| group_base_width(k, data)).fold(300.0_f32, f32::max);
        let right_base = kinds[split..].iter().map(|&k| group_base_width(k, data)).fold(300.0_f32, f32::max);
        let left_w = (left_base * scale) as i32;
        let right_w = (right_base * scale) as i32;
        let total_w = left_w + st.col_gap + right_w;
        if total_w > max_w {
            continue;
        }

        let left_h: i32 = heights[..split].iter().sum::<i32>() + (split as i32 - 1) * st.group_gap;
        let right_cnt = kinds.len() - split;
        let right_h: i32 = heights[split..].iter().sum::<i32>() + (right_cnt as i32 - 1) * st.group_gap;
        let total_h = left_h.max(right_h) + st.pad_y * 2;

        if best.is_none_or(|(_, _, _, best_h)| total_h < best_h) {
            best = Some((split, left_w, right_w, total_h));
        }
    }

    let (split, left_w, right_w, total_h) = best?;
    let total_w = left_w + st.col_gap + right_w;
    let right_x = left_w + st.col_gap;
    let divider_x = left_w + st.col_gap / 2;

    let mut placed = Vec::with_capacity(kinds.len());
    let mut ly = st.pad_y;
    for (idx, (&kind, &gh)) in kinds[..split].iter().zip(&heights[..split]).enumerate() {
        if idx > 0 {
            ly += st.group_gap;
        }
        placed.push(PlacedGroup { kind, x: 0, y: ly, w: left_w, h: gh });
        ly += gh;
    }

    let mut ry = st.pad_y;
    for (idx, (&kind, &gh)) in kinds[split..].iter().zip(&heights[split..]).enumerate() {
        if idx > 0 {
            ry += st.group_gap;
        }
        placed.push(PlacedGroup { kind, x: right_x, y: ry, w: right_w, h: gh });
        ry += gh;
    }

    let min_h = (50.0 * scale) as i32;
    Some(HoverLayout {
        width: total_w,
        height: total_h.max(min_h),
        style: st,
        divider_x: Some(divider_x),
        groups: placed,
    })
}

fn clamp_layout_to_work(mut layout: HoverLayout, max_w: i32, max_h: i32) -> HoverLayout {
    if layout.width > max_w {
        let ratio = max_w as f32 / layout.width.max(1) as f32;
        if layout.divider_x.is_none() {
            for g in &mut layout.groups {
                g.w = max_w;
            }
        } else {
            let mut next_right_x = max_w;
            for g in &mut layout.groups {
                if g.x == 0 {
                    g.w = ((g.w as f32 * ratio) as i32).max(120);
                    next_right_x = g.w + layout.style.col_gap;
                }
            }
            if let Some(dx) = &mut layout.divider_x {
                *dx = next_right_x - layout.style.col_gap / 2;
            }
            for g in &mut layout.groups {
                if g.x > 0 {
                    g.x = next_right_x;
                    g.w = (max_w - next_right_x).max(120);
                }
            }
        }
        layout.width = max_w;
    }
    if layout.height > max_h {
        layout.height = max_h;
    }
    layout
}

fn compute_layout_in_work(data: &HoverSnapshot, work: RECT) -> HoverLayout {
    let dpi = data.dpi.max(96);
    let margin = ((8 * dpi as i32) + 48) / 96;
    let max_w = ((work.right - work.left) - margin * 2).max(200);
    let max_h = ((work.bottom - work.top) - margin * 2).max(140);

    let kinds = active_groups(data);
    let normal = LayoutStyle::normal(dpi);

    let p1 = build_single_col_layout(data, &kinds, normal, dpi);
    if p1.width <= max_w && p1.height <= max_h {
        return p1;
    }

    if let Some(p2) = build_two_col_layout(data, &kinds, normal, dpi, max_w)
        && p2.height <= max_h
    {
        return p2;
    }

    let compact = LayoutStyle::compact(dpi, 3, true);
    let p3 = build_single_col_layout(data, &kinds, compact, dpi);
    if p3.width <= max_w && p3.height <= max_h {
        return p3;
    }

    if let Some(p4) = build_two_col_layout(data, &kinds, compact, dpi, max_w)
        && p4.height <= max_h
    {
        return p4;
    }

    let ultra = LayoutStyle::compact(dpi, 2, false);
    if let Some(p5) = build_two_col_layout(data, &kinds, ultra, dpi, max_w)
        && p5.height <= max_h
    {
        return p5;
    }
    let p6 = build_single_col_layout(data, &kinds, ultra, dpi);
    if p6.width <= max_w && p6.height <= max_h {
        return p6;
    }

    // Scegli il candidato più compatto e applica clamp rigoroso all'area di lavoro.
    let best = build_two_col_layout(data, &kinds, ultra, dpi, max_w).unwrap_or(p6);
    clamp_layout_to_work(best, max_w, max_h)
}

#[cfg(test)]
fn calculate_dimensions(data: &HoverSnapshot) -> (i32, i32) {
    let huge = RECT { left: 0, top: 0, right: 8000, bottom: 8000 };
    let l = compute_layout_in_work(data, huge);
    (l.width, l.height)
}

fn calculate_position_in_work(
    cursor_x: i32,
    cursor_y: i32,
    width: i32,
    height: i32,
    work: RECT,
    dpi: u32,
) -> (i32, i32) {
    let margin = ((8 * dpi.max(96) as i32) + 48) / 96;
    let gap_y = ((12 * dpi.max(96) as i32) + 48) / 96;
    let drop_y = ((24 * dpi.max(96) as i32) + 48) / 96;

    let mon_mid_y = (work.top + work.bottom) / 2;
    let mut y = if cursor_y >= mon_mid_y { cursor_y - height - gap_y } else { cursor_y + drop_y };
    let mut x = cursor_x - width / 2;

    let min_x = work.left + margin;
    let max_x = (work.right - width - margin).max(min_x);
    x = x.clamp(min_x, max_x);

    let min_y = work.top + margin;
    let max_y = (work.bottom - height - margin).max(min_y);
    y = y.clamp(min_y, max_y);

    (x, y)
}

struct PaintColors {
    is_dark: bool,
    text_bright: u32,
    text_normal: u32,
    text_dim: u32,
    text_amber: u32,
    text_red: u32,
    font_title: HFONT,
    font_body: HFONT,
    font_mono: HFONT,
}

struct PaintCtx<'a> {
    dc: HDC,
    st: &'a LayoutStyle,
    c: &'a PaintColors,
    is_it: bool,
}

#[derive(Clone, Copy)]
struct SparkPalette {
    stroke: u32,
    fill: u32,
    bg: u32,
}

unsafe fn draw_top_procs_block(
    ctx: &PaintCtx<'_>,
    procs: &[(String, String)],
    header: Option<&[u16]>,
    x: i32,
    cur_y: &mut i32,
) {
    if procs.is_empty() || ctx.st.max_top_procs == 0 {
        return;
    }
    if let Some(hdr) = header {
        SelectObject(ctx.dc, ctx.c.font_body);
        SetTextColor(ctx.dc, ctx.c.text_dim);
        TextOutW(ctx.dc, x, *cur_y, hdr.as_ptr(), (hdr.len().saturating_sub(1)) as i32);
        *cur_y += ctx.st.line_h;
    }

    let item_x = if header.is_some() { x + ctx.st.proc_indent } else { x };
    let display_n = procs.len().min(ctx.st.max_top_procs);
    for (name, val) in &procs[..display_n] {
        SelectObject(ctx.dc, ctx.c.font_body);
        SetTextColor(ctx.dc, ctx.c.text_normal);
        let mut p_buf = WBuf::<128>::new();
        p_buf.push_str(name);
        p_buf.push_str(": ");
        p_buf.push_str(val);
        TextOutW(ctx.dc, item_x, *cur_y, p_buf.as_slice().as_ptr(), p_buf.as_slice().len() as i32);
        *cur_y += ctx.st.line_h;
    }
    if procs.len() > ctx.st.max_top_procs {
        SelectObject(ctx.dc, ctx.c.font_body);
        SetTextColor(ctx.dc, ctx.c.text_dim);
        let mut more_buf = WBuf::<64>::new();
        more_buf.push_str("... (+");
        more_buf.push_u32((procs.len() - ctx.st.max_top_procs) as u32);
        more_buf.push_str(if ctx.is_it { " altri)" } else { " more)" });
        TextOutW(ctx.dc, item_x, *cur_y, more_buf.as_slice().as_ptr(), more_buf.as_slice().len() as i32);
        *cur_y += ctx.st.line_h;
    }
}

unsafe fn draw_pct_sparkline_section(ctx: &PaintCtx<'_>, series: &[u8], rc: RECT, cur_y: &mut i32, pal: SparkPalette) {
    if !ctx.st.show_sparklines || series.is_empty() {
        return;
    }
    let spark_rc = RECT { left: rc.left, top: *cur_y, right: rc.right, bottom: *cur_y + ctx.st.spark_h };
    draw_sparkline(ctx.dc, &spark_rc, series, pal.stroke, pal.fill, pal.bg);
    *cur_y += ctx.st.spark_h + ctx.st.spark_pad;

    let min = series.iter().copied().min().unwrap_or(0);
    let max = series.iter().copied().max().unwrap_or(0);
    let avg = (series.iter().map(|&v| v as u32).sum::<u32>() / series.len() as u32) as u8;
    SelectObject(ctx.dc, ctx.c.font_body);
    SetTextColor(ctx.dc, ctx.c.text_dim);
    let mut s_buf = WBuf::<64>::new();
    s_buf.push_str("min: ");
    s_buf.push_u32(u32::from(min));
    s_buf.push_str("% · ");
    s_buf.push_str(if ctx.is_it { "med: " } else { "avg: " });
    s_buf.push_u32(u32::from(avg));
    s_buf.push_str("% · max: ");
    s_buf.push_u32(u32::from(max));
    s_buf.push_str("%");
    TextOutW(ctx.dc, rc.left, *cur_y, s_buf.as_slice().as_ptr(), s_buf.as_slice().len() as i32);
    *cur_y += ctx.st.line_h + ctx.st.spark_pad;
}

unsafe fn paint_hover(hwnd: HWND, hdc: HDC, state: &HoverRenderState) {
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    let data = &state.snapshot;
    let layout = &state.layout;
    let st = &layout.style;
    let is_dark = data.is_dark;
    let bg_color = if is_dark { 0x00202020 } else { 0x00F8F8F8 };
    let border_color = if is_dark { 0x003C3C3C } else { 0x00D0D0D0 };

    let bg_brush = CreateSolidBrush(bg_color);
    FillRect(mem_dc, &rc, bg_brush);
    DeleteObject(bg_brush);

    let border_brush = CreateSolidBrush(border_color);
    FrameRect(mem_dc, &rc, border_brush);
    DeleteObject(border_brush);

    if let Some(div_x) = layout.divider_x {
        let div_pen = CreatePen(PS_SOLID, 1, border_color);
        let old_pen = SelectObject(mem_dc, div_pen);
        MoveToEx(mem_dc, div_x, st.pad_y, null_mut());
        LineTo(mem_dc, div_x, (h - st.pad_y).max(st.pad_y));
        SelectObject(mem_dc, old_pen);
        DeleteObject(div_pen);
    }

    SetBkMode(mem_dc, TRANSPARENT as i32);

    let dpi = data.dpi.max(96);
    let (font_title, font_body, font_mono) = HOVER_FONTS.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return (null_mut(), null_mut(), null_mut());
        };
        if opt.as_ref().is_none_or(|f| f.dpi != dpi) {
            *opt = Some(HoverFonts::new(dpi));
        }
        match opt.as_ref() {
            Some(f) => (f.title, f.body, f.mono),
            None => (null_mut(), null_mut(), null_mut()),
        }
    });

    let colors = PaintColors {
        is_dark,
        text_bright: if is_dark { 0x00FFFFFF } else { 0x001A1A1A },
        text_normal: if is_dark { 0x00D0D0D0 } else { 0x00333333 },
        text_dim: if is_dark { 0x00909090 } else { 0x00777777 },
        text_amber: 0x0000B9FF,
        text_red: 0x003333FF,
        font_title,
        font_body,
        font_mono,
    };

    let ctx = PaintCtx { dc: mem_dc, st, c: &colors, is_it: data.is_it };
    for g in &layout.groups {
        let saved = SaveDC(mem_dc);
        let right_clip = (g.x + g.w - st.pad_x).min(w - 2).max(g.x + 2);
        let bottom_clip = (g.y + g.h).min(h - st.pad_y).max(g.y);
        IntersectClipRect(mem_dc, g.x + st.pad_x, g.y, right_clip, bottom_clip);
        paint_group(&ctx, g, data);
        RestoreDC(mem_dc, saved);
    }

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);

    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
}

unsafe fn paint_group(ctx: &PaintCtx<'_>, g: &PlacedGroup, data: &HoverSnapshot) {
    let mem_dc = ctx.dc;
    let st = ctx.st;
    let c = ctx.c;
    let pad_x = g.x + st.pad_x;
    let sub_pad = pad_x + st.sub_indent;
    let spark_right = g.x + g.w - st.pad_x;
    let mut cur_y = g.y;

    match g.kind {
        GroupKind::Cpu => {
            if data.cpu_active {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let mut buf = WBuf::<64>::new();
                buf.push_str("CPU ");
                if let Some(util) = data.cpu_utility {
                    buf.push_u32(u32::from(util));
                    buf.push_str("% (utilità)");
                } else if let Some(p) = data.cpu_percent {
                    buf.push_u32(u32::from(p));
                    buf.push(b'%' as u16);
                } else {
                    buf.push_str("—");
                }
                TextOutW(mem_dc, pad_x, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);

                let mut sz: SIZE = zeroed();
                GetTextExtentPoint32W(mem_dc, buf.as_slice().as_ptr(), buf.as_slice().len() as i32, &mut sz);
                let sat_x = pad_x + sz.cx;
                match data.sat_state {
                    SatState::Normal => {}
                    SatState::Full => {
                        SetTextColor(mem_dc, c.text_red);
                        let full_str = if data.is_it { wide!(" · piena") } else { wide!(" · full") };
                        TextOutW(mem_dc, sat_x, cur_y, full_str.as_ptr(), (full_str.len().saturating_sub(1)) as i32);
                    }
                    SatState::Saturated(k) => {
                        SetTextColor(mem_dc, c.text_amber);
                        let mut sat_buf = WBuf::<32>::new();
                        sat_buf.push_str(" · ");
                        sat_buf.push_u32(u32::from(k));
                        sat_buf.push_str(if k == 1 {
                            if data.is_it { " saturo" } else { " saturated" }
                        } else if data.is_it {
                            " saturi"
                        } else {
                            " saturated"
                        });
                        TextOutW(mem_dc, sat_x, cur_y, sat_buf.as_slice().as_ptr(), sat_buf.as_slice().len() as i32);
                    }
                }
                cur_y += st.line_h;

                draw_pct_sparkline_section(
                    ctx,
                    &data.cpu_sparkline,
                    RECT { left: sub_pad, top: 0, right: spark_right, bottom: 0 },
                    &mut cur_y,
                    SparkPalette {
                        stroke: if c.is_dark { 0x00FFCD60 } else { 0x00D47800 },
                        fill: if c.is_dark { 0x004B3214 } else { 0x00F5E1D0 },
                        bg: if c.is_dark { 0x00181818 } else { 0x00EFEFEF },
                    },
                );

                if let Some((name, core100)) = &data.sat_top_proc {
                    SelectObject(mem_dc, c.font_body);
                    SetTextColor(mem_dc, c.text_amber);
                    let mut top_buf = WBuf::<64>::new();
                    top_buf.push_str("▲ ");
                    top_buf.push_str(name);
                    top_buf.push_str(": ");
                    top_buf.push_u32(core100 / 100);
                    top_buf.push(if data.is_it { b',' as u16 } else { b'.' as u16 });
                    top_buf.push_u32((core100 % 100) / 10);
                    top_buf.push_str(if data.is_it { " core" } else { " cores" });
                    TextOutW(mem_dc, sub_pad, cur_y, top_buf.as_slice().as_ptr(), top_buf.as_slice().len() as i32);
                    cur_y += st.core_line_h;
                }

                if let Some(cores) = &data.cpu_cores
                    && !cores.is_empty()
                {
                    SelectObject(mem_dc, c.font_mono);
                    let (cols, rows) = cpu_core_grid_dims(cores.len());
                    let avail_w = (g.w - st.pad_x * 2).max(1);
                    let col_w = avail_w / cols as i32;
                    for col in 0..cols {
                        for row in 0..rows {
                            let idx = col * rows + row;
                            if idx < cores.len() {
                                let pct = cores[idx];
                                let cell_x = pad_x + col as i32 * col_w;
                                let cell_y = cur_y + row as i32 * st.core_line_h;
                                SetTextColor(
                                    mem_dc,
                                    if pct >= 90 {
                                        c.text_amber
                                    } else if pct >= 50 {
                                        c.text_normal
                                    } else {
                                        c.text_dim
                                    },
                                );
                                let mut core_buf = WBuf::<16>::new();
                                core_buf.push(b'C' as u16);
                                if idx < 10 {
                                    core_buf.push(b'0' as u16);
                                }
                                core_buf.push_u32(idx as u32);
                                core_buf.push_str(": ");
                                if pct < 10 {
                                    core_buf.push(b' ' as u16);
                                }
                                core_buf.push_u32(u32::from(pct));
                                core_buf.push(b'%' as u16);
                                TextOutW(
                                    mem_dc,
                                    cell_x,
                                    cell_y,
                                    core_buf.as_slice().as_ptr(),
                                    core_buf.as_slice().len() as i32,
                                );
                            }
                        }
                    }
                    cur_y += rows as i32 * st.core_line_h + st.small_gap;
                }

                if data.cpu_throttled {
                    SelectObject(mem_dc, c.font_body);
                    SetTextColor(mem_dc, c.text_amber);
                    let mut th_buf = WBuf::<64>::new();
                    th_buf.push_str(if data.is_it { "⚠️ Throttling attivo" } else { "⚠️ Throttling active" });
                    if let Some(mhz) = data.cpu_mhz {
                        th_buf.push_str(" (");
                        th_buf.push_u32(mhz);
                        th_buf.push_str(" MHz)");
                    }
                    TextOutW(mem_dc, sub_pad, cur_y, th_buf.as_slice().as_ptr(), th_buf.as_slice().len() as i32);
                    cur_y += st.line_h;
                }

                draw_top_procs_block(ctx, &data.top_cpu_procs, Some(wide!("Top CPU:")), sub_pad, &mut cur_y);
            } else {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let top_title = wide!("Top CPU");
                TextOutW(mem_dc, pad_x, cur_y, top_title.as_ptr(), (top_title.len().saturating_sub(1)) as i32);
                cur_y += st.line_h;
                draw_top_procs_block(ctx, &data.top_cpu_procs, None, sub_pad, &mut cur_y);
            }
        }
        GroupKind::Ram => {
            if data.ram_active {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let mut ram_buf = WBuf::<64>::new();
                ram_buf.push_str("RAM ");
                if let Some(p) = data.ram_percent {
                    ram_buf.push_u32(u32::from(p));
                    buf_push_percent(&mut ram_buf);
                } else {
                    ram_buf.push_str("—");
                }
                TextOutW(mem_dc, pad_x, cur_y, ram_buf.as_slice().as_ptr(), ram_buf.as_slice().len() as i32);
                cur_y += st.line_h;

                if let (Some(used), Some(total)) = (data.ram_used_x10, data.ram_total_x10) {
                    SelectObject(mem_dc, c.font_body);
                    SetTextColor(mem_dc, c.text_normal);
                    let mut mem_buf = WBuf::<64>::new();
                    mem_buf.push_str(if data.is_it { "Memoria: " } else { "Memory: " });
                    push_gib_x10(&mut mem_buf, used, data.is_it);
                    mem_buf.push_str(" / ");
                    push_gib_x10(&mut mem_buf, total, data.is_it);
                    mem_buf.push_str(" GB");
                    TextOutW(mem_dc, sub_pad, cur_y, mem_buf.as_slice().as_ptr(), mem_buf.as_slice().len() as i32);
                    cur_y += st.line_h;
                }

                draw_pct_sparkline_section(
                    ctx,
                    &data.ram_sparkline,
                    RECT { left: sub_pad, top: 0, right: spark_right, bottom: 0 },
                    &mut cur_y,
                    SparkPalette {
                        stroke: if c.is_dark { 0x00DC64B4 } else { 0x00B43C8C },
                        fill: if c.is_dark { 0x0037192D } else { 0x00FFE6F5 },
                        bg: if c.is_dark { 0x00181818 } else { 0x00EEEEEE },
                    },
                );

                draw_top_procs_block(ctx, &data.top_ram_procs, Some(wide!("Top RAM:")), sub_pad, &mut cur_y);
            } else {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let top_title = wide!("Top RAM");
                TextOutW(mem_dc, pad_x, cur_y, top_title.as_ptr(), (top_title.len().saturating_sub(1)) as i32);
                cur_y += st.line_h;
                draw_top_procs_block(ctx, &data.top_ram_procs, None, sub_pad, &mut cur_y);
            }
        }
        GroupKind::Net => {
            if data.net_active {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let mut net_buf = WBuf::<64>::new();
                net_buf.push_str(if data.is_it { "Rete" } else { "Network" });
                if let Some(lbl) = &data.net_label {
                    net_buf.push_str(" (");
                    net_buf.push_str(lbl);
                    net_buf.push(b')' as u16);
                }
                TextOutW(mem_dc, pad_x, cur_y, net_buf.as_slice().as_ptr(), net_buf.as_slice().len() as i32);
                cur_y += st.line_h;

                SelectObject(mem_dc, c.font_body);
                SetTextColor(mem_dc, c.text_normal);
                let mut down_buf = WBuf::<64>::new();
                down_buf.push_str("\u{2193} Download: ");
                down_buf.push_str(data.net_down.as_deref().unwrap_or("—"));
                TextOutW(mem_dc, sub_pad, cur_y, down_buf.as_slice().as_ptr(), down_buf.as_slice().len() as i32);
                cur_y += st.line_h;

                let mut up_buf = WBuf::<64>::new();
                up_buf.push_str("\u{2191} Upload:   ");
                up_buf.push_str(data.net_up.as_deref().unwrap_or("—"));
                TextOutW(mem_dc, sub_pad, cur_y, up_buf.as_slice().as_ptr(), up_buf.as_slice().len() as i32);
                cur_y += st.line_h;

                if st.show_sparklines && !data.net_sparkline.is_empty() {
                    let spark_rc = RECT { left: sub_pad, top: cur_y, right: spark_right, bottom: cur_y + st.spark_h };
                    draw_sparkline(
                        mem_dc,
                        &spark_rc,
                        &data.net_sparkline,
                        if c.is_dark { 0x0028A0F0 } else { 0x001478D2 },
                        if c.is_dark { 0x000A283C } else { 0x00DCF0FF },
                        if c.is_dark { 0x00181818 } else { 0x00EEEEEE },
                    );
                    cur_y += st.spark_h + st.spark_pad;

                    if let (Some(min_s), Some(avg_s), Some(max_s)) =
                        (&data.net_spark_min, &data.net_spark_avg, &data.net_spark_max)
                    {
                        SelectObject(mem_dc, c.font_body);
                        SetTextColor(mem_dc, c.text_dim);
                        let mut s_buf = WBuf::<128>::new();
                        s_buf.push_str("min: ");
                        s_buf.push_str(min_s);
                        s_buf.push_str(" · ");
                        s_buf.push_str(if data.is_it { "med: " } else { "avg: " });
                        s_buf.push_str(avg_s);
                        s_buf.push_str(" · max: ");
                        s_buf.push_str(max_s);
                        TextOutW(mem_dc, sub_pad, cur_y, s_buf.as_slice().as_ptr(), s_buf.as_slice().len() as i32);
                        cur_y += st.line_h + st.spark_pad;
                    }
                }

                draw_top_procs_block(ctx, &data.top_net_procs, Some(wide!("Top I/O Rete:")), sub_pad, &mut cur_y);
            } else {
                SelectObject(mem_dc, c.font_title);
                SetTextColor(mem_dc, c.text_bright);
                let top_title = if data.is_it { wide!("Top I/O Rete") } else { wide!("Top Net I/O") };
                TextOutW(mem_dc, pad_x, cur_y, top_title.as_ptr(), (top_title.len().saturating_sub(1)) as i32);
                cur_y += st.line_h;
                draw_top_procs_block(ctx, &data.top_net_procs, None, sub_pad, &mut cur_y);
            }
        }
        GroupKind::Gpu => {
            SelectObject(mem_dc, c.font_title);
            SetTextColor(mem_dc, c.text_bright);
            let mut gpu_buf = WBuf::<128>::new();
            gpu_buf.push_str("GPU");
            if let Some(name) = &data.gpu_name {
                gpu_buf.push_str(" (");
                gpu_buf.push_str(truncate_utf8(name, 24));
                gpu_buf.push(b')' as u16);
            }
            TextOutW(mem_dc, pad_x, cur_y, gpu_buf.as_slice().as_ptr(), gpu_buf.as_slice().len() as i32);
            cur_y += st.line_h;

            SelectObject(mem_dc, c.font_body);
            SetTextColor(mem_dc, c.text_normal);
            if let Some(pct) = data.gpu_3d_pct {
                let mut load_buf = WBuf::<64>::new();
                load_buf.push_str("3D Engine: ");
                load_buf.push_u32(u32::from(pct));
                buf_push_percent(&mut load_buf);
                TextOutW(mem_dc, sub_pad, cur_y, load_buf.as_slice().as_ptr(), load_buf.as_slice().len() as i32);
                cur_y += st.line_h;
            }
            if let (Some(used), Some(total)) = (data.vram_used_mb, data.vram_total_mb) {
                let mut vram_buf = WBuf::<64>::new();
                vram_buf.push_str("VRAM: ");
                let used_x10 = ((used * 10) / 1024) as u32;
                let total_x10 = ((total * 10) / 1024) as u32;
                push_gib_x10(&mut vram_buf, used_x10, data.is_it);
                vram_buf.push_str(" / ");
                push_gib_x10(&mut vram_buf, total_x10, data.is_it);
                vram_buf.push_str(" GB");
                if let Some(div) = (used * 100).checked_div(total) {
                    vram_buf.push_str(" (");
                    vram_buf.push_u32(div as u32);
                    vram_buf.push_str("%)");
                }
                TextOutW(mem_dc, sub_pad, cur_y, vram_buf.as_slice().as_ptr(), vram_buf.as_slice().len() as i32);
            }
        }
        GroupKind::Temp => {
            SelectObject(mem_dc, c.font_title);
            SetTextColor(mem_dc, c.text_bright);
            let temp_title = if data.is_it { wide!("Temperature") } else { wide!("Temperatures") };
            TextOutW(mem_dc, pad_x, cur_y, temp_title.as_ptr(), (temp_title.len().saturating_sub(1)) as i32);
            cur_y += st.line_h;

            SelectObject(mem_dc, c.font_body);
            SetTextColor(mem_dc, c.text_normal);
            if data.temp_acpi_active {
                let mut temp_buf = WBuf::<64>::new();
                temp_buf.push_str("CPU: ");
                if let Some(t) = data.temp_acpi_c {
                    temp_buf.push_u32(t.max(0) as u32);
                    temp_buf.push(0x00B0);
                    if data.temp_acpi_fixed {
                        temp_buf.push_str(if data.is_it { " (fisso)" } else { " (fixed)" });
                    }
                } else {
                    temp_buf.push_str("—");
                }
                TextOutW(mem_dc, sub_pad, cur_y, temp_buf.as_slice().as_ptr(), temp_buf.as_slice().len() as i32);
                cur_y += st.line_h;
            }
            if data.temp_gpu_active {
                let mut temp_buf = WBuf::<128>::new();
                temp_buf.push_str("GPU: ");
                if let Some(t) = data.temp_gpu_c {
                    temp_buf.push_u32(t.max(0) as u32);
                    temp_buf.push(0x00B0);
                } else {
                    temp_buf.push_str("—");
                }
                if let Some(name) = &data.temp_gpu_name {
                    temp_buf.push_str(" (");
                    temp_buf.push_str(truncate_utf8(name, 28));
                    temp_buf.push(b')' as u16);
                }
                TextOutW(mem_dc, sub_pad, cur_y, temp_buf.as_slice().as_ptr(), temp_buf.as_slice().len() as i32);
                cur_y += st.line_h;
            }
            if data.temp_disk_active {
                let mut temp_buf = WBuf::<128>::new();
                let lbl = data.temp_disk_label.as_deref().unwrap_or(if data.is_it { "Disco" } else { "Disk" });
                temp_buf.push_str(truncate_utf8(lbl, 26));
                temp_buf.push_str(": ");
                if let Some(t) = data.temp_disk_c {
                    temp_buf.push_u32(t.max(0) as u32);
                    temp_buf.push(0x00B0);
                } else {
                    temp_buf.push_str("—");
                }
                TextOutW(mem_dc, sub_pad, cur_y, temp_buf.as_slice().as_ptr(), temp_buf.as_slice().len() as i32);
            }
        }
        GroupKind::Disks => {
            SelectObject(mem_dc, c.font_title);
            SetTextColor(mem_dc, c.text_bright);
            let disk_title = if data.is_it { wide!("Dischi") } else { wide!("Drives") };
            TextOutW(mem_dc, pad_x, cur_y, disk_title.as_ptr(), (disk_title.len().saturating_sub(1)) as i32);
            cur_y += st.line_h;

            SelectObject(mem_dc, c.font_body);
            for disk in &data.mounted_disks {
                let used = nextm_metrics::disk::format_disk_size(disk.used_bytes(), data.is_it);
                let free = nextm_metrics::disk::format_disk_size(disk.free_bytes, data.is_it);
                let pct = disk.used_percent();
                SetTextColor(mem_dc, if pct >= 90 { c.text_amber } else { c.text_normal });

                let mut d_buf = WBuf::<256>::new();
                d_buf.push(disk.letter as u16);
                d_buf.push_str(": ");
                d_buf.push_str(&used);
                d_buf.push_str(if data.is_it { " occupati · " } else { " used · " });
                d_buf.push_str(&free);
                d_buf.push_str(if data.is_it { " liberi (" } else { " free (" });
                d_buf.push_u32(u32::from(pct));
                d_buf.push_str("%) [↓ ");
                d_buf.push_str(&nextm_metrics::disk::format_disk_speed(disk.read_bps));
                d_buf.push_str(" ↑ ");
                d_buf.push_str(&nextm_metrics::disk::format_disk_speed(disk.write_bps));
                d_buf.push(b']' as u16);

                TextOutW(mem_dc, sub_pad, cur_y, d_buf.as_slice().as_ptr(), d_buf.as_slice().len() as i32);
                cur_y += st.line_h;
            }
        }
        GroupKind::Extras => {
            SelectObject(mem_dc, c.font_title);
            SetTextColor(mem_dc, c.text_bright);
            let title = if data.is_it { wide!("Monitoraggio extra") } else { wide!("Extra monitoring") };
            TextOutW(mem_dc, pad_x, cur_y, title.as_ptr(), (title.len().saturating_sub(1)) as i32);
            cur_y += st.line_h;

            SelectObject(mem_dc, c.font_body);
            if data.net_diag_active {
                if let Some(ssid) = &data.net_wifi_ssid {
                    SetTextColor(mem_dc, c.text_normal);
                    let mut buf = WBuf::<160>::new();
                    buf.push_str("Wi-Fi: ");
                    buf.push_str(truncate_utf8(ssid, 24));
                    if let Some(sig) = data.net_wifi_signal {
                        buf.push_str(" (");
                        buf.push_u32(sig);
                        buf.push_str("%)");
                    }
                    TextOutW(mem_dc, sub_pad, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);
                    cur_y += st.line_h;
                }
                if data.net_gw_rtt_ms.is_some() || data.net_dns_rtt_ms.is_some() {
                    SetTextColor(mem_dc, c.text_normal);
                    let mut buf = WBuf::<160>::new();
                    buf.push_str("Ping: GW ");
                    match data.net_gw_rtt_ms {
                        Some(ms) => {
                            buf.push_u32(ms);
                            buf.push_str(" ms");
                        }
                        None => buf.push_str("—"),
                    }
                    buf.push_str(" · 1.1.1.1 ");
                    match data.net_dns_rtt_ms {
                        Some(ms) => {
                            buf.push_u32(ms);
                            buf.push_str(" ms");
                        }
                        None => buf.push_str("—"),
                    }
                    TextOutW(mem_dc, sub_pad, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);
                    cur_y += st.line_h;
                }
            }
            if data.privacy_active {
                let any_active = !data.mic_apps.is_empty() || !data.cam_apps.is_empty();
                SetTextColor(mem_dc, if any_active { c.text_amber } else { c.text_dim });
                let mut buf = WBuf::<192>::new();
                if !any_active {
                    buf.push_str(if data.is_it { "Mic / Webcam: idle" } else { "Mic / Camera: idle" });
                } else {
                    if !data.mic_apps.is_empty() {
                        buf.push_str("Mic: ");
                        buf.push_str(truncate_utf8(&data.mic_apps[0], 18));
                    }
                    if !data.cam_apps.is_empty() {
                        if !data.mic_apps.is_empty() {
                            buf.push_str(" · ");
                        }
                        buf.push_str("Cam: ");
                        buf.push_str(truncate_utf8(&data.cam_apps[0], 18));
                    }
                }
                TextOutW(mem_dc, sub_pad, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);
                cur_y += st.line_h;
            }
            if data.smart_active {
                for &(idx, life, temp) in data.smart_drives.iter().take(3) {
                    let warn = life < 20 || temp >= 70;
                    SetTextColor(mem_dc, if warn { c.text_amber } else { c.text_normal });
                    let mut buf = WBuf::<128>::new();
                    buf.push_str("NVMe");
                    buf.push_u32(idx);
                    buf.push_str(": ");
                    buf.push_u32(u32::from(life));
                    buf.push_str(if data.is_it { "% vita · " } else { "% life · " });
                    if temp < 0 {
                        buf.push(b'-' as u16);
                        buf.push_u32(temp.unsigned_abs());
                    } else {
                        buf.push_u32(temp as u32);
                    }
                    buf.push_str("°C");
                    TextOutW(mem_dc, sub_pad, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);
                    cur_y += st.line_h;
                }
            }
            if data.health_active {
                let any_warn = data.health_hung > 0 || data.health_leaks > 0 || data.health_orphans > 0;
                SetTextColor(mem_dc, if any_warn { c.text_amber } else { c.text_dim });
                let mut buf = WBuf::<160>::new();
                buf.push_str(if data.is_it { "Salute: " } else { "Health: " });
                buf.push_u32(data.health_hung as u32);
                buf.push_str(if data.is_it { " blocc. · " } else { " hung · " });
                buf.push_u32(data.health_leaks as u32);
                buf.push_str(" leak · ");
                buf.push_u32(data.health_orphans as u32);
                buf.push_str(if data.is_it { " orf." } else { " orph." });
                TextOutW(mem_dc, sub_pad, cur_y, buf.as_slice().as_ptr(), buf.as_slice().len() as i32);
            }
        }
    }
}

fn truncate_utf8(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        return s;
    }
    let mut end = max_len;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

unsafe fn draw_sparkline(hdc: HDC, rc: &RECT, data: &[u8], stroke_color: u32, fill_color: u32, bg_color: u32) {
    if rc.bottom <= rc.top || rc.right <= rc.left || data.is_empty() {
        return;
    }
    let bg_brush = CreateSolidBrush(bg_color);
    FillRect(hdc, rc, bg_brush);
    DeleteObject(bg_brush);

    let mid_y = rc.top + (rc.bottom - rc.top) / 2;
    let grid_pen = CreatePen(PS_DOT, 1, if bg_color < 0x00808080 { 0x002A2A2A } else { 0x00D0D0D0 });
    let old_pen = SelectObject(hdc, grid_pen);
    MoveToEx(hdc, rc.left, mid_y, null_mut());
    LineTo(hdc, rc.right, mid_y);
    SelectObject(hdc, old_pen);
    DeleteObject(grid_pen);

    let border_brush = CreateSolidBrush(if bg_color < 0x00808080 { 0x00333333 } else { 0x00CCCCCC });
    FrameRect(hdc, rc, border_brush);
    DeleteObject(border_brush);

    let w = (rc.right - rc.left).max(1) as f32;
    let h = (rc.bottom - rc.top - 2).max(1) as f32;
    let n = data.len();
    let step = if n > 1 { w / (n - 1) as f32 } else { w };

    let count = n.min(60);
    let mut pts = [POINT { x: 0, y: 0 }; 64];

    for (i, &val) in data.iter().take(count).enumerate() {
        let x = rc.left + (i as f32 * step) as i32;
        let clamped = (val as f32).clamp(0.0, 100.0);
        let y = (rc.bottom - 1) - ((clamped / 100.0) * h) as i32;
        pts[i] = POINT { x, y: y.clamp(rc.top + 1, rc.bottom - 1) };
    }

    if count >= 2 {
        let mut poly = [POINT { x: 0, y: 0 }; 66];
        poly[0] = POINT { x: pts[0].x, y: rc.bottom - 1 };
        poly[1..=count].copy_from_slice(&pts[..count]);
        poly[count + 1] = POINT { x: pts[count - 1].x, y: rc.bottom - 1 };

        let fill_brush = CreateSolidBrush(fill_color);
        let null_pen = GetStockObject(NULL_PEN);
        let old_brush = SelectObject(hdc, fill_brush);
        let old_pen = SelectObject(hdc, null_pen);
        Polygon(hdc, poly.as_ptr(), (count + 2) as i32);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(fill_brush);
    }

    let pen = CreatePen(PS_SOLID, 1, stroke_color);
    let old_pen = SelectObject(hdc, pen);
    Polyline(hdc, pts.as_ptr(), count as i32);
    SelectObject(hdc, old_pen);
    DeleteObject(pen);
}

fn buf_push_percent(buf: &mut WBuf<64>) {
    buf.push(b'%' as u16);
}

fn push_gib_x10(buf: &mut WBuf<64>, val: u32, is_it: bool) {
    buf.push_u32(val / 10);
    buf.push(if is_it { b',' as u16 } else { b'.' as u16 });
    buf.push_u32(val % 10);
}

unsafe fn create_gdi_font(dpi: u32, pt_size: i32, weight: i32, monospace: bool) -> HFONT {
    let font_name = if monospace { wide!("Consolas") } else { wide!("Segoe UI") };
    let height = -((pt_size * dpi as i32) / 72);
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1, // DEFAULT_CHARSET
        0,
        0,
        5, // CLEARTYPE_QUALITY
        0,
        font_name.as_ptr(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nextm_metrics::disk::MountedDisk;

    fn full_featured_snapshot(dpi: u32) -> HoverSnapshot {
        HoverSnapshot {
            dpi,
            cpu_active: true,
            cpu_percent: Some(42),
            cpu_cores: Some(vec![10; 24]),
            cpu_sparkline: vec![10, 20, 30, 40],
            cpu_throttled: true,
            cpu_mhz: Some(2400),
            ram_active: true,
            ram_percent: Some(55),
            ram_used_x10: Some(160),
            ram_total_x10: Some(320),
            ram_sparkline: vec![50, 52, 55],
            net_active: true,
            net_label: Some("Ethernet".into()),
            net_down: Some("10 MB/s".into()),
            net_up: Some("1 MB/s".into()),
            net_sparkline: vec![20, 60, 40],
            net_spark_min: Some("0 B/s".into()),
            net_spark_avg: Some("5 MB/s".into()),
            net_spark_max: Some("10 MB/s".into()),
            gpu_active: true,
            gpu_name: Some("RTX GPU".into()),
            gpu_3d_pct: Some(30),
            vram_used_mb: Some(2048),
            vram_total_mb: Some(8192),
            temp_acpi_active: true,
            temp_gpu_active: true,
            temp_disk_active: true,
            disk_space_active: true,
            mounted_disks: vec![
                MountedDisk::new('C', 500_000_000_000, 100_000_000_000),
                MountedDisk::new('D', 1_000_000_000_000, 400_000_000_000),
            ],
            top_cpu_procs: (1..=5).map(|i| (format!("proc{i}.exe"), "10%".into())).collect(),
            top_ram_procs: (1..=5).map(|i| (format!("ram{i}.exe"), "1.0 GB".into())).collect(),
            top_net_procs: (1..=5).map(|i| (format!("net{i}.exe"), "500 KB/s".into())).collect(),
            ..HoverSnapshot::default()
        }
    }

    #[test]
    fn calculate_dimensions_includes_mounted_disks() {
        let mut snapshot = HoverSnapshot::default();
        let (w_no_disks, h_no_disks) = calculate_dimensions(&snapshot);

        snapshot.mounted_disks =
            vec![MountedDisk::new('C', 1_000_000_000, 200_000_000), MountedDisk::new('D', 2_000_000_000, 500_000_000)];
        let (w_with_disks, h_with_disks) = calculate_dimensions(&snapshot);

        assert!(w_with_disks >= w_no_disks);
        assert!(h_with_disks > h_no_disks);

        snapshot.disk_space_active = false;
        let (w_disabled, h_disabled) = calculate_dimensions(&snapshot);
        assert_eq!(w_disabled, w_no_disks);
        assert_eq!(h_disabled, h_no_disks);
    }

    #[test]
    fn calculate_dimensions_includes_top_cpu_and_ram_procs() {
        let mut snapshot = HoverSnapshot::default();
        let (w_base, h_base) = calculate_dimensions(&snapshot);

        snapshot.top_cpu_procs =
            vec![("chrome.exe (5)".into(), "15,2%".into()), ("rust-analyzer.exe".into(), "8,4%".into())];
        let (w_cpu, h_cpu) = calculate_dimensions(&snapshot);
        assert!(w_cpu >= w_base);
        assert!(h_cpu > h_base);

        snapshot.top_ram_procs =
            vec![("chrome.exe (5)".into(), "2,4 GB".into()), ("rust-analyzer.exe".into(), "1,2 GB".into())];
        let (_w_both, h_both) = calculate_dimensions(&snapshot);
        assert!(h_both > h_cpu);
    }

    #[test]
    fn layout_scales_cleanly_between_monitor_dpis_and_never_overflows_work_area() {
        // Simula monitor 4K/QHD @ 192 DPI e monitor HD @ 96 DPI: nessuno deve mai sforare `work`.
        let small_96 = RECT { left: -1366, top: 0, right: 0, bottom: 728 };
        let snap_96 = full_featured_snapshot(96);
        let l96 = compute_layout_in_work(&snap_96, small_96);
        assert!(l96.width <= 1366 - 16);
        assert!(l96.height <= 728 - 16);
        assert!(l96.divider_x.is_some()); // passa a 2 colonne anziché sforare!

        let (px, py) = calculate_position_in_work(-100, 740, l96.width, l96.height, small_96, 96);
        assert!(px >= small_96.left);
        assert!(px + l96.width <= small_96.right);
        assert!(py >= small_96.top);
        assert!(py + l96.height <= small_96.bottom);

        // Laptop 1920x1080 @ 150% (144 DPI): work area tipica ~ 1920x1008
        let laptop_144 = RECT { left: 0, top: 0, right: 1920, bottom: 1008 };
        let snap_144 = full_featured_snapshot(144);
        let l144 = compute_layout_in_work(&snap_144, laptop_144);
        assert!(l144.width <= 1920 - 24);
        assert!(l144.height <= 1008 - 24);

        // Anche su un display minuscolo 800x560 a 192 DPI non deve mai panicare né sforare
        let tiny_192 = RECT { left: 0, top: 0, right: 800, bottom: 560 };
        let snap_192 = full_featured_snapshot(192);
        let ltiny = compute_layout_in_work(&snap_192, tiny_192);
        assert!(ltiny.width <= 800 - 32);
        assert!(ltiny.height <= 560 - 32);
    }

    #[test]
    fn extras_group_respects_toggles_and_fits_work_area() {
        let base = HoverSnapshot::default();
        assert_eq!(extras_line_count(&base), 0);
        assert!(!active_groups(&base).contains(&GroupKind::Extras));

        let mut with_extras = full_featured_snapshot(144);
        with_extras.net_diag_active = true;
        with_extras.net_wifi_ssid = Some("OfficeWiFi".into());
        with_extras.net_wifi_signal = Some(82);
        with_extras.net_gw_rtt_ms = Some(2);
        with_extras.net_dns_rtt_ms = Some(14);
        with_extras.privacy_active = true;
        with_extras.mic_apps = vec!["Zoom.exe".into()];
        with_extras.smart_active = true;
        with_extras.smart_drives = vec![(0, 96, 41)];
        with_extras.health_active = true;
        with_extras.health_leaks = 1;
        assert_eq!(extras_line_count(&with_extras), 5);
        assert!(active_groups(&with_extras).contains(&GroupKind::Extras));

        let laptop = RECT { left: 0, top: 0, right: 1920, bottom: 1008 };
        let layout = compute_layout_in_work(&with_extras, laptop);
        assert!(layout.width <= 1920 - 24);
        assert!(layout.height <= 1008 - 24);
    }
}
