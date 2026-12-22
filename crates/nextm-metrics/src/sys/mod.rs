//! Campionatori che leggono i contatori di Windows.

pub mod cpu;
pub mod disk;
pub mod dll;
pub mod event_log;
pub mod gpu;
pub mod inspect_engine;
pub mod installer_diff;
pub mod lock_finder;
pub mod net;
pub mod net_diag;
pub mod privacy;
pub mod proc_detail;
pub mod proc_history;
pub mod process_top;
pub mod processes;
pub mod ram;
pub mod services;
pub mod smart;
pub mod sockets;
pub mod startup;
pub mod temp_acpi;
pub mod temp_disk;
pub mod temp_gpu;
pub mod threads;
pub mod utility;
