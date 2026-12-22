//! Confronto "Prima / Dopo" per scoprire cosa ha lasciato un installer su Windows:
//! nuove app di avvio automatico, nuovi servizi Windows e nuove porte locali in ascolto.

use std::collections::BTreeSet;

use crate::inspect::{ServiceInfo, SocketInfo, StartupEntry, TcpState};

/// Fotografia leggera dello stato di persistenza e ascolto del sistema.
#[derive(Clone, Debug, Default)]
pub struct InstallerSnapshot {
    pub startup_keys: BTreeSet<String>,
    pub service_names: BTreeSet<String>,
    pub listening_ports: BTreeSet<String>,
}

/// Differenza tra una foto `before` e una foto `after`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallerDiff {
    pub added_startup: Vec<String>,
    pub removed_startup: Vec<String>,
    pub added_services: Vec<String>,
    pub removed_services: Vec<String>,
    pub added_ports: Vec<String>,
    pub removed_ports: Vec<String>,
}

impl InstallerSnapshot {
    pub fn capture(startup: &[StartupEntry], services: &[ServiceInfo], sockets: &[SocketInfo]) -> Self {
        let startup_keys = startup.iter().map(|e| format!("{:?}: {} ({})", e.source, e.name, e.command)).collect();
        let service_names = services.iter().map(|s| format!("{} — {}", s.name, s.display_name)).collect();
        let listening_ports = sockets
            .iter()
            .filter(|s| s.state == Some(TcpState::Listening))
            .map(|s| format!("{} {}:{} (PID {})", s.protocol.as_str(), s.local_addr, s.local_port, s.pid))
            .collect();
        Self { startup_keys, service_names, listening_ports }
    }

    pub fn diff(&self, after: &Self) -> InstallerDiff {
        InstallerDiff {
            added_startup: after.startup_keys.difference(&self.startup_keys).cloned().collect(),
            removed_startup: self.startup_keys.difference(&after.startup_keys).cloned().collect(),
            added_services: after.service_names.difference(&self.service_names).cloned().collect(),
            removed_services: self.service_names.difference(&after.service_names).cloned().collect(),
            added_ports: after.listening_ports.difference(&self.listening_ports).cloned().collect(),
            removed_ports: self.listening_ports.difference(&after.listening_ports).cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_added_and_removed_entries() {
        let mut before = InstallerSnapshot::default();
        before.service_names.insert("SvcA".into());
        before.listening_ports.insert("TCP 127.0.0.1:80".into());
        let mut after = InstallerSnapshot::default();
        after.service_names.insert("SvcA".into());
        after.service_names.insert("SvcNew".into());
        after.listening_ports.insert("TCP 127.0.0.1:80".into());
        after.listening_ports.insert("TCP 0.0.0.0:9090".into());
        let d = before.diff(&after);
        assert_eq!(d.added_services, vec!["SvcNew"]);
        assert_eq!(d.added_ports, vec!["TCP 0.0.0.0:9090"]);
        assert!(d.removed_services.is_empty());
    }
}
