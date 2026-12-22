//! Power-tools leggeri di sistema e rete:
//! - Modalità **Tieni Sveglio (Caffeine)** via `SetThreadExecutionState`
//! - **Flush DNS** via `dnsapi.dll` caricata dinamicamente
//! - **Lettura IP locale** IPv4 attivo via `iphlpapi.dll` dinamica
//! - **Apertura Terminale** (`wt.exe` / `powershell.exe` / `cmd.exe`)

use core::ptr::null_mut;
use std::sync::Mutex;

use nextm_metrics::sys::dll::Library;
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

/// Modalità della funzione Tieni Sveglio (Caffeine).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaffeineMode {
    Off,
    Min30,
    Hour1,
    Hour2,
    Always,
    Custom(u32),
}

impl CaffeineMode {
    pub fn duration_ms(self) -> Option<u64> {
        match self {
            Self::Off | Self::Always => None,
            Self::Min30 => Some(30 * 60 * 1000),
            Self::Hour1 => Some(60 * 60 * 1000),
            Self::Hour2 => Some(120 * 60 * 1000),
            Self::Custom(mins) => (mins > 0).then(|| u64::from(mins) * 60 * 1000),
        }
    }

    pub fn label(self, is_it: bool) -> &'static str {
        match (self, is_it) {
            (Self::Off, true) => "Spento",
            (Self::Off, false) => "Off",
            (Self::Min30, _) => "30 min",
            (Self::Hour1, true) => "1 ora",
            (Self::Hour1, false) => "1 hour",
            (Self::Hour2, true) => "2 ore",
            (Self::Hour2, false) => "2 hours",
            (Self::Always, true) => "Sempre attivo",
            (Self::Always, false) => "Always on",
            (Self::Custom(_), true) => "Personalizzato",
            (Self::Custom(_), false) => "Custom",
        }
    }
}

/// Attiva Tieni Sveglio per una durata esatta in minuti (`0` = sempre attivo finché non si ferma).
pub fn set_caffeine_minutes(minutes: u32) {
    if minutes == 0 {
        set_caffeine(CaffeineMode::Always);
    } else {
        set_caffeine(CaffeineMode::Custom(minutes));
    }
}

struct CaffeineState {
    mode: CaffeineMode,
    expires_at_ms: Option<u64>,
}

static CAFFEINE: Mutex<CaffeineState> = Mutex::new(CaffeineState { mode: CaffeineMode::Off, expires_at_ms: None });

/// Imposta la modalità Tieni Sveglio (`SetThreadExecutionState`).
pub fn set_caffeine(mode: CaffeineMode) {
    let now = unsafe { GetTickCount64() };
    let expires = mode.duration_ms().map(|d| now.saturating_add(d));
    if let Ok(mut st) = CAFFEINE.lock() {
        st.mode = mode;
        st.expires_at_ms = expires;
    }
    let flags = match mode {
        CaffeineMode::Off => ES_CONTINUOUS,
        _ => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
    };
    unsafe { SetThreadExecutionState(flags) };
}

/// Restituisce lo stato corrente di Caffeine e l'eventuale tempo residuo in minuti.
pub fn caffeine_status() -> (CaffeineMode, Option<u64>) {
    let now = unsafe { GetTickCount64() };
    let mut expired = false;
    let res = if let Ok(st) = CAFFEINE.lock() {
        if let Some(exp) = st.expires_at_ms {
            if now >= exp {
                expired = true;
                (CaffeineMode::Off, None)
            } else {
                (st.mode, Some((exp - now).div_ceil(60_000)))
            }
        } else {
            (st.mode, None)
        }
    } else {
        (CaffeineMode::Off, None)
    };
    if expired {
        set_caffeine(CaffeineMode::Off);
    }
    res
}

/// Da chiamare sul tick periodico di `app.rs` per disattivare automaticamente Caffeine a scadenza.
pub fn tick_caffeine() {
    let _ = caffeine_status();
}

/// Svuota la cache DNS di Windows caricando dinamicamente `dnsapi.dll`.
pub fn flush_dns() -> bool {
    let Some(dll) = Library::load("dnsapi.dll") else {
        return false;
    };
    let Some(raw) = dll.proc(b"DnsFlushResolverCache\0") else {
        return false;
    };
    type FnDnsFlush = unsafe extern "system" fn() -> i32;
    let flush: FnDnsFlush = unsafe { core::mem::transmute(raw) };
    unsafe { flush() != 0 }
}

/// Restituisce il primo indirizzo IPv4 locale attivo (escludendo loopback `127.x` e APIPA `169.254.x`).
pub fn local_ipv4() -> Option<String> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct MibIpAddrRow {
        dwAddr: u32,
        dwIndex: u32,
        dwMask: u32,
        dwBCastAddr: u32,
        dwReasmSize: u32,
        unused1: u16,
        wType: u16,
    }
    let dll = Library::load("iphlpapi.dll")?;
    let raw = dll.proc(b"GetIpAddrTable\0")?;
    type FnGetIpAddrTable = unsafe extern "system" fn(*mut u8, *mut u32, i32) -> u32;
    let get_tbl: FnGetIpAddrTable = unsafe { core::mem::transmute(raw) };

    let mut size = 0u32;
    let _ = unsafe { get_tbl(null_mut(), &mut size, 0) };
    if !(4..=1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe { get_tbl(buf.as_mut_ptr(), &mut size, 0) } != 0 {
        return None;
    }
    let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let row_sz = size_of::<MibIpAddrRow>();
    let mut fallback = None;
    for i in 0..count {
        let off = 4 + i * row_sz;
        if off + row_sz > buf.len() {
            break;
        }
        let row = unsafe { &*buf.as_ptr().add(off).cast::<MibIpAddrRow>() };
        let b = row.dwAddr.to_ne_bytes();
        if b[0] == 0 || b[0] == 127 || (b[0] == 169 && b[1] == 254) {
            continue;
        }
        let ip = format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]);
        if b[0] == 192 && b[1] == 168 || b[0] == 10 || (b[0] == 172 && (16..=31).contains(&b[1])) {
            return Some(ip);
        }
        if fallback.is_none() {
            fallback = Some(ip);
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caffeine_set_and_clear() {
        set_caffeine(CaffeineMode::Min30);
        let (mode, mins) = caffeine_status();
        assert_eq!(mode, CaffeineMode::Min30);
        assert!(mins.is_some());
        set_caffeine(CaffeineMode::Off);
        assert_eq!(caffeine_status().0, CaffeineMode::Off);
    }
}
