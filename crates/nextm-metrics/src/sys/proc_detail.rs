//! Ispezione approfondita del singolo processo (PE, riga di comando, CWD, variabili PEB,
//! moduli DLL caricati, thread con `KWAIT_REASON` NT e handle aperti).
//!
//! Tutte le API opzionali usano `ntdll.dll` / `kernel32.dll` già caricate nel processo senza
//! aggiungere alcuna DLL statica. La scansione degli handle evita deadlock su named pipe
//! bloccanti filtrando i tipi/diritti noti e limitando la query.

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr::null_mut;
use std::path::Path;

use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, STATUS_INFO_LENGTH_MISMATCH,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::System::WindowsProgramming::{SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION};

use crate::pe::{self, PeInspection};
use crate::sys::processes::ProcessScanner;

const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;
const PROCESS_COMMAND_LINE_INFORMATION_CLASS: u32 = 60;
const SYSTEM_EXTENDED_HANDLE_INFORMATION_CLASS: u32 = 64;
const OBJECT_NAME_INFORMATION_CLASS: u32 = 1;
const OBJECT_TYPE_INFORMATION_CLASS: u32 = 2;

const TH32CS_SNAPMODULE: u32 = 0x0000_0008;
const TH32CS_SNAPMODULE32: u32 = 0x0000_0010;
const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

const MAX_ENV_BYTES: usize = 128 * 1024;
const MAX_ENV_VARS: usize = 256;
const MAX_MODULES: usize = 512;
const MAX_HANDLE_BUFFER: usize = 32 * 1024 * 1024;

type FnNtQueryInformationProcess = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
type FnNtQueryObject = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
type FnReadProcessMemory = unsafe extern "system" fn(HANDLE, *const c_void, *mut c_void, usize, *mut usize) -> i32;
type FnCreateToolhelp32Snapshot = unsafe extern "system" fn(u32, u32) -> HANDLE;
type FnModule32FirstW = unsafe extern "system" fn(HANDLE, *mut ModuleEntry32W) -> i32;
type FnModule32NextW = unsafe extern "system" fn(HANDLE, *mut ModuleEntry32W) -> i32;

#[repr(C)]
struct ProcessBasicInformation {
    exit_status: i32,
    peb_base_address: usize,
    affinity_mask: usize,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: usize,
}

#[repr(C)]
#[allow(non_snake_case)]
struct ModuleEntry32W {
    dwSize: u32,
    th32ModuleID: u32,
    th32ProcessID: u32,
    GlblcntUsage: u32,
    ProccntUsage: u32,
    modBaseAddr: *mut u8,
    modBaseSize: u32,
    hModule: *mut c_void,
    szModule: [u16; 256],
    szExePath: [u16; 260],
}

#[repr(C)]
struct SystemHandleTableEntryInfoEx {
    object: usize,
    unique_process_id: usize,
    handle_value: usize,
    granted_access: u32,
    creator_back_trace_index: u16,
    object_type_index: u16,
    handle_attributes: u32,
    reserved: u32,
}

#[repr(C)]
struct SystemHandleInformationEx {
    number_of_handles: usize,
    reserved: usize,
    // Seguito da array variabile di `SystemHandleTableEntryInfoEx`.
}

/// Modulo DLL caricato nel processo.
#[derive(Debug, Clone)]
pub struct ModuleInfo {
    pub name: String,
    pub path: String,
    pub base_addr: u64,
    pub size_bytes: u32,
}

/// Stato e attesa NT di un singolo thread.
#[derive(Debug, Clone)]
pub struct ThreadDetail {
    pub tid: u32,
    pub cpu_time_100ns: u64,
    pub start_addr: u64,
    pub priority: i32,
    pub base_priority: i32,
    pub context_switches: u32,
    pub state: u32,
    pub wait_reason: u32,
}

impl ThreadDetail {
    pub fn state_name(&self) -> &'static str {
        thread_state_name(self.state)
    }

    pub fn wait_reason_name(&self) -> &'static str {
        if self.state == 5 { wait_reason_name(self.wait_reason) } else { "—" }
    }
}

