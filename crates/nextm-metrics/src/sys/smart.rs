//! Lettura stato salute S.M.A.R.T. / NVMe Health Log dei dischi fisici (`PhysicalDrive0..7`)
//! via `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageAdapterProtocolSpecificProperty`).
//!
//! Zero driver kernel; richiede privilegi di amministratore per aprire `\\.\PhysicalDriveN`.
//! Se l'accesso è negato o il disco è SATA/virtuale, degrada con `Err` / `note` leggibile.

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::IO::DeviceIoControl;

windows_link::link!("kernel32.dll" "system" fn CreateFileW(
    lpfilename: *const u16,
    dwdesiredaccess: u32,
    dwsharemode: u32,
    lpsecurityattributes: *mut c_void,
    dwcreationdisposition: u32,
    dwflagsandattributes: u32,
    htemplatefile: HANDLE,
) -> HANDLE);

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY: u32 = 49;
const PROPERTY_STANDARD_QUERY: u32 = 0;
const PROTOCOL_TYPE_NVME: u32 = 3;
const NVME_DATA_TYPE_LOG_PAGE: u32 = 2;
const NVME_LOG_PAGE_HEALTH_INFO: u32 = 0x02;
const ERROR_ACCESS_DENIED: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct StoragePropertyQueryHeader {
    property_id: u32,
    query_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageProtocolSpecificData {
    protocol_type: u32,
    data_type: u32,
    protocol_data_request_value: u32,
    protocol_data_request_sub_value: u32,
    protocol_data_offset: u32,
    protocol_data_length: u32,
    fixed_protocol_return_data: u32,
    protocol_data_request_sub_value2: u32,
    protocol_data_request_sub_value3: u32,
    protocol_data_request_sub_value4: u32,
}

#[repr(C)]
struct NvmeHealthQueryBuf {
    header: StoragePropertyQueryHeader,
    proto: StorageProtocolSpecificData,
    log: [u8; 512],
}

/// Dati di salute NVMe (Health / SMART Information Log Page `0x02`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NvmeSmartInfo {
    pub drive_index: u32,
    pub critical_warning: u8,
    pub temp_c: i32,
    pub available_spare_pct: u8,
    pub life_remaining_pct: u8,
    pub percentage_used: u8,
    pub data_read_gb: u64,
    pub data_written_gb: u64,
    pub power_cycles: u64,
    pub power_on_hours: u64,
    pub unsafe_shutdowns: u64,
    pub media_errors: u64,
}

/// Esito della scansione S.M.A.R.T. sui dischi fisici.
#[derive(Clone, Debug, Default)]
pub struct SmartScanResult {
    pub drives: Vec<NvmeSmartInfo>,
    pub access_denied: bool,
}

/// Decodifica i 512 byte di `NVME_HEALTH_INFO_LOG` secondo la specifica NVMe.
pub fn parse_nvme_health_log(drive_index: u32, log: &[u8]) -> Option<NvmeSmartInfo> {
    if log.len() < 176 {
        return None;
    }
    let critical_warning = log[0];
    let temp_k = u16::from_le_bytes([log[1], log[2]]);
    let temp_c = if (200..=500).contains(&temp_k) { i32::from(temp_k) - 273 } else { 0 };
    let available_spare_pct = log[3];
    let percentage_used = log[5];
    let life_remaining_pct = 100u8.saturating_sub(percentage_used.min(100));

    let rd_u64_low = |off: usize| -> u64 {
        u64::from_le_bytes([
            log[off],
            log[off + 1],
            log[off + 2],
            log[off + 3],
            log[off + 4],
            log[off + 5],
            log[off + 6],
            log[off + 7],
        ])
    };
    // Ogni Data Unit NVMe equivale a 512.000 byte (~0,000512 GB decimali).
    let read_units = rd_u64_low(32);
    let write_units = rd_u64_low(48);
    let data_read_gb = read_units.saturating_mul(512) / 1_000_000;
    let data_written_gb = write_units.saturating_mul(512) / 1_000_000;
    let power_cycles = rd_u64_low(112);
    let power_on_hours = rd_u64_low(128);
    let unsafe_shutdowns = rd_u64_low(144);
    let media_errors = rd_u64_low(160);

    Some(NvmeSmartInfo {
        drive_index,
        critical_warning,
        temp_c,
        available_spare_pct,
        life_remaining_pct,
        percentage_used,
        data_read_gb,
        data_written_gb,
        power_cycles,
        power_on_hours,
        unsafe_shutdowns,
        media_errors,
    })
}

/// Interroga fino a 8 dischi fisici (`PhysicalDrive0..7`) per estrarre i log S.M.A.R.T. NVMe.
pub fn scan_nvme_smart() -> SmartScanResult {
    let mut out = SmartScanResult::default();
    for idx in 0..8u32 {
        let path = format!(r"\\.\PhysicalDrive{idx}");
        let wpath: Vec<u16> = path.encode_utf16().chain(core::iter::once(0)).collect();
        let h: HANDLE = unsafe {
            CreateFileW(
                wpath.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                out.access_denied = true;
            }
            continue;
        }

        let mut buf: NvmeHealthQueryBuf = unsafe { zeroed() };
        buf.header.property_id = STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY;
        buf.header.query_type = PROPERTY_STANDARD_QUERY;
        buf.proto.protocol_type = PROTOCOL_TYPE_NVME;
        buf.proto.data_type = NVME_DATA_TYPE_LOG_PAGE;
        buf.proto.protocol_data_request_value = NVME_LOG_PAGE_HEALTH_INFO;
        buf.proto.protocol_data_request_sub_value = 0;
        buf.proto.protocol_data_offset = size_of::<StorageProtocolSpecificData>() as u32;
        buf.proto.protocol_data_length = 512;

        let mut bytes_ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const buf).cast::<c_void>(),
                size_of::<NvmeHealthQueryBuf>() as u32,
                (&raw mut buf).cast::<c_void>(),
                size_of::<NvmeHealthQueryBuf>() as u32,
                &mut bytes_ret,
                null_mut(),
            )
        } != 0;
        unsafe { CloseHandle(h) };

        if ok && let Some(info) = parse_nvme_health_log(idx, &buf.log) {
            out.drives.push(info);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_nvme_health_log() {
        let mut log = [0u8; 512];
        log[1..3].copy_from_slice(&318u16.to_le_bytes()); // 45°C
        log[3] = 100; // spare
        log[5] = 12; // 12% used -> 88% left
        log[48..56].copy_from_slice(&20_000_000u64.to_le_bytes()); // ~10.2 TB written
        log[128..136].copy_from_slice(&1450u64.to_le_bytes()); // power-on hours
        log[144..152].copy_from_slice(&7u64.to_le_bytes()); // unsafe shutdowns
        let info = parse_nvme_health_log(0, &log).expect("valid log");
        assert_eq!(info.temp_c, 45);
        assert_eq!(info.life_remaining_pct, 88);
        assert_eq!(info.data_written_gb, 10_240);
        assert_eq!(info.power_on_hours, 1450);
        assert_eq!(info.unsafe_shutdowns, 7);
    }

    #[test]
    fn scan_nvme_does_not_crash() {
        let _ = scan_nvme_smart();
    }
}
