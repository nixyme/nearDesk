//! Opt-in for a Mac where rendezvous uses Wi-Fi/Ethernet but return traffic
//! would use a tunnel. Binding a source address alone does not scope a Darwin route.
use base::config::keys::OPTION_ALLOW_MAC_PUNCH_INTERFACE;
pub(super) use hbb_common::socket_client::bind_ipv4_interface as apply;
use hbb_common::{
    config::{use_ws, Config, LocalConfig},
    log, socket_client, timeout,
    tokio::{net::TcpSocket, task},
    ResultType, Stream,
};
use std::net::{IpAddr, SocketAddr, UdpSocket};

fn source(target: SocketAddr) -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(target).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn select_interface(
    peer: SocketAddr,
    signal: SocketAddr,
    local: Option<SocketAddr>,
) -> Option<u32> {
    // The UI writes this local preference in a different process.
    if LocalConfig::get_option_from_file(OPTION_ALLOW_MAC_PUNCH_INTERFACE) != "Y" {
        return None;
    }
    let signal_ip = source(signal)?;
    if local.is_some_and(|addr| addr.ip() != signal_ip) {
        return None;
    }
    let peer_ip = source(peer)?;
    if peer_ip == signal_ip {
        return None;
    }
    let interfaces = default_net::get_interfaces();
    let owner = |ip| {
        interfaces.iter().find(|nic| {
            nic.ipv4
                .iter()
                .any(|network| IpAddr::V4(network.addr) == ip)
        })
    };
    let nic = owner(signal_ip)?;
    if nic.index == 0 || !nic.name.starts_with("en") || !owner(peer_ip)?.name.starts_with("utun") {
        return None;
    }
    log::info!("Mac public punch follows rendezvous on {}", nic.name);
    Some(nic.index)
}

pub(super) async fn interface(peer: SocketAddr, local: Option<SocketAddr>) -> Option<u32> {
    if !crate::common::udp_candidates::needs_candidate_search(peer)
        || !crate::connection_policy::usable_direct_ip(peer.ip())
        || Config::is_proxy()
        || use_ws()
    {
        return None;
    }
    let server = Config::get_rendezvous_server();
    if !crate::connection_policy::has_direct_signaling(&server) {
        return None;
    }
    let signal = server.parse().ok()?;
    match task::spawn_blocking(move || select_interface(peer, signal, local)).await {
        Ok(index) => index,
        Err(err) => {
            log::warn!("Cannot resolve Mac punch interface: {err}");
            None
        }
    }
}

pub(super) async fn connect(
    peer: SocketAddr,
    local: SocketAddr,
    interface: Option<u32>,
    ms: u64,
) -> ResultType<Stream> {
    let Some(index) = interface else {
        return socket_client::connect_tcp_local(peer, Some(local), ms).await;
    };
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    apply(&socket, index)?;
    socket.bind(local)?;
    let stream = timeout(ms, socket.connect(peer)).await??;
    stream.set_nodelay(true)?;
    Ok(Stream::from(stream, local))
}
