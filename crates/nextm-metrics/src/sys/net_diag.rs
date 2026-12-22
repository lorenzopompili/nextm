//! Diagnostica di rete live (zero import statici):
//! - **Ping ICMP** verso gateway predefinito e DNS pubblico (`1.1.1.1`) via `iphlpapi.dll` dinamica
//! - **Wi-Fi live** (SSID, segnale %, bitrate TX/RX Mbps) via `wlanapi.dll` dinamica

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr::{null, null_mut};

use windows_sys::Win32::NetworkManagement::IpHelper::{GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS};

use crate::sys::dll::Library;

const GAA_FLAG_SKIP_ANYCAST: u32 = 0x0002;
const GAA_FLAG_SKIP_MULTICAST: u32 = 0x0004;
const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
const IF_TYPE_IEEE80211: u32 = 71;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_OPER_STATUS_UP: i32 = 1;
const IP_ADAPTER_DHCP_ENABLED: u32 = 0x0004;

/// Stato Wi-Fi live.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiInfo {
    pub ssid: String,
    pub signal_pct: u32,
    pub rx_mbps: u32,
    pub tx_mbps: u32,
}

/// Informazioni complete su una singola interfaccia di rete attiva (Ethernet, Wi-Fi, VPN, virtuale).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetAdapterInfo {
    pub name: String,
    pub description: String,
    pub if_type: u32,
    pub is_wifi: bool,
    pub is_ethernet: bool,
    pub is_vpn: bool,
    pub is_virtual: bool,
    pub mac: Option<String>,
    pub mtu: Option<u32>,
    pub dhcp_enabled: bool,
    pub ipv4_addrs: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub gateways: Vec<String>,
    pub dns_servers: Vec<String>,
    pub link_mbps: Option<u64>,
    pub wifi: Option<WifiInfo>,
}

/// Classifica un'interfaccia come VPN o virtuale (Hyper-V, WSL, VMware, Loopback, Tunnel).
fn classify_adapter(if_type: u32, name: &str, desc: &str) -> (bool, bool) {
    let hay = format!("{name} {desc}").to_lowercase();
    let is_vpn = if_type == IF_TYPE_TUNNEL
        || [
            "vpn",
            "wireguard",
            "wintun",
            "tailscale",
            "zerotier",
            "openvpn",
            "tap-",
            "tap windows",
            "anyconnect",
            "nordlynx",
            "proton",
            "fortinet",
            "globalprotect",
        ]
        .iter()
        .any(|k| hay.contains(k));
    let is_virtual = is_vpn
        || if_type == IF_TYPE_PROP_VIRTUAL
        || if_type == IF_TYPE_SOFTWARE_LOOPBACK
        || [
            "hyper-v",
            "vethernet",
            "wsl",
            "virtual",
            "vmware",
            "vbox",
            "virtualbox",
            "loopback",
            "teredo",
            "isatap",
            "miniport",
            "bluetooth",
            "ndis",
            "default switch",
            "container",
            "docker",
        ]
        .iter()
        .any(|k| hay.contains(k));
    (is_vpn, is_virtual)
}

/// Formatta la velocità nominale del link evitando valori fuorvianti come `100000 Mbps`
/// tipici delle schede virtuali/tunnel di Windows (Hyper-V, WSL, VPN).
pub fn format_link_speed(mbps: u64, is_virtual: bool, is_it: bool) -> String {
    if mbps == 0 {
        return "—".to_string();
    }
    if is_virtual && mbps >= 10_000 {
        return if is_it { "virtuale (nominale)".to_string() } else { "virtual (nominal)".to_string() };
    }
    if mbps >= 1000 {
        if mbps.is_multiple_of(1000) {
            format!("{} Gbps", mbps / 1000)
        } else {
            format!("{:.1} Gbps", mbps as f64 / 1000.0)
        }
    } else {
        format!("{mbps} Mbps")
    }
}

/// Esito del check latenza rete, interfacce attive, DNS e IP pubblico Internet.
#[derive(Clone, Debug, Default)]
pub struct NetDiagSnapshot {
    pub public_ip: Option<String>,
    pub adapters: Vec<NetAdapterInfo>,
    pub gateway_ip: Option<String>,
    pub gateway_rtt_ms: Option<u32>,
    pub dns_ping_target: Option<String>,
    pub dns_rtt_ms: Option<u32>,
    pub wifi: Option<WifiInfo>,
}