/// Handle kernel aperto da un processo.
#[derive(Debug, Clone)]
pub struct HandleInfo {
    pub handle_value: u64,
    pub object_type: String,
    pub name: String,
    pub granted_access: u32,
}

/// Esito dell'enumerazione handle.
#[derive(Debug, Clone)]
pub struct HandleQueryResult {
    pub handles: Vec<HandleInfo>,
    pub total_found: usize,
    pub access_denied: bool,
    pub truncated: bool,
}

/// Snapshot completo dei dettagli del singolo processo (esclusi handle, caricati async on-demand).
#[derive(Debug, Clone)]
pub struct ProcessDetail {
    pub pid: u32,
    pub exe_path: Option<String>,
    pub command_line: Option<String>,
    pub current_dir: Option<String>,
    pub env_vars: Vec<(String, String)>,
    pub peb_accessible: bool,
    pub priority_class: Option<u32>,
    pub affinity_mask: Option<usize>,
    pub system_affinity_mask: Option<usize>,
    pub pe_info: Option<Result<PeInspection, String>>,
    pub modules: Vec<ModuleInfo>,
    pub threads: Vec<ThreadDetail>,
}

/// Nome leggibile di `KTHREAD_STATE`.
pub fn thread_state_name(state: u32) -> &'static str {
    match state {
        0 => "Initialized",
        1 => "Ready",
        2 => "Running",
        3 => "Standby",
        4 => "Terminated",
        5 => "Wait",
        6 => "Transition",
        7 => "DeferredReady",
        8 => "GateWait",
        9 => "WaitingForProcessInSwap",
        _ => "Unknown",
    }
}

/// Nome leggibile di `KWAIT_REASON`.
pub fn wait_reason_name(reason: u32) -> &'static str {
    match reason {
        0 => "Executive",
        1 => "FreePage",
        2 => "PageIn",
        3 => "PoolAllocation",
        4 => "DelayExecution",
        5 => "Suspended",
        6 => "UserRequest",
        7 => "WrExecutive",
        8 => "WrFreePage",
        9 => "WrPageIn",
        10 => "WrPoolAllocation",
        11 => "WrDelayExecution",
        12 => "WrSuspended",
        13 => "WrUserRequest",
        14 => "WrEventPair",
        15 => "WrQueue",
        16 => "WrLpcReceive",
        17 => "WrLpcReply",
        18 => "WrVirtualMemory",
        19 => "WrPageOut",
        20 => "WrRendezvous",
        21 => "WrKeyedEvent",
        22 => "WrTerminated",
        23 => "WrProcessInSwap",
        24 => "WrCpuRateControl",
        25 => "WrCalloutStack",
        26 => "WrKernel",
        27 => "WrResource",
        28 => "WrPushLock",
        29 => "WrMutex",
        30 => "WrQuantumEnd",
        31 => "WrDispatchInt",
        32 => "WrPreempted",
        33 => "WrYieldExecution",
        34 => "WrFastMutex",
        35 => "WrGuardedMutex",
        36 => "WrRundown",
        37 => "WrAlertByThreadId",
        38 => "WrDeferredPreempt",
        39 => "WrPhysicalFault",
        _ => "Other",
    }
}

/// Nome sintetico della classe di priorità Win32.
pub fn priority_class_name(prio: u32) -> &'static str {
    match prio {
        0x0000_0040 => "Idle",
        0x0000_4000 => "Below Normal",
        0x0000_0020 => "Normal",
        0x0000_8000 => "Above Normal",
        0x0000_0080 => "High",
        0x0000_0100 => "Realtime",
        _ => "Unknown",
    }
}

fn nt_proc<T>(name: &[u8]) -> Option<T>
where
    T: Copy,
{
    let h = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr().cast()) };
    if h.is_null() {
        return None;
    }
    let p = unsafe { GetProcAddress(h, name.as_ptr()) }?;
    // SAFETY: i puntatori a funzione hanno dimensione identica su Windows x64/ARM64.
    Some(unsafe { core::mem::transmute_copy(&p) })
}

