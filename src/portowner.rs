use sysinfo::{Pid, ProcessRefreshKind, System};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortOwner {
    pub pid: u32,
    pub process_name: String,
}

pub fn udp_port_owner(port: u16) -> Option<PortOwner> {
    let pid = udp_port_owner_pid(port)?;
    if pid == 0 {
        return None;
    }
    // Only the one process is needed, so refresh just that PID instead
    // of scanning the whole process table. The PID is the useful part
    // of the answer: when the name cannot be read (an elevated or
    // protected process), the owner is still reported with the name
    // "unknown" instead of looking like no process owns the port.
    let sys_pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_process_specifics(sys_pid, ProcessRefreshKind::new());
    let process_name = sys
        .process(sys_pid)
        .map(|p| p.name().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    Some(PortOwner { pid, process_name })
}

#[cfg(windows)]
fn udp_port_owner_pid(port: u16) -> Option<u32> {
    udp_table_owner_pid(port, true).or_else(|| udp_table_owner_pid(port, false))
}

/// Reads one extended UDP table (IPv4 when `ipv4` is set, IPv6
/// otherwise) and returns the PID owning a local endpoint on `port`.
#[cfg(windows)]
fn udp_table_owner_pid(port: u16, ipv4: bool) -> Option<u32> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedUdpTable, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
        MIB_UDPTABLE_OWNER_PID, UDP_TABLE_OWNER_PID,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let mut size: u32 = 0;
    let mut buf: Vec<u32> = Vec::new();
    let header_bytes = std::mem::size_of::<u32>();
    let (family, row_bytes) = if ipv4 {
        (AF_INET as u32, std::mem::size_of::<MIB_UDPROW_OWNER_PID>())
    } else {
        (
            AF_INET6 as u32,
            std::mem::size_of::<MIB_UDP6ROW_OWNER_PID>(),
        )
    };

    for _ in 0..4 {
        let ptr: *mut c_void = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        let ret = unsafe { GetExtendedUdpTable(ptr, &mut size, 0, family, UDP_TABLE_OWNER_PID, 0) };
        if ret == NO_ERROR {
            let buf_bytes = buf.len() * std::mem::size_of::<u32>();
            if buf.is_empty() || buf_bytes < header_bytes {
                return None;
            }
            let max_rows = (buf_bytes - header_bytes) / row_bytes;
            if ipv4 {
                let table_ptr = buf.as_ptr().cast::<MIB_UDPTABLE_OWNER_PID>();
                let count = unsafe { (*table_ptr).dwNumEntries } as usize;
                let safe_count = count.min(max_rows);
                let row_ptr = unsafe { std::ptr::addr_of!((*table_ptr).table) }
                    .cast::<MIB_UDPROW_OWNER_PID>();
                let rows = unsafe { std::slice::from_raw_parts(row_ptr, safe_count) };
                return rows
                    .iter()
                    .find(|row| u16::from_be(row.dwLocalPort as u16) == port)
                    .map(|row| row.dwOwningPid);
            }
            let table_ptr = buf.as_ptr().cast::<MIB_UDP6TABLE_OWNER_PID>();
            let count = unsafe { (*table_ptr).dwNumEntries } as usize;
            let safe_count = count.min(max_rows);
            let row_ptr =
                unsafe { std::ptr::addr_of!((*table_ptr).table) }.cast::<MIB_UDP6ROW_OWNER_PID>();
            let rows = unsafe { std::slice::from_raw_parts(row_ptr, safe_count) };
            return rows
                .iter()
                .find(|row| u16::from_be(row.dwLocalPort as u16) == port)
                .map(|row| row.dwOwningPid);
        }
        if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        buf.resize((size as usize).div_ceil(std::mem::size_of::<u32>()), 0);
    }

    None
}

#[cfg(not(windows))]
fn udp_port_owner_pid(_port: u16) -> Option<u32> {
    None
}

/// The PID owning one end of a TCP connection: the row whose
/// local endpoint is `peer_port` and whose remote endpoint is
/// `server_port`. Read from the client's side of the connection,
/// this names the process that connected to a server on
/// `server_port` — how an HTTP server attributes a request to the
/// process that sent it. An established row wins over a leftover
/// one (a closing connection can linger in the table next to its
/// replacement).
pub fn tcp_connection_owner_pid(peer_port: u16, server_port: u16) -> Option<u32> {
    tcp_table_owner_pid(peer_port, server_port)
}

#[cfg(windows)]
fn tcp_table_owner_pid(peer_port: u16, server_port: u16) -> Option<u32> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    // MIB_TCP_STATE_ESTAB in the row's dwState.
    const TCP_STATE_ESTABLISHED: u32 = 5;

    let mut size: u32 = 0;
    let mut buf: Vec<u32> = Vec::new();
    let header_bytes = std::mem::size_of::<u32>();
    let row_bytes = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();

    for _ in 0..4 {
        let ptr: *mut c_void = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        let ret = unsafe {
            GetExtendedTcpTable(
                ptr,
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if ret == NO_ERROR {
            let buf_bytes = buf.len() * std::mem::size_of::<u32>();
            if buf.is_empty() || buf_bytes < header_bytes {
                return None;
            }
            let max_rows = (buf_bytes - header_bytes) / row_bytes;
            let table_ptr = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
            let count = unsafe { (*table_ptr).dwNumEntries } as usize;
            let safe_count = count.min(max_rows);
            let row_ptr =
                unsafe { std::ptr::addr_of!((*table_ptr).table) }.cast::<MIB_TCPROW_OWNER_PID>();
            let rows = unsafe { std::slice::from_raw_parts(row_ptr, safe_count) };
            let matches = rows.iter().filter(|row| {
                u16::from_be(row.dwLocalPort as u16) == peer_port
                    && u16::from_be(row.dwRemotePort as u16) == server_port
            });
            let established = matches
                .clone()
                .find(|row| row.dwState == TCP_STATE_ESTABLISHED);
            return established
                .or_else(|| matches.clone().next())
                .map(|row| row.dwOwningPid);
        }
        if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        buf.resize((size as usize).div_ceil(std::mem::size_of::<u32>()), 0);
    }

    None
}

#[cfg(not(windows))]
fn tcp_table_owner_pid(_peer_port: u16, _server_port: u16) -> Option<u32> {
    None
}