/// Legge l'IPv4 del gateway predefinito tramite `GetIpForwardTable` (`iphlpapi.dll`).
pub fn default_gateway_ipv4() -> Option<[u8; 4]> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct MibIpForwardRow {
        dwForwardDest: u32,
        dwForwardMask: u32,
        dwForwardPolicy: u32,
        dwForwardNextHop: u32,
        dwForwardIfIndex: u32,
        dwForwardType: u32,
        dwForwardProto: u32,
        dwForwardAge: u32,
        dwForwardNextHopAS: u32,
        dwForwardMetric1: u32,
        dwForwardMetric2: u32,
        dwForwardMetric3: u32,
        dwForwardMetric4: u32,
        dwForwardMetric5: u32,
    }
    let dll = Library::load("iphlpapi.dll")?;
    let raw = dll.proc(b"GetIpForwardTable\0")?;
    type FnGetFwd = unsafe extern "system" fn(*mut u8, *mut u32, i32) -> u32;
    let get_fwd: FnGetFwd = unsafe { core::mem::transmute(raw) };

    let mut size = 0u32;
    let _ = unsafe { get_fwd(null_mut(), &mut size, 0) };
    if !(4..=2 * 1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe { get_fwd(buf.as_mut_ptr(), &mut size, 0) } != 0 {
        return None;
    }
    let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let row_sz = size_of::<MibIpForwardRow>();
    let mut best: Option<(u32, [u8; 4])> = None;
    for i in 0..count {
        let off = 4 + i * row_sz;
        if off + row_sz > buf.len() {
            break;
        }
        let r = unsafe { &*buf.as_ptr().add(off).cast::<MibIpForwardRow>() };
        if r.dwForwardDest == 0 && r.dwForwardMask == 0 && r.dwForwardNextHop != 0 {
            let b = r.dwForwardNextHop.to_ne_bytes();
            if best.is_none_or(|(m, _)| r.dwForwardMetric1 < m) {
                best = Some((r.dwForwardMetric1, b));
            }
        }
    }
    best.map(|(_, ip)| ip)
}

/// Invia un ping ICMP IPv4 tramite `iphlpapi.dll` e restituisce l'RTT in millisecondi.
pub fn icmp_ping_ipv4(ip: [u8; 4], timeout_ms: u32) -> Option<u32> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IcmpEchoReply {
        Address: u32,
        Status: u32,
        RoundTripTime: u32,
        DataSize: u16,
        Reserved: u16,
        Data: *mut c_void,
        Options: [u8; 8],
        // Padding extra per buffer risposta su x64
        _pad: [u8; 32],
    }

    let dll = Library::load("iphlpapi.dll")?;
    let create_raw = dll.proc(b"IcmpCreateFile\0")?;
    let send_raw = dll.proc(b"IcmpSendEcho\0")?;
    let close_raw = dll.proc(b"IcmpCloseHandle\0")?;

    type FnCreate = unsafe extern "system" fn() -> *mut c_void;
    type FnSend = unsafe extern "system" fn(*mut c_void, u32, *const u8, u16, *const c_void, *mut u8, u32, u32) -> u32;
    type FnClose = unsafe extern "system" fn(*mut c_void) -> i32;

    let icmp_create: FnCreate = unsafe { core::mem::transmute(create_raw) };
    let icmp_send: FnSend = unsafe { core::mem::transmute(send_raw) };
    let icmp_close: FnClose = unsafe { core::mem::transmute(close_raw) };

    let h = unsafe { icmp_create() };
    if h.is_null() || h == (-1isize as *mut c_void) {
        return None;
    }

    let payload = b"nextm";
    let mut reply_buf = [0u8; size_of::<IcmpEchoReply>() + 64];
    let dest = u32::from_ne_bytes(ip);
    let count = unsafe {
        icmp_send(
            h,
            dest,
            payload.as_ptr(),
            payload.len() as u16,
            null(),
            reply_buf.as_mut_ptr(),
            reply_buf.len() as u32,
            timeout_ms,
        )
    };
    unsafe { icmp_close(h) };
    if count == 0 {
        return None;
    }
    let reply = unsafe { &*reply_buf.as_ptr().cast::<IcmpEchoReply>() };
    (reply.Status == 0).then_some(reply.RoundTripTime)
}