fn k32_proc<T>(name: &[u8]) -> Option<T>
where
    T: Copy,
{
    let h = unsafe { GetModuleHandleA(c"kernel32.dll".as_ptr().cast()) };
    if h.is_null() {
        return None;
    }
    let p = unsafe { GetProcAddress(h, name.as_ptr()) }?;
    Some(unsafe { core::mem::transmute_copy(&p) })
}

/// Raccoglie dettagli approfonditi di un processo (esclusi gli handle, interrogati separatamente).
pub fn query_process_detail(pid: u32) -> ProcessDetail {
    let exe_path = ProcessScanner::query_exe_path(pid);
    let priority_class = ProcessScanner::get_priority_class(pid);
    let (affinity_mask, system_affinity_mask) = match ProcessScanner::get_affinity_mask(pid) {
        Some((p, s)) => (Some(p), Some(s)),
        None => (None, None),
    };

    let pe_info = exe_path.as_deref().map(|p| pe::inspect_file(Path::new(p)).map_err(|e| e.to_string()));
    let (mut command_line, current_dir, env_vars, peb_accessible) = query_peb_strings(pid);
    if command_line.is_none() {
        command_line = query_command_line_fallback(pid);
    }
    let modules = query_modules(pid);
    let threads = query_threads_for_pid(pid);

    ProcessDetail {
        pid,
        exe_path,
        command_line,
        current_dir,
        env_vars,
        peb_accessible,
        priority_class,
        affinity_mask,
        system_affinity_mask,
        pe_info,
        modules,
        threads,
    }
}

/// Legge la riga di comando di `pid` tramite `NtQueryInformationProcess` (public helper per Processi Lampo).
pub fn query_command_line_public(pid: u32) -> Option<String> {
    query_command_line_fallback(pid)
}

fn query_command_line_fallback(pid: u32) -> Option<String> {
    if pid == 0 || pid == 4 {
        return None;
    }
    let nt_qip: FnNtQueryInformationProcess = nt_proc(b"NtQueryInformationProcess\0")?;
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut needed = 0u32;
    let mut buf = vec![0u8; 4096];
    let mut status = unsafe {
        nt_qip(h, PROCESS_COMMAND_LINE_INFORMATION_CLASS, buf.as_mut_ptr().cast(), buf.len() as u32, &mut needed)
    };
    if status == STATUS_INFO_LENGTH_MISMATCH && needed as usize <= 64 * 1024 {
        buf.resize(needed as usize + 64, 0);
        status = unsafe {
            nt_qip(h, PROCESS_COMMAND_LINE_INFORMATION_CLASS, buf.as_mut_ptr().cast(), buf.len() as u32, &mut needed)
        };
    }
    unsafe { CloseHandle(h) };
    if status < 0 || buf.len() < size_of::<UnicodeString>() {
        return None;
    }
    let us = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
    let base = buf.as_ptr() as usize;
    let end = base + buf.len();
    let len = us.length as usize;
    if len == 0 || us.buffer < base || us.buffer.checked_add(len).is_none_or(|e| e > end) {
        return None;
    }
    let chars = len / 2;
    let slice = unsafe { core::slice::from_raw_parts(us.buffer as *const u16, chars) };
    Some(String::from_utf16_lossy(slice))
}

