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
    // of scanning the whole process table.
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_process_specifics(pid, ProcessRefreshKind::new());
    let process_name = sys.process(pid).map(|p| p.name().to_string())?;
    Some(PortOwner {
        pid: pid.as_u32(),
        process_name,
    })
}

#[cfg(windows)]
fn udp_port_owner_pid(port: u16) -> Option<u32> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedUdpTable, MIB_UDPROW_OWNER_PID, MIB_UDPTABLE_OWNER_PID, UDP_TABLE_OWNER_PID,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let mut size: u32 = 0;
    let mut buf: Vec<u32> = Vec::new();
    let header_bytes = std::mem::size_of::<u32>();
    let row_bytes = std::mem::size_of::<MIB_UDPROW_OWNER_PID>();

    for _ in 0..4 {
        let ptr: *mut c_void = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        let ret = unsafe {
            GetExtendedUdpTable(
                ptr,
                &mut size,
                0,
                AF_INET as u32,
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        if ret == NO_ERROR {
            let buf_bytes = buf.len() * std::mem::size_of::<u32>();
            if buf.is_empty() || buf_bytes < header_bytes {
                return None;
            }
            let table_ptr = buf.as_ptr().cast::<MIB_UDPTABLE_OWNER_PID>();
            let count = unsafe { (*table_ptr).dwNumEntries } as usize;
            let max_rows = (buf_bytes - header_bytes) / row_bytes;
            let safe_count = count.min(max_rows);
            let row_ptr =
                unsafe { std::ptr::addr_of!((*table_ptr).table) }.cast::<MIB_UDPROW_OWNER_PID>();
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
