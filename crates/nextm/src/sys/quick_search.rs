//! Motore dati per **Cerca ovunque** (integrato inline dentro `InspectWindow`, nessuna finestra popup extra).
//!
//! Cerca simultaneamente su:
//! - Viste/strumenti di `nextm` (`VIEW`)
//! - Interfacce di rete locali, IP, gateway, DNS, MAC e SSID Wi-Fi (`NET `)
//! - Dischi/volumi montati (`DISK`)
//! - Privacy microfono / webcam attivi (`PRIV`)
//! - Processi (`PROC`), servizi (`SVC `), porte/socket locali e remoti (`PORT`)
//! - App di avvio (`AUTO`) ed eventi/crash recenti (`EVNT`)
//! - File bloccati / Lock Finder (`LOCK`) quando si inserisce un percorso file esistente (`C:\...`).

use std::path::Path;

use nextm_metrics::disk::format_disk_size;
use nextm_metrics::sys::disk::scan_mounted_disks;
use nextm_metrics::sys::event_log;
use nextm_metrics::sys::inspect_engine::InspectEngine;
use nextm_metrics::sys::lock_finder;
use nextm_metrics::sys::net_diag;
use nextm_metrics::sys::privacy;
use nextm_metrics::sys::startup::StartupScanner;

use crate::sys::inspect_win::NavSection;

#[derive(Clone, Debug)]
pub enum HitTarget {
    Process(u32),
    Section(NavSection, usize),
}

#[derive(Clone, Debug)]
pub struct HitItem {
    pub badge: &'static str,
    pub label: String,
    pub search_blob: String,
    pub target: HitTarget,
}

fn push_item(items: &mut Vec<HitItem>, badge: &'static str, label: String, extra: &str, target: HitTarget) {
    let search_blob = format!("{badge} {label} {extra}").to_lowercase();
    items.push(HitItem { badge, label, search_blob, target });
}

