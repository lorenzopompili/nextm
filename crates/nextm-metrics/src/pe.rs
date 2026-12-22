//! Parser puro Rust di file PE32 / PE32+ per ispezione statica di eseguibili e DLL.
//!
//! Legge intestazioni COFF/Optional, flag di sicurezza (ASLR, DEP, CFG, `DependentLoadFlags`),
//! import statici, delay-import e rileva eventuali DLL mancanti su disco — senza eseguire il
//! file e senza usare `unsafe`.
#![forbid(unsafe_code)]

use std::fmt;
use std::path::Path;

const DOS_MAGIC: u16 = 0x5A4D; // "MZ"
const NT_SIGNATURE: u32 = 0x0000_4550; // "PE\0\0"
const OPTIONAL_MAGIC_PE32: u16 = 0x10B;
const OPTIONAL_MAGIC_PE32_PLUS: u16 = 0x20B;

const MACHINE_I386: u16 = 0x014C;
const MACHINE_AMD64: u16 = 0x8664;
const MACHINE_ARM64: u16 = 0xAA64;

const DIR_IMPORT: usize = 1;
const DIR_LOAD_CONFIG: usize = 10;
const DIR_DELAY_IMPORT: usize = 13;

const OPTIONAL_HEADER32_FIXED: usize = 96;
const OPTIONAL_HEADER64_FIXED: usize = 112;
const SECTION_HEADER_SIZE: usize = 40;
const IMPORT_DESCRIPTOR_SIZE: usize = 20;
const DELAY_DESCRIPTOR_SIZE: usize = 32;

const DEPENDENT_LOAD_FLAGS_OFFSET_32: usize = 54;
const DEPENDENT_LOAD_FLAGS_OFFSET_64: usize = 78;

const DLL_CHAR_HIGH_ENTROPY_VA: u16 = 0x0020;
const DLL_CHAR_DYNAMIC_BASE: u16 = 0x0040;
const DLL_CHAR_NX_COMPAT: u16 = 0x0100;
const DLL_CHAR_GUARD_CF: u16 = 0x4000;

const MAX_DESCRIPTORS: usize = 2048;
const MAX_NAME_LEN: usize = 512;
const MAX_PE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Errori di lettura del file PE.
#[derive(Debug, PartialEq, Eq)]
pub enum PeError {
    Io(String),
    TooLarge(u64),
    Truncated(&'static str),
    Invalid(&'static str),
    Unsupported(u16),
}

impl fmt::Display for PeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::TooLarge(sz) => write!(f, "PE file too large ({sz} bytes)"),
            Self::Truncated(what) => write!(f, "truncated at {what}"),
            Self::Invalid(why) => write!(f, "invalid PE: {why}"),
            Self::Unsupported(m) => write!(f, "unsupported PE magic 0x{m:04X}"),
        }
    }
}

/// Risultato sintetico dell'ispezione statica di un file PE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeInspection {
    pub is_pe32_plus: bool,
    pub machine: u16,
    pub timestamp_unix: u32,
    pub subsystem: u16,
    pub aslr: bool,
    pub high_entropy_aslr: bool,
    pub dep: bool,
    pub cfg: bool,
    pub dependent_load_flags: Option<u16>,
    pub imports: Vec<String>,
    pub delay_imports: Vec<String>,
    pub missing_imports: Vec<String>,
}

impl PeInspection {
    /// Nome leggibile dell'architettura COFF.
    pub fn arch_name(&self) -> &'static str {
        match self.machine {
            MACHINE_AMD64 => "x64 (AMD64)",
            MACHINE_ARM64 => "ARM64",
            MACHINE_I386 => "x86 (i386)",
            _ => "Unknown",
        }
    }

    /// Nome leggibile del sottosistema PE.
    pub fn subsystem_name(&self) -> &'static str {
        match self.subsystem {
            1 => "Native",
            2 => "Windows GUI",
            3 => "Windows CUI",
            10 => "EFI Application",
            _ => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_ptr: u32,
}

fn bytes<const N: usize>(data: &[u8], off: usize, what: &'static str) -> Result<[u8; N], PeError> {
    off.checked_add(N)
        .and_then(|end| data.get(off..end))
        .and_then(|slice| <[u8; N]>::try_from(slice).ok())
        .ok_or(PeError::Truncated(what))
}

fn rd_u16(data: &[u8], off: usize, what: &'static str) -> Result<u16, PeError> {
    bytes::<2>(data, off, what).map(u16::from_le_bytes)
}

fn rd_u32(data: &[u8], off: usize, what: &'static str) -> Result<u32, PeError> {
    bytes::<4>(data, off, what).map(u32::from_le_bytes)
}

fn rd_u64(data: &[u8], off: usize, what: &'static str) -> Result<u64, PeError> {
    bytes::<8>(data, off, what).map(u64::from_le_bytes)
}

