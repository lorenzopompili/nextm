//! Rilevamento applicazioni che stanno usando Microfono o Webcam in questo istante,
//! interrogando `CapabilityAccessManager\ConsentStore` tramite `advapi32.dll` dinamica.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

use crate::sys::dll::Library;

type HKey = *mut c_void;
const HKEY_CURRENT_USER: HKey = 0x8000_0001usize as HKey;
const KEY_READ: u32 = 0x20019;
const REG_QWORD: u32 = 11;

type FnRegOpenKeyExW = unsafe extern "system" fn(HKey, *const u16, u32, u32, *mut HKey) -> i32;
type FnRegEnumKeyExW =
    unsafe extern "system" fn(HKey, u32, *mut u16, *mut u32, *mut u32, *mut u16, *mut u32, *mut c_void) -> i32;
type FnRegQueryValueExW = unsafe extern "system" fn(HKey, *const u16, *mut u32, *mut u32, *mut u8, *mut u32) -> i32;
type FnRegCloseKey = unsafe extern "system" fn(HKey) -> i32;

/// Stato privacy corrente di microfono e webcam.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyStatus {
    pub mic_apps: Vec<String>,
    pub cam_apps: Vec<String>,
}

impl PrivacyStatus {
    pub fn any_active(&self) -> bool {
        !self.mic_apps.is_empty() || !self.cam_apps.is_empty()
    }
}

struct RegApi {
    _dll: Library,
    open: FnRegOpenKeyExW,
    enum_key: FnRegEnumKeyExW,
    query_val: FnRegQueryValueExW,
    close: FnRegCloseKey,
}

impl RegApi {
    fn load() -> Option<Self> {
        let dll = Library::load("advapi32.dll")?;
        let open = dll.proc(b"RegOpenKeyExW\0")?;
        let enum_key = dll.proc(b"RegEnumKeyExW\0")?;
        let query_val = dll.proc(b"RegQueryValueExW\0")?;
        let close = dll.proc(b"RegCloseKey\0")?;
        let open: FnRegOpenKeyExW = unsafe { core::mem::transmute(open) };
        let enum_key: FnRegEnumKeyExW = unsafe { core::mem::transmute(enum_key) };
        let query_val: FnRegQueryValueExW = unsafe { core::mem::transmute(query_val) };
        let close: FnRegCloseKey = unsafe { core::mem::transmute(close) };
        Some(Self { _dll: dll, open, enum_key, query_val, close })
    }

    fn read_qword(&self, key: HKey, name: &str) -> Option<u64> {
        let wname: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
        let mut kind = 0u32;
        let mut buf = [0u8; 8];
        let mut len = 8u32;
        let rc = unsafe { (self.query_val)(key, wname.as_ptr(), null_mut(), &mut kind, buf.as_mut_ptr(), &mut len) };
        if rc == 0 && kind == REG_QWORD && len == 8 { Some(u64::from_le_bytes(buf)) } else { None }
    }

    fn scan_consent_branch(&self, sub_path: &str, out: &mut Vec<String>) {
        let wpath: Vec<u16> = sub_path.encode_utf16().chain(core::iter::once(0)).collect();
        let mut root: HKey = null_mut();
        if unsafe { (self.open)(HKEY_CURRENT_USER, wpath.as_ptr(), 0, KEY_READ, &mut root) } != 0 || root.is_null() {
            return;
        }
        let mut idx = 0u32;
        let mut name_buf = [0u16; 512];
        loop {
            let mut name_len = name_buf.len() as u32;
            let rc = unsafe {
                (self.enum_key)(
                    root,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if rc != 0 {
                break;
            }
            idx += 1;
            let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            if sub_name.eq_ignore_ascii_case("NonPackaged") {
                continue;
            }
            let full = format!("{sub_path}\\{sub_name}");
            let wfull: Vec<u16> = full.encode_utf16().chain(core::iter::once(0)).collect();
            let mut app_key: HKey = null_mut();
            if unsafe { (self.open)(HKEY_CURRENT_USER, wfull.as_ptr(), 0, KEY_READ, &mut app_key) } == 0
                && !app_key.is_null()
            {
                let start = self.read_qword(app_key, "LastUsedTimeStart").unwrap_or(0);
                let stop = self.read_qword(app_key, "LastUsedTimeStop").unwrap_or(0);
                unsafe { (self.close)(app_key) };
                if start > 0 && stop == 0 {
                    out.push(pretty_app_name(&sub_name));
                }
            }
        }
        let _ = null::<u16>();
        unsafe { (self.close)(root) };
    }
}

/// Rende leggibile il nome di un pacchetto UWP o percorso `NonPackaged` (`#`-separated).
pub fn pretty_app_name(raw: &str) -> String {
    if raw.contains('#') {
        raw.rsplit('#').next().unwrap_or(raw).to_string()
    } else if let Some((prefix, _)) = raw.split_once('_') {
        prefix.to_string()
    } else {
        raw.to_string()
    }
}

/// Interroga le app che stanno usando attivamente Microfono o Webcam per l'utente corrente.
pub fn scan_privacy_status() -> PrivacyStatus {
    let Some(api) = RegApi::load() else {
        return PrivacyStatus::default();
    };
    let mut mic_apps = Vec::new();
    let mut cam_apps = Vec::new();
    api.scan_consent_branch(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone",
        &mut mic_apps,
    );
    api.scan_consent_branch(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged",
        &mut mic_apps,
    );
    api.scan_consent_branch(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam",
        &mut cam_apps,
    );
    api.scan_consent_branch(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged",
        &mut cam_apps,
    );
    mic_apps.sort();
    mic_apps.dedup();
    cam_apps.sort();
    cam_apps.dedup();
    PrivacyStatus { mic_apps, cam_apps }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prettifies_nonpackaged_and_store_names() {
        assert_eq!(pretty_app_name("C:#Program Files#App#app.exe"), "app.exe");
        assert_eq!(pretty_app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe"), "Microsoft.WindowsCamera");
    }

    #[test]
    fn scan_runs_without_error() {
        let _ = scan_privacy_status();
    }
}