/// Raccoglie l'indice completo di sistema (locale, veloce, zero HTTP).
pub fn build_corpus(is_it: bool) -> Vec<HitItem> {
    let mut items = Vec::with_capacity(384);

    // 1. Accesso rapido a tutte le sezioni/strumenti
    let views: &[(NavSection, usize, &str, &str, &str)] = &[
        (NavSection::Processes, 0, "Processi", "Processes", "cpu ram handle leak orfani"),
        (NavSection::Network, 0, "Rete — Connessioni", "Network — Connections", "tcp udp socket porte"),
        (NavSection::Network, 1, "Rete — Feed Live", "Network — Live Feed", "stream aperture chiusure"),
        (
            NavSection::Network,
            2,
            "Rete — Interfacce & IP",
            "Network — Interfaces & IP",
            "ip pubblico ethernet wifi dns gateway mac mtu vpn",
        ),
        (NavSection::System, 0, "Sistema — Servizi", "System — Services", "services svchost"),
        (NavSection::System, 1, "Sistema — Avvio", "System — Startup", "autostart boot"),
        (NavSection::System, 2, "Sistema — Dischi & SMART", "System — Disks & SMART", "nvme ssd salute spazio"),
        (NavSection::System, 3, "Sistema — Privacy (Mic/Cam)", "System — Privacy", "microfono webcam"),
        (NavSection::System, 4, "Sistema — Eventi & Crash", "System — Events & Crashes", "event log errori"),
        (NavSection::Tools, 0, "Strumenti — ClickPaste", "Tools — ClickPaste", "digita appunti paste"),
        (NavSection::Tools, 1, "Strumenti — Tieni Sveglio", "Tools — Keep Awake", "caffeine sospensione"),
        (NavSection::Tools, 2, "Strumenti — Azioni rapide", "Tools — Quick actions", "dns mirino ip"),
        (NavSection::Tools, 3, "Strumenti — Diagnostica", "Tools — Diagnostics", "spike lampo diff installer"),
        (NavSection::Settings, 0, "Impostazioni", "Settings", "tray hover allarmi lingua"),
        (NavSection::Info, 0, "Informazioni", "About", "versione aggiornamenti"),
    ];
    for &(sec, sub, it_lbl, en_lbl, kw) in views {
        let lbl = if is_it { it_lbl } else { en_lbl };
        push_item(&mut items, "VIEW", lbl.to_string(), kw, HitTarget::Section(sec, sub));
    }

    // 2. Interfacce di rete locali (zero HTTP: apertura istantanea)
    let wifi = net_diag::query_wifi();
    let adapters = net_diag::list_active_adapters(wifi.as_ref());
    for ad in &adapters {
        let v4 = if ad.ipv4_addrs.is_empty() { "—".into() } else { ad.ipv4_addrs.join(", ") };
        let gw = if ad.gateways.is_empty() { "—".into() } else { ad.gateways.join(", ") };
        let dns = ad.dns_servers.join(", ");
        let extra = format!(
            "{} {} {} {} {} {} {}",
            ad.description,
            ad.ipv6_addrs.join(" "),
            dns,
            ad.mac.as_deref().unwrap_or(""),
            ad.wifi.as_ref().map_or("", |w| w.ssid.as_str()),
            if ad.is_vpn {
                "vpn tunnel"
            } else if ad.is_virtual {
                "virtuale"
            } else {
                "fisica"
            },
            ad.link_mbps.map_or_else(String::new, |m| net_diag::format_link_speed(m, ad.is_virtual, is_it)),
        );
        push_item(
            &mut items,
            "NET ",
            format!("{}  IP {v4}  GW {gw}", ad.name),
            &extra,
            HitTarget::Section(NavSection::Network, 2),
        );
    }

    // 3. Dischi montati
    for d in scan_mounted_disks() {
        let free = format_disk_size(d.free_bytes, is_it);
        let tot = format_disk_size(d.total_bytes, is_it);
        push_item(
            &mut items,
            "DISK",
            format!("{}:\\  {} free / {}  ({}%)", d.letter, free, tot, d.used_percent()),
            "disco volume spazio smart",
            HitTarget::Section(NavSection::System, 2),
        );
    }

    // 4. Privacy Mic / Webcam attivi ora
    let priv_st = privacy::scan_privacy_status();
    for app in &priv_st.mic_apps {
        push_item(
            &mut items,
            "PRIV",
            format!("MIC  {app}"),
            "microfono privacy registrazione",
            HitTarget::Section(NavSection::System, 3),
        );
    }
    for app in &priv_st.cam_apps {
        push_item(
            &mut items,
            "PRIV",
            format!("CAM  {app}"),
            "webcam fotocamera video privacy",
            HitTarget::Section(NavSection::System, 3),
        );
    }

    // 5. Processi, servizi e socket/porte (locali + remoti)
    let mut engine = InspectEngine::new();
    let snap = engine.scan();
    for p in &snap.processes {
        let extra = format!(
            "{} {}",
            p.dead_parent_label.as_deref().unwrap_or(""),
            if p.is_orphan { "orphan orfano" } else { "" }
        );
        push_item(&mut items, "PROC", format!("{}  (PID {})", p.name, p.pid), &extra, HitTarget::Process(p.pid));
        for s in &p.services {
            let tgt = if p.pid != 0 { HitTarget::Process(p.pid) } else { HitTarget::Section(NavSection::System, 0) };
            push_item(
                &mut items,
                "SVC ",
                format!("{} — {}  [{} PID {}]", s.name, s.display_name, s.state.as_str(), p.pid),
                "servizio service",
                tgt,
            );
        }
        for sock in &p.sockets {
            let rem = match (sock.remote_addr, sock.remote_port) {
                (Some(ra), Some(rp)) => format!(" -> {ra}:{rp}"),
                _ => String::new(),
            };
            let st_s = sock.state.map_or("UDP", |x| x.as_str());
            let tgt = if p.pid != 0 { HitTarget::Process(p.pid) } else { HitTarget::Section(NavSection::Network, 0) };
            push_item(
                &mut items,
                "PORT",
                format!(
                    "{} {}:{} {rem}  [{}]  {} (PID {})",
                    sock.protocol.as_str(),
                    sock.local_addr,
                    sock.local_port,
                    st_s,
                    p.name,
                    p.pid
                ),
                "porta socket rete",
                tgt,
            );
        }
    }

    // 6. App di avvio
    let mut startup = Vec::new();
    StartupScanner::new().scan(&mut startup);
    for st in startup {
        push_item(
            &mut items,
            "AUTO",
            format!("{} — {}", st.name, st.command),
            "avvio startup boot",
            HitTarget::Section(NavSection::System, 1),
        );
    }

    // 7. Ultimi crash ed errori Event Log
    if let Ok(events) = event_log::query_recent_crashes(10) {
        for e in events {
            push_item(
                &mut items,
                "EVNT",
                format!("[{} ID {}] {}", e.time_created, e.event_id, e.summary),
                e.channel,
                HitTarget::Section(NavSection::System, 4),
            );
        }
    }
    items
}

