//! Lettore leggero dell'Event Log di Windows (`wevtapi.dll` caricata dinamicamente)
//! per mostrare in forma leggibile gli ultimi crash applicativi (`1000`/`1001`/`1002`),
//! riavvii anomali (`Kernel-Power 41`), errori disco (`7`/`51`/`153`) e `WHEA`.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

use crate::sys::dll::Library;

type EvtHandle = *mut c_void;

const EVT_QUERY_CHANNEL_PATH: u32 = 0x1;
const EVT_QUERY_REVERSE_DIRECTION: u32 = 0x200;
const EVT_RENDER_EVENT_XML: u32 = 1;

type FnEvtQuery = unsafe extern "system" fn(EvtHandle, *const u16, *const u16, u32) -> EvtHandle;
type FnEvtNext = unsafe extern "system" fn(EvtHandle, u32, *mut EvtHandle, u32, u32, *mut u32) -> i32;
type FnEvtRender = unsafe extern "system" fn(EvtHandle, EvtHandle, u32, u32, *mut c_void, *mut u32, *mut u32) -> i32;
type FnEvtClose = unsafe extern "system" fn(EvtHandle) -> i32;

/// Voce decodificata del registro eventi di Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLogEntry {
    pub channel: &'static str,
    pub event_id: u32,
    pub level: u32,
    pub time_created: String,
    pub provider: String,
    pub summary: String,
}

/// Estrae il testo tra `<tag...>` e `</tag>` oppure un attributo `attr='...'` / `attr="..."` dall'XML grezzo.
pub fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let rest = &xml[start + open.len()..];
    let gt = rest.find('>')?;
    let body = &rest[gt + 1..];
    let close = format!("</{tag}>");
    let end = body.find(&close)?;
    Some(body[..end].trim().to_string())
}