/// Legge SSID, qualità segnale e velocità link della connessione Wi-Fi attiva (`wlanapi.dll`).
pub fn query_wifi() -> Option<WifiInfo> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        d: [u8; 16],
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct WlanInterfaceInfo {
        InterfaceGuid: Guid,
        strInterfaceDescription: [u16; 256],
        isState: u32,
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct WlanInterfaceInfoList {
        dwNumberOfItems: u32,
        dwIndex: u32,
        InterfaceInfo: [WlanInterfaceInfo; 1],
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct Dot11Ssid {
        uSSIDLength: u32,
        ucSSID: [u8; 32],
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct WlanAssociationAttributes {
        dot11Ssid: Dot11Ssid,
        dot11BssType: u32,
        dot11Bssid: [u8; 6],
        _pad: [u8; 2],
        dot11PhyType: u32,
        uDot11PhyIndex: u32,
        wlanSignalQuality: u32,
        ulRxRate: u32,
        ulTxRate: u32,
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct WlanConnectionAttributes {
        isState: u32,
        wlanConnectionMode: u32,
        strProfileName: [u16; 256],
        wlanAssociationAttributes: WlanAssociationAttributes,
    }

    let dll = Library::load("wlanapi.dll")?;
    let open_raw = dll.proc(b"WlanOpenHandle\0")?;
    let enum_raw = dll.proc(b"WlanEnumInterfaces\0")?;
    let query_raw = dll.proc(b"WlanQueryInterface\0")?;
    let free_raw = dll.proc(b"WlanFreeMemory\0")?;
    let close_raw = dll.proc(b"WlanCloseHandle\0")?;

    type FnOpen = unsafe extern "system" fn(u32, *mut c_void, *mut u32, *mut *mut c_void) -> u32;
    type FnEnum = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut WlanInterfaceInfoList) -> u32;
    type FnQuery = unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        u32,
        *mut c_void,
        *mut u32,
        *mut *mut c_void,
        *mut u32,
    ) -> u32;
    type FnFree = unsafe extern "system" fn(*mut c_void);
    type FnClose = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;

    let open: FnOpen = unsafe { core::mem::transmute(open_raw) };
    let enum_if: FnEnum = unsafe { core::mem::transmute(enum_raw) };
    let query_if: FnQuery = unsafe { core::mem::transmute(query_raw) };
    let free_mem: FnFree = unsafe { core::mem::transmute(free_raw) };
    let close: FnClose = unsafe { core::mem::transmute(close_raw) };

    let mut neg_ver = 0u32;
    let mut handle: *mut c_void = null_mut();
    if unsafe { open(2, null_mut(), &mut neg_ver, &mut handle) } != 0 || handle.is_null() {
        return None;
    }

    let mut list_ptr: *mut WlanInterfaceInfoList = null_mut();
    if unsafe { enum_if(handle, null_mut(), &mut list_ptr) } != 0 || list_ptr.is_null() {
        unsafe { close(handle, null_mut()) };
        return None;
    }

    let mut out = None;
    let count = unsafe { (*list_ptr).dwNumberOfItems } as usize;
    let first_ptr = unsafe { (*list_ptr).InterfaceInfo.as_ptr() };
    for i in 0..count {
        let iface = unsafe { &*first_ptr.add(i) };
        // wlan_interface_state_connected == 1
        if iface.isState != 1 {
            continue;
        }
        let mut data_sz = 0u32;
        let mut data_ptr: *mut c_void = null_mut();
        let mut opcode_val_type = 0u32;
        // wlan_intf_opcode_current_connection == 7
        if unsafe {
            query_if(handle, &iface.InterfaceGuid, 7, null_mut(), &mut data_sz, &mut data_ptr, &mut opcode_val_type)
        } == 0
            && !data_ptr.is_null()
            && data_sz as usize >= size_of::<WlanConnectionAttributes>()
        {
            let conn = unsafe { &*data_ptr.cast::<WlanConnectionAttributes>() };
            let attr = &conn.wlanAssociationAttributes;
            let len = (attr.dot11Ssid.uSSIDLength as usize).min(32);
            let ssid = String::from_utf8_lossy(&attr.dot11Ssid.ucSSID[..len]).into_owned();
            out = Some(WifiInfo {
                ssid,
                signal_pct: attr.wlanSignalQuality,
                rx_mbps: attr.ulRxRate / 1000,
                tx_mbps: attr.ulTxRate / 1000,
            });
            unsafe { free_mem(data_ptr) };
            break;
        }
    }

    unsafe {
        free_mem(list_ptr.cast());
        close(handle, null_mut());
    }
    let _ = unsafe { zeroed::<Guid>() };
    out
}

unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 512 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(ptr, len) })
}