/// Filtra l'indice per query testuale, `:porta` esatta o percorso file esistente (Lock Finder).
/// Restituisce `(risultati_dinamici_lock, indici_match)` dove `(true, idx)` punta ai dinamici.
pub fn filter_corpus(raw_query: &str, corpus: &[HitItem], is_it: bool) -> (Vec<HitItem>, Vec<(bool, usize)>) {
    let raw = raw_query.trim().trim_matches('"');
    let q = raw.to_lowercase();
    let looks_like_path = raw.contains('\\') || raw.contains('/') || (raw.len() >= 3 && raw.as_bytes()[1] == b':');
    let port_query = raw.trim_start_matches(':').parse::<u16>().ok();

    let mut dynamic_hits = Vec::new();
    let mut matches = Vec::new();

    if looks_like_path
        && Path::new(raw).exists()
        && let Ok(lockers) = lock_finder::find_file_lockers(raw)
    {
        if lockers.is_empty() {
            push_item(
                &mut dynamic_hits,
                "LOCK",
                if is_it {
                    "Nessun processo sta bloccando questo file".into()
                } else {
                    "No process is locking this file".into()
                },
                "",
                HitTarget::Process(0),
            );
        } else {
            for fl in lockers {
                push_item(
                    &mut dynamic_hits,
                    "LOCK",
                    format!("PID {}  {}  {}", fl.pid, fl.app_name, fl.service_name),
                    "",
                    HitTarget::Process(fl.pid),
                );
            }
        }
        for i in 0..dynamic_hits.len() {
            matches.push((true, i));
        }
    }

    let port_needle = port_query.map(|p| format!(":{p} "));
    let port_exact_only = raw.starts_with(':') && port_needle.is_some();
    for (i, item) in corpus.iter().enumerate() {
        let matched = if port_exact_only {
            port_needle.as_deref().is_some_and(|pn| item.badge == "PORT" && item.label.contains(pn))
        } else {
            q.is_empty()
                || item.search_blob.contains(&q)
                || port_needle.as_deref().is_some_and(|pn| item.badge == "PORT" && item.label.contains(pn))
        };
        if matched {
            matches.push((false, i));
        }
    }

    (dynamic_hits, matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_port_filter_does_not_match_prefix() {
        let mut c = Vec::new();
        push_item(&mut c, "PORT", "TCP 0.0.0.0:80   [LISTEN]  a (PID 1)".into(), "", HitTarget::Process(1));
        push_item(&mut c, "PORT", "TCP 0.0.0.0:8080   [LISTEN]  b (PID 2)".into(), "", HitTarget::Process(2));
        let (_, m) = filter_corpus(":80", &c, true);
        assert_eq!(m, vec![(false, 0)]);
    }
}
