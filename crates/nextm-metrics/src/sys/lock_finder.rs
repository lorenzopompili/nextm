//! Trova i processi che bloccano un file/cartella (`rstrtmgr.dll` caricata dinamicamente)
//! oppure una porta locale TCP/UDP.

use core::ffi::c_void;
use core::mem::zeroed;
use core::ptr::{null, null_mut};

use crate::inspect::SocketInfo;
use crate::sys::dll::Library;

const CCH_RM_MAX_APP_NAME: usize = 255;
const CCH_RM_MAX_SVC_NAME: usize = 63;
const ERROR_MORE_DATA: u32 = 234;

#[repr(C)]
#[allow(non_snake_case)]
struct RmUniqueProcess {
    dwProcessId: u32,
    ProcessStartTime: [u32; 2],
}

#[repr(C)]
#[allow(non_snake_case)]
struct RmProcessInfo {
    Process: RmUniqueProcess,
    strAppName: [u16; CCH_RM_MAX_APP_NAME + 1],
    strServiceShortName: [u16; CCH_RM_MAX_SVC_NAME + 1],
    ApplicationType: u32,
    AppStatus: u32,
    TSSessionId: u32,
    bRestartable: i32,
}

type FnRmStartSession = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
type FnRmRegisterResources =
    unsafe extern "system" fn(u32, u32, *const *const u16, u32, *const c_void, u32, *const *const u16) -> u32;
type FnRmGetList = unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RmProcessInfo, *mut u32) -> u32;
type FnRmEndSession = unsafe extern "system" fn(u32) -> u32;

/// Processo che mantiene un lock su una risorsa file tramite Restart Manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLocker {
    pub pid: u32,
    pub app_name: String,
    pub service_name: String,
    pub app_type: u32,
}

/// Interroga Windows Restart Manager (`rstrtmgr.dll`) per scoprire quali processi tengono
/// aperto `path`. Restituisce `Err` se la DLL non è disponibile o la chiamata fallisce.
pub fn find_file_lockers(path: &str) -> Result<Vec<FileLocker>, String> {
    let trimmed = path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let dll = Library::load("rstrtmgr.dll").ok_or_else(|| "rstrtmgr.dll unavailable".to_string())?;
    let start_raw = dll.proc(b"RmStartSession\0").ok_or_else(|| "RmStartSession missing".to_string())?;
    let reg_raw = dll.proc(b"RmRegisterResources\0").ok_or_else(|| "RmRegisterResources missing".to_string())?;
    let list_raw = dll.proc(b"RmGetList\0").ok_or_else(|| "RmGetList missing".to_string())?;
    let end_raw = dll.proc(b"RmEndSession\0").ok_or_else(|| "RmEndSession missing".to_string())?;

    let rm_start: FnRmStartSession = unsafe { core::mem::transmute(start_raw) };
    let rm_register: FnRmRegisterResources = unsafe { core::mem::transmute(reg_raw) };
    let rm_get_list: FnRmGetList = unsafe { core::mem::transmute(list_raw) };
    let rm_end: FnRmEndSession = unsafe { core::mem::transmute(end_raw) };

    let mut session_handle: u32 = 0;
    let mut session_key = [0u16; 64];
    let rc = unsafe { rm_start(&mut session_handle, 0, session_key.as_mut_ptr()) };
    if rc != 0 {
        return Err(format!("RmStartSession error {rc}"));
    }

    let wide_path: Vec<u16> = trimmed.encode_utf16().chain(core::iter::once(0)).collect();
    let ptrs = [wide_path.as_ptr()];
    let reg_rc = unsafe { rm_register(session_handle, 1, ptrs.as_ptr(), 0, null(), 0, null()) };
    if reg_rc != 0 {
        unsafe { rm_end(session_handle) };
        return Err(format!("RmRegisterResources error {reg_rc}"));
    }

    let mut needed: u32 = 0;
    let mut count: u32 = 0;
    let mut reasons: u32 = 0;
    let first_rc = unsafe { rm_get_list(session_handle, &mut needed, &mut count, null_mut(), &mut reasons) };

    let mut out = Vec::new();
    if first_rc == ERROR_MORE_DATA && needed > 0 {
        let mut buf: Vec<RmProcessInfo> = (0..needed.min(128)).map(|_| unsafe { zeroed() }).collect();
        count = buf.len() as u32;
        let second_rc = unsafe { rm_get_list(session_handle, &mut needed, &mut count, buf.as_mut_ptr(), &mut reasons) };
        if second_rc == 0 {
            for info in buf.iter().take(count as usize) {
                let app_len = info.strAppName.iter().position(|&c| c == 0).unwrap_or(info.strAppName.len());
                let svc_len =
                    info.strServiceShortName.iter().position(|&c| c == 0).unwrap_or(info.strServiceShortName.len());
                out.push(FileLocker {
                    pid: info.Process.dwProcessId,
                    app_name: String::from_utf16_lossy(&info.strAppName[..app_len]),
                    service_name: String::from_utf16_lossy(&info.strServiceShortName[..svc_len]),
                    app_type: info.ApplicationType,
                });
            }
        }
    } else if first_rc != 0 {
        unsafe { rm_end(session_handle) };
        return Err(format!("RmGetList error {first_rc}"));
    }

    unsafe { rm_end(session_handle) };
    Ok(out)
}

/// Filtra i socket che occupano la porta locale indicata.
pub fn find_by_port(port: u16, sockets: &[SocketInfo]) -> Vec<SocketInfo> {
    sockets.iter().filter(|s| s.local_port == port).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::{IpAddrKind, SocketProtocol, TcpState};

    #[test]
    fn finds_matching_local_port() {
        let sockets = vec![
            SocketInfo {
                protocol: SocketProtocol::Tcp,
                local_addr: IpAddrKind::V4([127, 0, 0, 1]),
                local_port: 3000,
                remote_addr: None,
                remote_port: None,
                state: Some(TcpState::Listening),
                pid: 4242,
            },
            SocketInfo {
                protocol: SocketProtocol::Tcp,
                local_addr: IpAddrKind::V4([127, 0, 0, 1]),
                local_port: 8080,
                remote_addr: None,
                remote_port: None,
                state: Some(TcpState::Listening),
                pid: 9999,
            },
        ];
        let hit = find_by_port(3000, &sockets);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].pid, 4242);
    }

    #[test]
    fn restart_manager_runs_on_non_locked_temp_file() {
        let tmp = std::env::temp_dir().join("nextm_lock_probe.tmp");
        let _ = std::fs::write(&tmp, b"ok");
        let res = find_file_lockers(&tmp.to_string_lossy());
        let _ = std::fs::remove_file(&tmp);
        assert!(res.is_ok());
    }
}
