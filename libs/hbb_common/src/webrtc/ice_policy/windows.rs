//! Windows ICE interface enumeration. The WebRTC adapter list loses interface names here,
//! merging unrelated adapters; filtering that merged entry would remove every host candidate.

use super::is_tailscale_ipv6;
use std::{
    io, mem,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    ptr,
};
use winapi::{
    shared::{
        winerror::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        ws2def::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN},
        ws2ipdef::SOCKADDR_IN6,
    },
    um::{iphlpapi::GetAdaptersAddresses, iptypes::IP_ADAPTER_ADDRESSES_LH},
};

pub(super) fn tailscale_ips() -> io::Result<Vec<IpAddr>> {
    let mut bytes = 15 * 1024u32;
    for _ in 0..3 {
        if bytes == 0 || bytes > 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid adapter buffer size",
            ));
        }
        // u64 supplies the alignment of IP_ADAPTER_ADDRESSES on both Windows targets.
        let mut storage = vec![0u64; (bytes as usize + 7) / 8];
        let head = storage.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let status =
            unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, 0, ptr::null_mut(), head, &mut bytes) };
        if status == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mut excluded = Vec::new();
        // All pointers below belong to the OS-filled, aligned buffer kept alive by storage.
        unsafe {
            let mut adapter = head;
            while !adapter.is_null() {
                let a = &*adapter;
                let mut ips = Vec::new();
                let mut unicast = a.FirstUnicastAddress;
                while !unicast.is_null() {
                    let address = &(*unicast).Address;
                    let socket = address.lpSockaddr;
                    if !socket.is_null() {
                        match (*socket).sa_family as i32 {
                            AF_INET
                                if address.iSockaddrLength as usize
                                    >= mem::size_of::<SOCKADDR_IN>() =>
                            {
                                let addr = ptr::read_unaligned(socket as *const SOCKADDR_IN);
                                ips.push(IpAddr::V4(Ipv4Addr::from(
                                    addr.sin_addr.S_un.S_addr().to_ne_bytes(),
                                )));
                            }
                            AF_INET6
                                if address.iSockaddrLength as usize
                                    >= mem::size_of::<SOCKADDR_IN6>() =>
                            {
                                let addr = ptr::read_unaligned(socket as *const SOCKADDR_IN6);
                                ips.push(IpAddr::V6(Ipv6Addr::from(*addr.sin6_addr.u.Byte())));
                            }
                            _ => {}
                        }
                    }
                    unicast = (*unicast).Next;
                }
                if adapter_is_tailscale(&wide_name(a.FriendlyName), &wide_name(a.Description), &ips)
                {
                    excluded.extend(ips);
                }
                adapter = a.Next;
            }
        }
        return Ok(excluded);
    }
    Err(io::Error::new(
        io::ErrorKind::Other,
        "adapters changed during enumeration",
    ))
}

fn adapter_is_tailscale(name: &str, description: &str, ips: &[IpAddr]) -> bool {
    name.to_ascii_lowercase().contains("tailscale")
        || description.to_ascii_lowercase().contains("tailscale")
        || ips.iter().copied().any(is_tailscale_ipv6)
}

// GetAdaptersAddresses owns these NUL-terminated UTF-16 strings in the live buffer.
unsafe fn wide_name(value: *const u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let len = (0..2048).take_while(|&i| *value.add(i) != 0).count();
    String::from_utf16_lossy(std::slice::from_raw_parts(value, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_exclusion_keeps_unnamed_physical_cgnat_adapter() {
        let carrier = ["100.117.122.13".parse().unwrap()];
        let overlay = [
            "100.115.186.7".parse().unwrap(),
            "fd7a:115c:a1e0::803b:ba07".parse().unwrap(),
        ];
        assert!(!adapter_is_tailscale("", "Ethernet", &carrier));
        assert!(adapter_is_tailscale("", "", &overlay));
        assert!(adapter_is_tailscale(
            "renamed",
            "Tailscale Tunnel",
            &carrier
        ));
    }

    #[test]
    fn enumerate_real_adapters_without_merging_them() {
        let ips = tailscale_ips().unwrap();
        println!("Excluded local addresses: {:?}", ips);
        // In this regression environment the physical LAN address shares the WebRTC empty
        // interface name with Tailscale. Native enumeration must keep it out of the exclusion.
        assert!(!ips.contains(&"192.168.0.96".parse().unwrap()));
    }
}