fn rva_to_off(rva: u32, size_of_headers: u32, sections: &[Section]) -> Option<usize> {
    if rva < size_of_headers {
        return Some(rva as usize);
    }
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        let end = s.virtual_address.checked_add(span)?;
        if rva >= s.virtual_address && rva < end {
            let delta = rva - s.virtual_address;
            if delta < s.raw_size {
                return s.raw_ptr.checked_add(delta).map(|v| v as usize);
            }
            return None;
        }
    }
    None
}

fn read_c_string(data: &[u8], off: usize) -> Option<String> {
    let tail = data.get(off..)?;
    let limit = tail.len().min(MAX_NAME_LEN);
    let end = tail[..limit].iter().position(|&b| b == 0)?;
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&tail[..end]).into_owned())
}

/// Analizza i byte di un file PE32 o PE32+.
pub fn parse_pe_bytes(data: &[u8]) -> Result<PeInspection, PeError> {
    if rd_u16(data, 0, "DOS header")? != DOS_MAGIC {
        return Err(PeError::Invalid("missing MZ signature"));
    }
    let nt = rd_u32(data, 0x3C, "e_lfanew")? as usize;
    if rd_u32(data, nt, "PE signature")? != NT_SIGNATURE {
        return Err(PeError::Invalid("missing PE signature"));
    }

    let coff = nt.checked_add(4).ok_or(PeError::Truncated("COFF header"))?;
    let machine = rd_u16(data, coff, "Machine")?;
    let num_sections = rd_u16(data, coff + 2, "NumberOfSections")? as usize;
    let timestamp_unix = rd_u32(data, coff + 4, "TimeDateStamp")?;
    let opt_size = rd_u16(data, coff + 16, "SizeOfOptionalHeader")? as usize;

    let opt = coff.checked_add(20).ok_or(PeError::Truncated("Optional Header"))?;
    let magic = rd_u16(data, opt, "OptionalHeader.Magic")?;
    let (is_pe32_plus, fixed_len, num_dirs_off, image_base, load_cfg_dlf_off) = match magic {
        OPTIONAL_MAGIC_PE32_PLUS => (
            true,
            OPTIONAL_HEADER64_FIXED,
            opt + 108,
            rd_u64(data, opt + 24, "ImageBase")?,
            DEPENDENT_LOAD_FLAGS_OFFSET_64,
        ),
        OPTIONAL_MAGIC_PE32 => (
            false,
            OPTIONAL_HEADER32_FIXED,
            opt + 92,
            u64::from(rd_u32(data, opt + 28, "ImageBase")?),
            DEPENDENT_LOAD_FLAGS_OFFSET_32,
        ),
        other => return Err(PeError::Unsupported(other)),
    };

    if opt_size < fixed_len {
        return Err(PeError::Invalid("Optional Header smaller than fixed layout"));
    }

    let size_of_headers = rd_u32(data, opt + 60, "SizeOfHeaders")?;
    let subsystem = rd_u16(data, opt + 68, "Subsystem")?;
    let dll_chars = rd_u16(data, opt + 70, "DllCharacteristics")?;
    let num_dirs = rd_u32(data, num_dirs_off, "NumberOfRvaAndSizes")? as usize;

    let dirs_base = opt + fixed_len;
    let max_dirs = opt_size.saturating_sub(fixed_len) / 8;
    let dir_count = num_dirs.min(max_dirs).min(16);
    let mut dirs = Vec::with_capacity(dir_count);
    for i in 0..dir_count {
        let entry_off = dirs_base + i * 8;
        let rva = rd_u32(data, entry_off, "DataDirectory.RVA")?;
        let sz = rd_u32(data, entry_off + 4, "DataDirectory.Size")?;
        dirs.push((rva, sz));
    }

    let sec_base = opt.checked_add(opt_size).ok_or(PeError::Truncated("section headers"))?;
    let mut sections = Vec::with_capacity(num_sections.min(128));
    for i in 0..num_sections.min(128) {
        let s_off = sec_base.checked_add(i * SECTION_HEADER_SIZE).ok_or(PeError::Truncated("section"))?;
        sections.push(Section {
            virtual_size: rd_u32(data, s_off + 8, "VirtualSize")?,
            virtual_address: rd_u32(data, s_off + 12, "VirtualAddress")?,
            raw_size: rd_u32(data, s_off + 16, "SizeOfRawData")?,
            raw_ptr: rd_u32(data, s_off + 20, "PointerToRawData")?,
        });
    }

    // Import statici
    let mut imports = Vec::new();
    if let Some(&(imp_rva, imp_sz)) = dirs.get(DIR_IMPORT)
        && imp_rva != 0
        && imp_sz != 0
        && let Some(mut off) = rva_to_off(imp_rva, size_of_headers, &sections)
    {
        for _ in 0..MAX_DESCRIPTORS {
            let Ok(desc) = bytes::<IMPORT_DESCRIPTOR_SIZE>(data, off, "IMAGE_IMPORT_DESCRIPTOR") else {
                break;
            };
            if desc.iter().all(|&b| b == 0) {
                break;
            }
            let name_rva = u32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
            if name_rva != 0
                && let Some(name_off) = rva_to_off(name_rva, size_of_headers, &sections)
                && let Some(name) = read_c_string(data, name_off)
            {
                imports.push(name);
            }
            off += IMPORT_DESCRIPTOR_SIZE;
        }
    }

    // Delay-import
    let mut delay_imports = Vec::new();
    if let Some(&(del_rva, del_sz)) = dirs.get(DIR_DELAY_IMPORT)
        && del_rva != 0
        && del_sz != 0
        && let Some(mut off) = rva_to_off(del_rva, size_of_headers, &sections)
    {
        for _ in 0..MAX_DESCRIPTORS {
            let Ok(desc) = bytes::<DELAY_DESCRIPTOR_SIZE>(data, off, "ImgDelayDescr") else {
                break;
            };
            if desc.iter().all(|&b| b == 0) {
                break;
            }
            let attrs = u32::from_le_bytes([desc[0], desc[1], desc[2], desc[3]]);
            let raw_name = u32::from_le_bytes([desc[4], desc[5], desc[6], desc[7]]);
            let name_rva = if (attrs & 1) != 0 {
                Some(raw_name)
            } else {
                u64::from(raw_name).checked_sub(image_base).and_then(|v| u32::try_from(v).ok())
            };
            if let Some(nr) = name_rva
                && nr != 0
                && let Some(name_off) = rva_to_off(nr, size_of_headers, &sections)
                && let Some(name) = read_c_string(data, name_off)
            {
                delay_imports.push(name);
            }
            off += DELAY_DESCRIPTOR_SIZE;
        }
    }

    // Load Config -> DependentLoadFlags
    let dependent_load_flags = dirs.get(DIR_LOAD_CONFIG).and_then(|&(lc_rva, _)| {
        if lc_rva == 0 {
            return None;
        }
        let lc_off = rva_to_off(lc_rva, size_of_headers, &sections)?;
        let lc_size = rd_u32(data, lc_off, "LoadConfig.Size").ok()? as usize;
        if lc_size < load_cfg_dlf_off + 2 {
            return None;
        }
        rd_u16(data, lc_off + load_cfg_dlf_off, "DependentLoadFlags").ok()
    });

    Ok(PeInspection {
        is_pe32_plus,
        machine,
        timestamp_unix,
        subsystem,
        aslr: (dll_chars & DLL_CHAR_DYNAMIC_BASE) != 0,
        high_entropy_aslr: (dll_chars & DLL_CHAR_HIGH_ENTROPY_VA) != 0,
        dep: (dll_chars & DLL_CHAR_NX_COMPAT) != 0,
        cfg: (dll_chars & DLL_CHAR_GUARD_CF) != 0,
        dependent_load_flags,
        imports,
        delay_imports,
        missing_imports: Vec::new(),
    })
}

