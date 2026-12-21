use std::{
    ffi::c_void,
    io, mem,
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6},
};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
    },
};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;

pub fn connections(pid: u32) -> Result<Vec<String>> {
    let mut result = Vec::new();
    collect::<MIB_TCPROW_OWNER_PID>(pid, AF_INET, tcp_table, &mut result)?;
    collect::<MIB_TCP6ROW_OWNER_PID>(pid, AF_INET6, tcp_table, &mut result)?;
    collect::<MIB_UDPROW_OWNER_PID>(pid, AF_INET, udp_table, &mut result)?;
    collect::<MIB_UDP6ROW_OWNER_PID>(pid, AF_INET6, udp_table, &mut result)?;
    Ok(result)
}

fn tcp_table(address: *mut c_void, size: &mut u32, family: u32) -> u32 {
    unsafe { GetExtendedTcpTable(address, size, 0, family, TCP_TABLE_OWNER_PID_ALL, 0) }
}

fn udp_table(address: *mut c_void, size: &mut u32, family: u32) -> u32 {
    unsafe { GetExtendedUdpTable(address, size, 0, family, UDP_TABLE_OWNER_PID, 0) }
}

fn collect<Row: OwnerRow>(
    pid: u32,
    family: u32,
    read_table: fn(*mut c_void, &mut u32, u32) -> u32,
    output: &mut Vec<String>,
) -> Result<()> {
    let mut size = 0;
    let status = read_table(std::ptr::null_mut(), &mut size, family);
    if status != ERROR_INSUFFICIENT_BUFFER {
        return Err(io::Error::from_raw_os_error(status as i32))
            .context("Не удалось измерить сетевую таблицу");
    }
    for _ in 0..4 {
        ensure!(size <= 64 * 1024 * 1024, "Сетевая таблица слишком велика");
        let mut buffer = vec![0u32; (size as usize).div_ceil(mem::size_of::<u32>())];
        let status = read_table(buffer.as_mut_ptr().cast(), &mut size, family);
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32))
                .context("Не удалось прочитать сетевую таблицу");
        }

        // All four Windows table layouts start with a u32 count followed by 4-byte aligned POD rows.
        let (count, data) = buffer
            .split_first()
            .context("Пустая сетевая таблица Windows")?;
        let count = *count as usize;
        ensure!(
            count <= mem::size_of_val(data) / mem::size_of::<Row>(),
            "Некорректный размер сетевой таблицы"
        );
        let rows = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<Row>(), count) };
        output.extend(
            rows.iter()
                .filter(|row| row.pid() == pid)
                .map(OwnerRow::display),
        );
        return Ok(());
    }
    bail!("Таблица сети менялась во время чтения. Повторите обновление.")
}

trait OwnerRow: Copy {
    fn pid(&self) -> u32;
    fn display(&self) -> String;
}

fn address_v4(address: u32, port: u32) -> SocketAddrV4 {
    SocketAddrV4::new(
        Ipv4Addr::from(address.to_ne_bytes()),
        u16::from_be(port as u16),
    )
}

fn address_v6(address: [u8; 16], port: u32, scope: u32) -> SocketAddrV6 {
    SocketAddrV6::new(Ipv6Addr::from(address), u16::from_be(port as u16), 0, scope)
}

fn tcp_state(state: u32) -> &'static str {
    match state {
        1 => "CLOSED",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RECEIVED",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT_1",
        7 => "FIN_WAIT_2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        12 => "DELETE_TCB",
        _ => "UNKNOWN",
    }
}

impl OwnerRow for MIB_TCPROW_OWNER_PID {
    fn pid(&self) -> u32 {
        self.dwOwningPid
    }
    fn display(&self) -> String {
        format!(
            "TCP {} → {} {}",
            address_v4(self.dwLocalAddr, self.dwLocalPort),
            address_v4(self.dwRemoteAddr, self.dwRemotePort),
            tcp_state(self.dwState)
        )
    }
}

impl OwnerRow for MIB_TCP6ROW_OWNER_PID {
    fn pid(&self) -> u32 {
        self.dwOwningPid
    }
    fn display(&self) -> String {
        format!(
            "TCP {} → {} {}",
            address_v6(self.ucLocalAddr, self.dwLocalPort, self.dwLocalScopeId),
            address_v6(self.ucRemoteAddr, self.dwRemotePort, self.dwRemoteScopeId),
            tcp_state(self.dwState)
        )
    }
}

impl OwnerRow for MIB_UDPROW_OWNER_PID {
    fn pid(&self) -> u32 {
        self.dwOwningPid
    }
    fn display(&self) -> String {
        format!("UDP {}", address_v4(self.dwLocalAddr, self.dwLocalPort))
    }
}

impl OwnerRow for MIB_UDP6ROW_OWNER_PID {
    fn pid(&self) -> u32 {
        self.dwOwningPid
    }
    fn display(&self) -> String {
        format!(
            "UDP {}",
            address_v6(self.ucLocalAddr, self.dwLocalPort, self.dwLocalScopeId)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_windows_network_addresses() {
        let local = address_v4(
            u32::from_ne_bytes([127, 0, 0, 1]),
            u32::from(8080u16.to_be()),
        );
        assert_eq!(local.to_string(), "127.0.0.1:8080");
        assert_eq!(tcp_state(5), "ESTABLISHED");
    }

    #[test]
    #[ignore = "requires Windows to expose local socket tables to the test process"]
    fn reads_a_real_local_tcp_listener() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let sockets = connections(std::process::id())?;
        assert!(sockets.iter().any(|row| row.contains(&address)));
        Ok(())
    }
}