#[allow(clippy::type_complexity)]
fn query_peb_strings(pid: u32) -> (Option<String>, Option<String>, Vec<(String, String)>, bool) {
    if pid == 0 || pid == 4 {
        return (None, None, Vec::new(), false);
    }
    let (Some(nt_qip), Some(rpm)) = (
        nt_proc::<FnNtQueryInformationProcess>(b"NtQueryInformationProcess\0"),
        k32_proc::<FnReadProcessMemory>(b"ReadProcessMemory\0"),
    ) else {
        return (None, None, Vec::new(), false);
    };

    let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if h.is_null() {
        return (None, None, Vec::new(), false);
    }

    let result = (|| -> Option<(Option<String>, Option<String>, Vec<(String, String)>)> {
        let mut pbi: ProcessBasicInformation = unsafe { zeroed() };
        let mut ret_len = 0u32;
        let status = unsafe {
            nt_qip(
                h,
                PROCESS_BASIC_INFORMATION_CLASS,
                (&raw mut pbi).cast(),
                size_of::<ProcessBasicInformation>() as u32,
                &mut ret_len,
            )
        };
        if status < 0 || pbi.peb_base_address == 0 {
            return None;
        }

        // Offset di ProcessParameters nel PEB a 64 bit: 0x20.
        let mut params_ptr: usize = 0;
        let mut read = 0usize;
        if unsafe {
            rpm(
                h,
                (pbi.peb_base_address + 0x20) as *const c_void,
                (&raw mut params_ptr).cast(),
                size_of::<usize>(),
                &mut read,
            )
        } == 0
            || read != size_of::<usize>()
            || params_ptr == 0
        {
            return None;
        }

        // Offset in RTL_USER_PROCESS_PARAMETERS (64-bit):
        // 0x38: CurrentDirectory.DosPath (UNICODE_STRING)
        // 0x70: CommandLine (UNICODE_STRING)
        // 0x80: Environment (PVOID)
        // 0x3F0: EnvironmentSize (SIZE_T)
        let cwd = read_remote_unicode_string(rpm, h, params_ptr + 0x38);
        let cmdline = read_remote_unicode_string(rpm, h, params_ptr + 0x70);

        let mut env_ptr: usize = 0;
        let mut env_sz: usize = 0;
        let ok_ptr = unsafe {
            rpm(h, (params_ptr + 0x80) as *const c_void, (&raw mut env_ptr).cast(), size_of::<usize>(), &mut read)
        } != 0
            && read == size_of::<usize>();
        let ok_sz = unsafe {
            rpm(h, (params_ptr + 0x3F0) as *const c_void, (&raw mut env_sz).cast(), size_of::<usize>(), &mut read)
        } != 0
            && read == size_of::<usize>();

        let mut env_vars = Vec::new();
        if ok_ptr && env_ptr != 0 {
            let capped = if ok_sz && env_sz > 0 { env_sz.min(MAX_ENV_BYTES) } else { 32 * 1024 };
            let mut raw = vec![0u8; capped];
            let mut got = 0usize;
            if unsafe { rpm(h, env_ptr as *const c_void, raw.as_mut_ptr().cast(), capped, &mut got) } != 0 && got >= 2 {
                env_vars = parse_env_block(&raw[..got]);
            } else if ok_sz && capped > 4096 {
                // Retry con buffer più piccolo vicino alla fine della pagina
                let mut small = vec![0u8; 4096];
                if unsafe { rpm(h, env_ptr as *const c_void, small.as_mut_ptr().cast(), 4096, &mut got) } != 0
                    && got >= 2
                {
                    env_vars = parse_env_block(&small[..got]);
                }
            }
        }
        Some((cmdline, cwd, env_vars))
    })();

    unsafe { CloseHandle(h) };
    match result {
        Some((c, d, e)) => (c, d, e, true),
        None => (None, None, Vec::new(), false),
    }
}

fn read_remote_unicode_string(rpm: FnReadProcessMemory, h: HANDLE, addr: usize) -> Option<String> {
    let mut us: UnicodeString = unsafe { zeroed() };
    let mut read = 0usize;
    if unsafe { rpm(h, addr as *const c_void, (&raw mut us).cast(), size_of::<UnicodeString>(), &mut read) } == 0
        || read != size_of::<UnicodeString>()
    {
        return None;
    }
    let byte_len = us.length as usize;
    if byte_len == 0 || us.buffer == 0 || byte_len > 32 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; byte_len / 2];
    if unsafe { rpm(h, us.buffer as *const c_void, buf.as_mut_ptr().cast(), buf.len() * 2, &mut read) } == 0 || read < 2
    {
        return None;
    }
    let chars = (read / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..chars]))
}