unsafe fn sockaddr_to_string(sa: &SOCKET_ADDRESS) -> Option<(String, Option<[u8; 4]>)> {
    if sa.lpSockaddr.is_null() || sa.iSockaddrLength < 4 {
        return None;
    }
    let family = unsafe { (*sa.lpSockaddr).sa_family };
    if family == AF_INET && sa.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32 {
        let sin = unsafe { &*sa.lpSockaddr.cast::<SOCKADDR_IN>() };
        let b = unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes();
        // Ignora APIPA non instradabili solo? Meglio mostrarli chiaramente o saltare 0.0.0.0
        if b == [0, 0, 0, 0] {
            return None;
        }
        return Some((format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]), Some(b)));
    }
    if family == AF_INET6 && sa.iSockaddrLength >= size_of::<SOCKADDR_IN6>() as i32 {
        let sin6 = unsafe { &*sa.lpSockaddr.cast::<SOCKADDR_IN6>() };
        let b = unsafe { sin6.sin6_addr.u.Byte };
        // Salta site-local DNS deprecati Windows fec0:0:0:ffff::* e link-local solo se non utili
        if b[0] == 0xFE && b[1] == 0xC0 {
            return None;
        }
        let ip6 = core::net::Ipv6Addr::from(b);
        return Some((ip6.to_string(), None));
    }
    None
}

/// Elenca tutte le interfacce di rete attive (Ethernet, Wi-Fi, VPN, ecc.) con IP, gateway e DNS.
/// Carica `iphlpapi.dll` solo dinamicamente da System32.
pub fn list_active_adapters(wifi: Option<&WifiInfo>) -> Vec<NetAdapterInfo> {
    let Some(dll) = Library::load("iphlpapi.dll") else {
        return Vec::new();
    };
    let Some(raw) = dll.proc(b"GetAdaptersAddresses\0") else {
        return Vec::new();
    };
    type FnGetAdaptersAddresses =
        unsafe extern "system" fn(u32, u32, *mut c_void, *mut IP_ADAPTER_ADDRESSES_LH, *mut u32) -> u32;
    let get_addrs: FnGetAdaptersAddresses = unsafe { core::mem::transmute(raw) };

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size: u32 = 16 * 1024;
    let mut buf = vec![0u8; size as usize];
    let mut ret = unsafe { get_addrs(0, flags, null_mut(), buf.as_mut_ptr().cast(), &mut size) };
    if ret == 111 && (64..=4 * 1024 * 1024).contains(&size) {
        // ERROR_BUFFER_OVERFLOW
        buf.resize(size as usize, 0);
        ret = unsafe { get_addrs(0, flags, null_mut(), buf.as_mut_ptr().cast(), &mut size) };
    }
    if ret != 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    let mut guard = 0usize;
    while !cur.is_null() && guard < 128 {
        guard += 1;
        let ad = unsafe { &*cur };
        cur = ad.Next;
        if ad.OperStatus != IF_OPER_STATUS_UP || ad.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }
        let name = unsafe { pwstr_to_string(ad.FriendlyName) };
        let description = unsafe { pwstr_to_string(ad.Description) };
        let if_type = ad.IfType;
        let is_wifi = if_type == IF_TYPE_IEEE80211;
        let is_ethernet = if_type == IF_TYPE_ETHERNET_CSMACD;
        let (is_vpn, is_virtual) = classify_adapter(if_type, &name, &description);
        let mac = (ad.PhysicalAddressLength == 6).then(|| {
            let m = ad.PhysicalAddress;
            format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", m[0], m[1], m[2], m[3], m[4], m[5])
        });
        let mtu = (ad.Mtu > 0 && ad.Mtu < 100_000).then_some(ad.Mtu);
        let dhcp_enabled = (unsafe { ad.Anonymous2.Flags } & IP_ADAPTER_DHCP_ENABLED) != 0;

        let mut ipv4_addrs = Vec::new();
        let mut ipv6_addrs = Vec::new();
        let mut u = ad.FirstUnicastAddress;
        while !u.is_null() {
            let entry = unsafe { &*u };
            if let Some((s, v4)) = unsafe { sockaddr_to_string(&entry.Address) } {
                if v4.is_some() {
                    if !ipv4_addrs.contains(&s) {
                        ipv4_addrs.push(s);
                    }
                } else if !ipv6_addrs.contains(&s) && !s.starts_with("fe80:") {
                    ipv6_addrs.push(s);
                }
            }
            u = entry.Next;
        }

        let mut gateways = Vec::new();
        let mut g = ad.FirstGatewayAddress;
        while !g.is_null() {
            let entry = unsafe { &*g };
            if let Some((s, _)) = unsafe { sockaddr_to_string(&entry.Address) }
                && !gateways.contains(&s)
            {
                gateways.push(s);
            }
            g = entry.Next;
        }

        let mut dns_servers = Vec::new();
        let mut d = ad.FirstDnsServerAddress;
        while !d.is_null() {
            let entry = unsafe { &*d };
            if let Some((s, _)) = unsafe { sockaddr_to_string(&entry.Address) }
                && !dns_servers.contains(&s)
            {
                dns_servers.push(s);
            }
            d = entry.Next;
        }

        if ipv4_addrs.is_empty() && ipv6_addrs.is_empty() && gateways.is_empty() {
            continue;
        }

        let speed_bps = ad.ReceiveLinkSpeed.max(ad.TransmitLinkSpeed);
        let link_mbps = (speed_bps > 0 && speed_bps < u64::MAX / 2).then_some(speed_bps / 1_000_000);
        out.push(NetAdapterInfo {
            name,
            description,
            if_type,
            is_wifi,
            is_ethernet,
            is_vpn,
            is_virtual,
            mac,
            mtu,
            dhcp_enabled,
            ipv4_addrs,
            ipv6_addrs,
            gateways,
            dns_servers,
            link_mbps,
            wifi: if is_wifi { wifi.cloned() } else { None },
        });
    }
    // Priorità: fisiche con gateway -> fisiche senza gateway -> VPN/Tunnel -> altre virtuali.
    out.sort_by_key(|a| {
        let tier = if !a.is_virtual && !a.gateways.is_empty() {
            0
        } else if !a.is_virtual {
            1
        } else if a.is_vpn {
            2
        } else {
            3
        };
        (tier, !(a.is_ethernet || a.is_wifi), a.name.to_lowercase())
    });
    out
}