/// Verifica quali DLL importate staticamente non sono reperibili accanto all'eseguibile o in System32/SysWOW64.
/// Ignora API set virtuali (`api-ms-*`, `ext-ms-*`).
pub fn find_missing_imports(exe_path: &Path, imports: &[String], is_pe32_plus: bool) -> Vec<String> {
    let exe_dir = exe_path.parent();
    let win_dir = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"));
    let sys_dir = win_dir.as_deref().map(|w| {
        let base = Path::new(w);
        if is_pe32_plus { base.join("System32") } else { base.join("SysWOW64") }
    });
    let sys32_fallback = win_dir.as_deref().map(|w| Path::new(w).join("System32"));

    let mut missing = Vec::new();
    for dll in imports {
        let lower = dll.to_ascii_lowercase();
        if lower.starts_with("api-ms-win-") || lower.starts_with("ext-ms-win-") {
            continue;
        }
        let in_exe = exe_dir.is_some_and(|d| d.join(dll).exists());
        let in_sys = sys_dir.as_ref().is_some_and(|d| d.join(dll).exists());
        let in_fb = !is_pe32_plus && sys32_fallback.as_ref().is_some_and(|d| d.join(dll).exists());
        if !in_exe && !in_sys && !in_fb {
            missing.push(dll.clone());
        }
    }
    missing
}