/// Decodifica un blocco ambiente Windows UTF-16LE (`KEY=VALUE\0...\0\0`).
pub fn parse_env_block(bytes: &[u8]) -> Vec<(String, String)> {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < units.len() && out.len() < MAX_ENV_VARS {
        let Some(rel_end) = units[start..].iter().position(|&c| c == 0) else {
            break;
        };
        if rel_end == 0 {
            break;
        }
        let line = String::from_utf16_lossy(&units[start..start + rel_end]);
        // Salta variabili interne Windows "=C:=..." se iniziano con '=' in posizione 0
        let eq_pos =
            if let Some(rest) = line.strip_prefix('=') { rest.find('=').map(|i| i + 1) } else { line.find('=') };
        if let Some(eq) = eq_pos {
            out.push((line[..eq].to_string(), line[eq + 1..].to_string()));
        }
        start += rel_end + 1;
    }
    out.sort_by_key(|a| a.0.to_ascii_lowercase());
    out
}

fn query_modules(pid: u32) -> Vec<ModuleInfo> {
    if pid == 0 || pid == 4 {
        return Vec::new();
    }
    let (Some(snap_fn), Some(first_fn), Some(next_fn)) = (
        k32_proc::<FnCreateToolhelp32Snapshot>(b"CreateToolhelp32Snapshot\0"),
        k32_proc::<FnModule32FirstW>(b"Module32FirstW\0"),
        k32_proc::<FnModule32NextW>(b"Module32NextW\0"),
    ) else {
        return Vec::new();
    };
    let snap = unsafe { snap_fn(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut modules = Vec::new();
    let mut entry: ModuleEntry32W = unsafe { zeroed() };
    entry.dwSize = size_of::<ModuleEntry32W>() as u32;
    if unsafe { first_fn(snap, &mut entry) } != 0 {
        loop {
            let name_len = entry.szModule.iter().position(|&c| c == 0).unwrap_or(entry.szModule.len());
            let path_len = entry.szExePath.iter().position(|&c| c == 0).unwrap_or(entry.szExePath.len());
            modules.push(ModuleInfo {
                name: String::from_utf16_lossy(&entry.szModule[..name_len]),
                path: String::from_utf16_lossy(&entry.szExePath[..path_len]),
                base_addr: entry.modBaseAddr as usize as u64,
                size_bytes: entry.modBaseSize,
            });
            if modules.len() >= MAX_MODULES || unsafe { next_fn(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };
    modules
}

fn query_threads_for_pid(target_pid: u32) -> Vec<ThreadDetail> {
    let mut cap = 1024 * 1024usize;
    let mut ptr = unsafe { VirtualAlloc(null_mut(), cap, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
    if ptr.is_null() {
        return Vec::new();
    }
    let mut len = 0usize;
    for _ in 0..6 {
        let mut needed = 0u32;
        let status = unsafe { NtQuerySystemInformation(SystemProcessInformation, ptr.cast(), cap as u32, &mut needed) };
        if status == 0 {
            len = if needed > 0 { (needed as usize).min(cap) } else { cap };
            break;
        }
        if status != STATUS_INFO_LENGTH_MISMATCH {
            unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
            return Vec::new();
        }
        unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
        cap = (cap.saturating_mul(2)).max(needed as usize + 64 * 1024);
        if cap > 64 * 1024 * 1024 {
            return Vec::new();
        }
        ptr = unsafe { VirtualAlloc(null_mut(), cap, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
        if ptr.is_null() {
            return Vec::new();
        }
    }

    let mut out = Vec::new();
    let mut offset = 0usize;
    while len > 0 && offset + size_of::<SYSTEM_PROCESS_INFORMATION>() <= len {
        let proc = unsafe { &*ptr.add(offset).cast::<SYSTEM_PROCESS_INFORMATION>() };
        let pid = proc.UniqueProcessId as usize as u32;
        if pid == target_pid {
            let count = proc.NumberOfThreads as usize;
            let t_start = offset + size_of::<SYSTEM_PROCESS_INFORMATION>();
            let limit = if proc.NextEntryOffset == 0 { len } else { (offset + proc.NextEntryOffset as usize).min(len) };
            let max_count = limit.saturating_sub(t_start) / size_of::<SYSTEM_THREAD_INFORMATION>();
            for i in 0..count.min(max_count) {
                let t = unsafe {
                    &*ptr.add(t_start + i * size_of::<SYSTEM_THREAD_INFORMATION>()).cast::<SYSTEM_THREAD_INFORMATION>()
                };
                let kernel = t.Reserved1[0] as u64;
                let user = t.Reserved1[1] as u64;
                out.push(ThreadDetail {
                    tid: t.ClientId.UniqueThread as usize as u32,
                    cpu_time_100ns: kernel.wrapping_add(user),
                    start_addr: t.StartAddress as usize as u64,
                    priority: t.Priority,
                    base_priority: t.BasePriority,
                    context_switches: t.Reserved3,
                    state: t.ThreadState,
                    wait_reason: t.WaitReason,
                });
            }
            break;
        }
        if proc.NextEntryOffset == 0 {
            break;
        }
        match offset.checked_add(proc.NextEntryOffset as usize) {
            Some(next) => offset = next,
            None => break,
        }
    }
    unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
    out.sort_by_key(|t| core::cmp::Reverse(t.cpu_time_100ns));
    out
}

fn query_object_unicode_string(
    nt_qo: FnNtQueryObject,
    handle: HANDLE,
    info_class: u32,
    buf: &mut [u8],
) -> Option<String> {
    let mut ret_len = 0u32;
    let status = unsafe { nt_qo(handle, info_class, buf.as_mut_ptr().cast(), buf.len() as u32, &mut ret_len) };
    if status < 0 || buf.len() < size_of::<UnicodeString>() {
        return None;
    }
    let us = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
    let base = buf.as_ptr() as usize;
    let end = base + buf.len();
    let len = us.length as usize;
    if len == 0 || us.buffer < base || us.buffer.checked_add(len).is_none_or(|e| e > end) {
        return None;
    }
    let chars = len / 2;
    let slice = unsafe { core::slice::from_raw_parts(us.buffer as *const u16, chars) };
    Some(String::from_utf16_lossy(slice))
}

/// Enumera fino a `limit` handle aperti dal processo `pid` (eseguire su thread worker!).
/// Salta i `GrantedAccess` noti per causare blocchi sincroni su pipe Windows.
pub fn query_process_handles(pid: u32, limit: usize) -> HandleQueryResult {
    let empty = HandleQueryResult { handles: Vec::new(), total_found: 0, access_denied: true, truncated: false };
    if pid == 0 || pid == 4 {
        return empty;
    }
    let Some(nt_qo) = nt_proc::<FnNtQueryObject>(b"NtQueryObject\0") else {
        return empty;
    };
    let target_proc = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
    if target_proc.is_null() {
        return empty;
    }

    let mut cap = 2 * 1024 * 1024usize;
    let mut ptr = unsafe { VirtualAlloc(null_mut(), cap, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
    if ptr.is_null() {
        unsafe { CloseHandle(target_proc) };
        return HandleQueryResult { access_denied: false, ..empty };
    }

    let mut len = 0usize;
    for _ in 0..6 {
        let mut needed = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION_CLASS as i32,
                ptr.cast(),
                cap as u32,
                &mut needed,
            )
        };
        if status == 0 {
            len = if needed > 0 { (needed as usize).min(cap) } else { cap };
            break;
        }
        if status != STATUS_INFO_LENGTH_MISMATCH {
            unsafe {
                VirtualFree(ptr.cast(), 0, MEM_RELEASE);
                CloseHandle(target_proc);
            }
            return HandleQueryResult { access_denied: false, ..empty };
        }
        unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
        cap = (cap.saturating_mul(2)).max(needed as usize + 64 * 1024);
        if cap > MAX_HANDLE_BUFFER {
            unsafe { CloseHandle(target_proc) };
            return HandleQueryResult { access_denied: false, truncated: true, ..empty };
        }
        ptr = unsafe { VirtualAlloc(null_mut(), cap, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
        if ptr.is_null() {
            unsafe { CloseHandle(target_proc) };
            return HandleQueryResult { access_denied: false, ..empty };
        }
    }

    let mut handles = Vec::new();
    let mut total_found = 0usize;
    let mut truncated = false;
    let mut type_buf = [0u8; 512];
    let mut name_buf = [0u8; 2048];
    let cur_proc = unsafe { GetCurrentProcess() };

    if len >= size_of::<SystemHandleInformationEx>() {
        let header = unsafe { &*ptr.cast::<SystemHandleInformationEx>() };
        let entries_off = size_of::<SystemHandleInformationEx>();
        let max_entries = len.saturating_sub(entries_off) / size_of::<SystemHandleTableEntryInfoEx>();
        let count = header.number_of_handles.min(max_entries);

        for i in 0..count {
            let e = unsafe {
                &*ptr
                    .add(entries_off + i * size_of::<SystemHandleTableEntryInfoEx>())
                    .cast::<SystemHandleTableEntryInfoEx>()
            };
            if e.unique_process_id as u32 != pid {
                continue;
            }
            total_found += 1;
            if handles.len() >= limit {
                truncated = true;
                continue;
            }
            let mut dup: HANDLE = null_mut();
            let dup_ok = unsafe {
                DuplicateHandle(target_proc, e.handle_value as HANDLE, cur_proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
            } != 0;
            if !dup_ok || dup.is_null() {
                continue;
            }
            let object_type = query_object_unicode_string(nt_qo, dup, OBJECT_TYPE_INFORMATION_CLASS, &mut type_buf)
                .unwrap_or_else(|| format!("Type {}", e.object_type_index));
            // Salta NtQueryObject(Name) sulle combinazioni GrantedAccess note per deadlock su pipe sincrone.
            let risky_file_access = object_type == "File"
                && matches!(e.granted_access, 0x0012_019F | 0x0012_0189 | 0x001A_019F | 0x0012_0089 | 0x0010_0000);
            let name = if risky_file_access {
                String::from("<skipped pipe/sync access>")
            } else {
                query_object_unicode_string(nt_qo, dup, OBJECT_NAME_INFORMATION_CLASS, &mut name_buf)
                    .unwrap_or_default()
            };
            unsafe { CloseHandle(dup) };
            handles.push(HandleInfo {
                handle_value: e.handle_value as u64,
                object_type,
                name,
                granted_access: e.granted_access,
            });
        }
    }

    unsafe {
        VirtualFree(ptr.cast(), 0, MEM_RELEASE);
        CloseHandle(target_proc);
    }
    handles.sort_by(|a, b| a.object_type.cmp(&b.object_type).then_with(|| a.name.cmp(&b.name)));
    HandleQueryResult { handles, total_found, access_denied: false, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utf16_env_block() {
        let mut bytes = Vec::new();
        for s in ["=C:=C:\\", "PATH=C:\\Windows", "FOO=bar=baz", ""] {
            for u in s.encode_utf16().chain(core::iter::once(0)) {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
        }
        let parsed = parse_env_block(&bytes);
        assert_eq!(
            parsed,
            vec![
                ("=C:".to_string(), "C:\\".to_string()),
                ("FOO".to_string(), "bar=baz".to_string()),
                ("PATH".to_string(), "C:\\Windows".to_string()),
            ]
        );
    }

    #[test]
    fn queries_detail_for_current_process() {
        let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let detail = query_process_detail(pid);
        assert!(detail.exe_path.is_some());
        assert!(detail.command_line.is_some());
        assert!(detail.current_dir.is_some());
        assert!(!detail.env_vars.is_empty());
        assert!(!detail.modules.is_empty());
        assert!(!detail.threads.is_empty());
        assert!(matches!(detail.pe_info, Some(Ok(_))));
    }
}