/// Recupera l'IP pubblico Internet (IPv4) via HTTPS `api.ipify.org` usando `winhttp.dll` dinamica.
pub fn fetch_public_ipv4() -> Option<String> {
    type FnWinHttpOpen = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> *mut c_void;
    type FnWinHttpConnect = unsafe extern "system" fn(*mut c_void, *const u16, u16, u32) -> *mut c_void;
    type FnWinHttpOpenRequest = unsafe extern "system" fn(
        *mut c_void,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const *const u16,
        u32,
    ) -> *mut c_void;
    type FnWinHttpSetTimeouts = unsafe extern "system" fn(*mut c_void, i32, i32, i32, i32) -> i32;
    type FnWinHttpSendRequest =
        unsafe extern "system" fn(*mut c_void, *const u16, u32, *mut c_void, u32, u32, usize) -> i32;
    type FnWinHttpReceiveResponse = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type FnWinHttpReadData = unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32) -> i32;
    type FnWinHttpCloseHandle = unsafe extern "system" fn(*mut c_void) -> i32;

    let dll = Library::load("winhttp.dll")?;
    let open: FnWinHttpOpen = unsafe { core::mem::transmute(dll.proc(b"WinHttpOpen\0")?) };
    let connect: FnWinHttpConnect = unsafe { core::mem::transmute(dll.proc(b"WinHttpConnect\0")?) };
    let open_req: FnWinHttpOpenRequest = unsafe { core::mem::transmute(dll.proc(b"WinHttpOpenRequest\0")?) };
    let set_timeouts: FnWinHttpSetTimeouts = unsafe { core::mem::transmute(dll.proc(b"WinHttpSetTimeouts\0")?) };
    let send_req: FnWinHttpSendRequest = unsafe { core::mem::transmute(dll.proc(b"WinHttpSendRequest\0")?) };
    let recv_resp: FnWinHttpReceiveResponse = unsafe { core::mem::transmute(dll.proc(b"WinHttpReceiveResponse\0")?) };
    let read_data: FnWinHttpReadData = unsafe { core::mem::transmute(dll.proc(b"WinHttpReadData\0")?) };
    let close: FnWinHttpCloseHandle = unsafe { core::mem::transmute(dll.proc(b"WinHttpCloseHandle\0")?) };

    let ua: Vec<u16> = "nextm\0".encode_utf16().collect();
    let host: Vec<u16> = "api.ipify.org\0".encode_utf16().collect();
    let verb: Vec<u16> = "GET\0".encode_utf16().collect();
    let path: Vec<u16> = "/\0".encode_utf16().collect();

    let sess = unsafe { open(ua.as_ptr(), 0, null(), null(), 0) };
    if sess.is_null() {
        return None;
    }
    unsafe { set_timeouts(sess, 2500, 2500, 2500, 2500) };
    let conn = unsafe { connect(sess, host.as_ptr(), 443, 0) };
    if conn.is_null() {
        unsafe { close(sess) };
        return None;
    }
    // WINHTTP_FLAG_SECURE == 0x0080_0000
    let req = unsafe { open_req(conn, verb.as_ptr(), path.as_ptr(), null(), null(), null(), 0x0080_0000) };
    if req.is_null() {
        unsafe {
            close(conn);
            close(sess);
        }
        return None;
    }
    let ok = unsafe { send_req(req, null(), 0, null_mut(), 0, 0, 0) != 0 && recv_resp(req, null_mut()) != 0 };
    let mut out = None;
    if ok {
        let mut buf = [0u8; 64];
        let mut read = 0u32;
        if unsafe { read_data(req, buf.as_mut_ptr(), buf.len() as u32, &mut read) } != 0 && read > 0 {
            let txt = String::from_utf8_lossy(&buf[..read as usize]).trim().to_string();
            if txt.parse::<core::net::Ipv4Addr>().is_ok() {
                out = Some(txt);
            }
        }
    }
    unsafe {
        close(req);
        close(conn);
        close(sess);
    }
    out
}