pub fn extract_xml_attr(xml: &str, attr: &str) -> Option<String> {
    let pat_sq = format!("{attr}='");
    if let Some(pos) = xml.find(&pat_sq) {
        let rest = &xml[pos + pat_sq.len()..];
        let end = rest.find('\'')?;
        return Some(rest[..end].to_string());
    }
    let pat_dq = format!("{attr}=\"");
    let pos = xml.find(&pat_dq)?;
    let rest = &xml[pos + pat_dq.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Decodifica l'XML di un evento di Windows in una voce sintetica leggibile.
pub fn parse_event_xml(channel: &'static str, xml: &str) -> EventLogEntry {
    let event_id = extract_xml_tag(xml, "EventID").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let level = extract_xml_tag(xml, "Level").and_then(|s| s.parse::<u32>().ok()).unwrap_or(4);
    let provider = extract_xml_attr(xml, "Name").unwrap_or_default();
    let time_raw = extract_xml_attr(xml, "SystemTime").unwrap_or_default();
    let time_created = time_raw.chars().take(19).collect::<String>().replace('T', " ");

    // Estrai i primi valori <Data> utili (es. nome app + codice eccezione nei crash ID 1000)
    let mut datas = Vec::new();
    let mut cursor = xml;
    while let Some(pos) = cursor.find("<Data") {
        let rest = &cursor[pos..];
        let Some(gt) = rest.find('>') else { break };
        let body = &rest[gt + 1..];
        let Some(end) = body.find("</Data>") else { break };
        let val = body[..end].trim();
        if !val.is_empty() && datas.len() < 4 {
            datas.push(val.to_string());
        }
        cursor = &body[end + 7..];
    }

    let summary = match event_id {
        1000 if datas.len() >= 2 => {
            format!("Crash: {} (exc {})", datas[0], datas.get(6).or(datas.get(1)).map_or("", String::as_str))
        }
        1001 if !datas.is_empty() => format!("WER report: {}", datas.join(" | ")),
        1002 if !datas.is_empty() => format!("App hang: {}", datas[0]),
        41 => "Riavvio anomalo / perdita alimentazione (Kernel-Power 41)".into(),
        7 | 51 | 153 => format!("Avviso/Errore Disco (ID {event_id}): {}", datas.join(" | ")),
        _ => {
            if datas.is_empty() {
                format!("{provider} (ID {event_id})")
            } else {
                datas.join(" | ")
            }
        }
    };

    EventLogEntry { channel, event_id, level, time_created, provider, summary }
}

/// Raccoglie gli ultimi crash applicativi e gli errori critici di sistema (max `limit` per canale).
pub fn query_recent_crashes(limit_per_channel: usize) -> Result<Vec<EventLogEntry>, String> {
    let dll = Library::load("wevtapi.dll").ok_or_else(|| "wevtapi.dll unavailable".to_string())?;
    let q_raw = dll.proc(b"EvtQuery\0").ok_or_else(|| "EvtQuery missing".to_string())?;
    let n_raw = dll.proc(b"EvtNext\0").ok_or_else(|| "EvtNext missing".to_string())?;
    let r_raw = dll.proc(b"EvtRender\0").ok_or_else(|| "EvtRender missing".to_string())?;
    let c_raw = dll.proc(b"EvtClose\0").ok_or_else(|| "EvtClose missing".to_string())?;

    let evt_query: FnEvtQuery = unsafe { core::mem::transmute(q_raw) };
    let evt_next: FnEvtNext = unsafe { core::mem::transmute(n_raw) };
    let evt_render: FnEvtRender = unsafe { core::mem::transmute(r_raw) };
    let evt_close: FnEvtClose = unsafe { core::mem::transmute(c_raw) };

    let mut out = Vec::new();
    let specs: [(&'static str, &str); 2] = [
        ("Application", "*[System[(EventID=1000 or EventID=1002)]]"),
        (
            "System",
            "*[System[(Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41) or (Provider[@Name='Disk' or @Name='disk'] and (EventID=7 or EventID=51 or EventID=153)) or Provider[@Name='Microsoft-Windows-WHEA-Logger']]]",
        ),
    ];

    for (channel, xpath) in specs {
        let wch: Vec<u16> = channel.encode_utf16().chain(core::iter::once(0)).collect();
        let wx: Vec<u16> = xpath.encode_utf16().chain(core::iter::once(0)).collect();
        let q = unsafe {
            evt_query(null_mut(), wch.as_ptr(), wx.as_ptr(), EVT_QUERY_CHANNEL_PATH | EVT_QUERY_REVERSE_DIRECTION)
        };
        if q.is_null() {
            continue;
        }
        let mut events = vec![null_mut(); limit_per_channel.clamp(1, 50)];
        let mut returned = 0u32;
        if unsafe { evt_next(q, events.len() as u32, events.as_mut_ptr(), 1500, 0, &mut returned) } != 0 {
            let mut render_buf = vec![0u16; 8192];
            for &ev in events.iter().take(returned as usize) {
                if ev.is_null() {
                    continue;
                }
                let mut used = 0u32;
                let mut props = 0u32;
                let ok = unsafe {
                    evt_render(
                        null_mut(),
                        ev,
                        EVT_RENDER_EVENT_XML,
                        (render_buf.len() * 2) as u32,
                        render_buf.as_mut_ptr().cast(),
                        &mut used,
                        &mut props,
                    )
                } != 0;
                if ok && used >= 2 {
                    let chars = (used as usize / 2).min(render_buf.len());
                    let xml = String::from_utf16_lossy(&render_buf[..chars]);
                    out.push(parse_event_xml(channel, &xml));
                }
                unsafe { evt_close(ev) };
            }
        }
        unsafe { evt_close(q) };
    }
    let _ = null::<u16>();
    out.sort_by(|a, b| b.time_created.cmp(&a.time_created));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_app_crash_xml() {
        let xml = "<Event><System><Provider Name='Application Error'/><EventID>1000</EventID><Level>2</Level><TimeCreated SystemTime='2026-11-18T14:09:53.000Z'/></System><EventData><Data>nextm.exe</Data><Data>0xc0000409</Data></EventData></Event>";
        let e = parse_event_xml("Application", xml);
        assert_eq!(e.event_id, 1000);
        assert_eq!(e.time_created, "2026-11-18 14:09:53");
        assert!(e.summary.contains("nextm.exe"));
        assert!(e.summary.contains("0xc0000409"));
    }

    #[test]
    fn queries_recent_crashes_safely() {
        let _ = query_recent_crashes(5);
    }
}
