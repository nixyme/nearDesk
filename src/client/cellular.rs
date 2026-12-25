//! One interface per iOS ID dial, including both simultaneous signaling requests.
use base::config::keys::OPTION_ALLOW_IOS_CELLULAR_PUNCH;
pub(super) use hbb_common::socket_client::bind_ipv4_interface as bind;
use hbb_common::{
    config::{use_ws, Config, LocalConfig},
    log, timeout,
    tokio::{net::TcpSocket, task},
    ResultType, Stream,
};
use std::{ffi::CStr, io, net::SocketAddr};

fn cellular_index() -> io::Result<Option<u32>> {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs owns the list and its strings until freeifaddrs below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut current = head;
    let mut index = None;
    while !current.is_null() {
        let addr = unsafe { &*current };
        current = addr.ifa_next;
        if addr.ifa_flags & libc::IFF_UP as u32 == 0
            || addr.ifa_addr.is_null()
            || addr.ifa_name.is_null()
        {
            continue;
        }
        let family = unsafe { (*addr.ifa_addr).sa_family as i32 };
        if !matches!(family, libc::AF_INET | libc::AF_INET6) {
            continue;
        }
        let name = unsafe { CStr::from_ptr(addr.ifa_name) }.to_bytes();
        if name == b"en0" {
            index = None;
            break;
        }
        if name == b"pdp_ip0" && family == libc::AF_INET {
            let id = unsafe { libc::if_nametoindex(addr.ifa_name) };
            index = (id != 0).then_some(id);
        }
    }
    unsafe { libc::freeifaddrs(head) };
    Ok(index)
}

pub(super) async fn select(peer: &str, server: &str) -> Option<u32> {
    if peer.is_empty()
        || !peer.bytes().all(|b| b.is_ascii_digit())
        || !crate::connection_policy::has_direct_signaling(server)
        || Config::is_proxy()
        || use_ws()
        || LocalConfig::get_option(OPTION_ALLOW_IOS_CELLULAR_PUNCH) != "Y"
    {
        return None;
    }
    match task::spawn_blocking(cellular_index).await {
        Ok(Ok(index)) => {
            log::info!("iOS cellular punch available: {}", index.is_some());
            index
        }
        result => {
            log::warn!("Cannot select cellular interface: {result:?}");
            None
        }
    }
}

pub(super) async fn connect(
    peer: SocketAddr,
    local: Option<SocketAddr>,
    index: u32,
    ms: u64,
) -> ResultType<Stream> {
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    bind(&socket, index)?;
    if let Some(local) = local {
        socket.bind(local)?;
    }
    let stream = timeout(ms, socket.connect(peer)).await??;
    stream.set_nodelay(true)?;
    let local = stream.local_addr()?;
    Ok(Stream::from(stream, local))
}
