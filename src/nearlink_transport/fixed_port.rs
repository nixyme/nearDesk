use hbb_common::{
    log,
    socket2::{Domain, Protocol, Socket, Type},
};
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
};

pub(super) fn bind(peer: &SocketAddr, port: u16) -> io::Result<UdpSocket> {
    if peer.is_ipv4() {
        return UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port));
    }
    // A dual-stack wildcard would also take the IPv4 worker's port on Windows.
    let socket = Socket::new(Domain::ipv6(), Type::dgram(), Some(Protocol::udp()))?;
    socket.set_only_v6(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    Ok(socket.into_udp_socket())
}

pub(super) fn bind_caller(peer: &SocketAddr, preferred: u16) -> io::Result<UdpSocket> {
    match bind(peer, preferred) {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            let socket = bind(peer, 0)?;
            log::debug!(
                "nearLink: source port {preferred} is in use, dialling from an ephemeral port"
            );
            Ok(socket)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::nearlink_engine::{Identity, Link};
    use std::{net::IpAddr, thread, time::Duration};

    fn open_pair(caller: UdpSocket, listener: UdpSocket, advertised: SocketAddr) -> (Link, Link) {
        let endpoint = listener.local_addr().unwrap();
        let local = Identity::generate();
        let remote = Identity::generate();
        let budget = Duration::from_secs(4);
        thread::scope(|scope| {
            let dial = scope.spawn(|| Link::connect(caller, endpoint, &local, budget));
            let accepted =
                Link::accept_with_probe(listener, &remote, budget, &[advertised], &|| false)
                    .unwrap();
            let connected = dial.join().unwrap().unwrap();
            assert_eq!(connected.peer_identity(), remote.public_key());
            assert_eq!(accepted.peer_identity(), local.public_key());
            (connected, accepted)
        })
    }

    fn concurrent_callers(ip: IpAddr) {
        let listener = UdpSocket::bind((ip, 0)).unwrap();
        let endpoint = listener.local_addr().unwrap();
        let first = bind_caller(&endpoint, 0).unwrap();
        let preferred = first.local_addr().unwrap().port();
        let advertised = SocketAddr::new(ip, preferred);
        let first_pair = open_pair(first, listener, advertised);

        let other_listener = UdpSocket::bind((ip, 0)).unwrap();
        let other_endpoint = other_listener.local_addr().unwrap();
        assert_eq!(
            bind(&other_endpoint, preferred).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        let second = bind_caller(&other_endpoint, preferred).unwrap();
        assert_ne!(second.local_addr().unwrap().port(), preferred);
        let second_pair = open_pair(second, other_listener, advertised);

        for ((caller, receiver), payload) in [
            (&first_pair, b"first".as_slice()),
            (&second_pair, b"second"),
        ] {
            caller.send(payload).unwrap();
            assert_eq!(
                receiver.recv(Duration::from_secs(2)).unwrap().as_deref(),
                Some(payload)
            );
            receiver.send(payload).unwrap();
            assert_eq!(
                caller.recv(Duration::from_secs(2)).unwrap().as_deref(),
                Some(payload)
            );
        }
        drop(first_pair);
        assert_eq!(
            bind_caller(&endpoint, preferred)
                .unwrap()
                .local_addr()
                .unwrap()
                .port(),
            preferred
        );
    }

    #[test]
    fn ipv4_caller_can_connect_while_another_session_holds_its_port() {
        concurrent_callers(Ipv4Addr::LOCALHOST.into());
    }

    #[test]
    fn ipv6_caller_can_connect_while_another_session_holds_its_port() {
        concurrent_callers(Ipv6Addr::LOCALHOST.into());
    }
}