/// Legge e ispeziona un file PE su disco (dimensione massima 64 MiB).
pub fn inspect_file(path: &Path) -> Result<PeInspection, PeError> {
    let meta = std::fs::metadata(path).map_err(|e| PeError::Io(e.to_string()))?;
    if meta.len() > MAX_PE_FILE_BYTES {
        return Err(PeError::TooLarge(meta.len()));
    }
    let data = std::fs::read(path).map_err(|e| PeError::Io(e.to_string()))?;
    let mut info = parse_pe_bytes(&data)?;
    info.missing_imports = find_missing_imports(path, &info.imports, info.is_pe32_plus);
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_pe64(dll_chars: u16, import_name: &str, dlf: Option<u16>) -> Vec<u8> {
        let mut buf = vec![0u8; 0x600];
        // DOS header
        buf[0..2].copy_from_slice(&DOS_MAGIC.to_le_bytes());
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        // PE sig
        buf[0x80..0x84].copy_from_slice(&NT_SIGNATURE.to_le_bytes());
        // COFF header
        let coff = 0x84;
        buf[coff..coff + 2].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        buf[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        buf[coff + 4..coff + 8].copy_from_slice(&1700000000u32.to_le_bytes());
        let opt_size: u16 = (OPTIONAL_HEADER64_FIXED + 16 * 8) as u16;
        buf[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());
        // Optional header
        let opt = coff + 20;
        buf[opt..opt + 2].copy_from_slice(&OPTIONAL_MAGIC_PE32_PLUS.to_le_bytes());
        buf[opt + 24..opt + 32].copy_from_slice(&0x140000000u64.to_le_bytes());
        buf[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        buf[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes()); // GUI
        buf[opt + 70..opt + 72].copy_from_slice(&dll_chars.to_le_bytes());
        buf[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());

        // Data dir: Import at RVA 0x1000
        let imp_dir = opt + OPTIONAL_HEADER64_FIXED + DIR_IMPORT * 8;
        buf[imp_dir..imp_dir + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[imp_dir + 4..imp_dir + 8].copy_from_slice(&40u32.to_le_bytes());

        // Load config at RVA 0x1100
        if dlf.is_some() {
            let lc_dir = opt + OPTIONAL_HEADER64_FIXED + DIR_LOAD_CONFIG * 8;
            buf[lc_dir..lc_dir + 4].copy_from_slice(&0x1100u32.to_le_bytes());
            buf[lc_dir + 4..lc_dir + 8].copy_from_slice(&0x60u32.to_le_bytes());
        }

        // Section .rdata: VA 0x1000, VSize 0x300, RawPtr 0x200, RawSize 0x300
        let sec = opt + opt_size as usize;
        buf[sec..sec + 6].copy_from_slice(b".rdata");
        buf[sec + 8..sec + 12].copy_from_slice(&0x300u32.to_le_bytes());
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[sec + 16..sec + 20].copy_from_slice(&0x300u32.to_le_bytes());
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());

        // Import descriptor at file offset 0x200 (RVA 0x1000), name at RVA 0x1040 (offset 0x240)
        buf[0x200 + 12..0x200 + 16].copy_from_slice(&0x1040u32.to_le_bytes());
        let name_bytes = import_name.as_bytes();
        buf[0x240..0x240 + name_bytes.len()].copy_from_slice(name_bytes);

        if let Some(flags) = dlf {
            buf[0x300..0x304].copy_from_slice(&0x60u32.to_le_bytes());
            buf[0x300 + DEPENDENT_LOAD_FLAGS_OFFSET_64..0x300 + DEPENDENT_LOAD_FLAGS_OFFSET_64 + 2]
                .copy_from_slice(&flags.to_le_bytes());
        }
        buf
    }

    #[test]
    fn parses_synthetic_pe64_imports_and_hardening() {
        let pe = build_minimal_pe64(
            DLL_CHAR_DYNAMIC_BASE | DLL_CHAR_HIGH_ENTROPY_VA | DLL_CHAR_NX_COMPAT | DLL_CHAR_GUARD_CF,
            "kernel32.dll",
            Some(0x0800),
        );
        let info = parse_pe_bytes(&pe).expect("valid pe64");
        assert!(info.is_pe32_plus);
        assert_eq!(info.arch_name(), "x64 (AMD64)");
        assert_eq!(info.subsystem_name(), "Windows GUI");
        assert_eq!(info.timestamp_unix, 1700000000);
        assert!(info.aslr && info.high_entropy_aslr && info.dep && info.cfg);
        assert_eq!(info.dependent_load_flags, Some(0x0800));
        assert_eq!(info.imports, vec!["kernel32.dll"]);
    }

    #[cfg(windows)]
    #[test]
    fn inspects_current_test_executable() {
        let exe = std::env::current_exe().expect("current_exe");
        let info = inspect_file(&exe).expect("inspect current exe");
        assert!(!info.imports.is_empty());
        assert!(info.missing_imports.is_empty(), "missing: {:?}", info.missing_imports);
    }
}