fn first_ipv4_dns(adapters: &[NetAdapterInfo]) -> Option<(String, [u8; 4])> {
    for ad in adapters {
        for dns in &ad.dns_servers {
            if let Ok(ip) = dns.parse::<core::net::Ipv4Addr>() {
                return Some((dns.clone(), ip.octets()));
            }
        }
    }
    None
}

/// Snapshot locale veloce (nessuna chiamata HTTP esterna — ideale per hover periodico).
pub fn run_net_diag() -> NetDiagSnapshot {
    run_net_diag_inner(false)
}

/// Snapshot completo per il pannello **Interfacce & IP** (include IP pubblico Internet via WinHTTP).
pub fn run_net_diag_full() -> NetDiagSnapshot {
    run_net_diag_inner(true)
}

fn run_net_diag_inner(include_public_ip: bool) -> NetDiagSnapshot {
    let wifi = query_wifi();
    let adapters = list_active_adapters(wifi.as_ref());
    let gw = default_gateway_ipv4();
    let gateway_ip = gw.map(|b| format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]));
    let gateway_rtt_ms = gw.and_then(|ip| icmp_ping_ipv4(ip, 600));
    let (dns_ping_target, dns_ip) = match first_ipv4_dns(&adapters) {
        Some((s, b)) => (Some(s), b),
        None => (Some("1.1.1.1".to_string()), [1, 1, 1, 1]),
    };
    let dns_rtt_ms = icmp_ping_ipv4(dns_ip, 800);
    let public_ip = if include_public_ip { fetch_public_ipv4() } else { None };
    NetDiagSnapshot { public_ip, adapters, gateway_ip, gateway_rtt_ms, dns_ping_target, dns_rtt_ms, wifi }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_diag_runs_without_error() {
        let _ = default_gateway_ipv4();
        let wifi = query_wifi();
        let _ = list_active_adapters(wifi.as_ref());
    }

    #[test]
    fn formats_link_speeds_cleanly() {
        assert_eq!(format_link_speed(100, false, true), "100 Mbps");
        assert_eq!(format_link_speed(1000, false, true), "1 Gbps");
        assert_eq!(format_link_speed(2500, false, false), "2.5 Gbps");
        assert_eq!(format_link_speed(100_000, true, true), "virtuale (nominale)");
        assert_eq!(format_link_speed(100_000, true, false), "virtual (nominal)");
        assert_eq!(format_link_speed(0, false, true), "—");
    }
}
