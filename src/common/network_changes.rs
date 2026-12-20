use std::{io, sync::{mpsc, OnceLock}, time::Duration};

pub(super) fn start() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        if let Err(error) = register(tx) {
            hbb_common::log::warn!("Network change notifications unavailable: {error}");
            return;
        }
        let worker = std::thread::Builder::new().name("network-changes".into()).spawn(move || {
            while rx.recv().is_ok() {
                super::ipv6_probe::invalidate();
                crate::client::connection_status::network_changed();
                // Windows and Netlink report one interface transition as several rows.
                let deadline = std::time::Instant::now() + Duration::from_millis(250);
                while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
                    if rx.recv_timeout(left).is_err() { break; }
                }
                super::test_nat_type();
                crate::RendezvousMediator::restart();
            }
        });
        if let Err(error) = worker { hbb_common::log::warn!("Network notification worker: {error}"); }
    });
}

#[cfg(windows)]
fn register(tx: mpsc::SyncSender<()>) -> io::Result<()> {
    use std::ptr::null_mut;
    use winapi::shared::{netioapi::*, ntdef::PVOID, ws2def::AF_UNSPEC};
    static EVENTS: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    fn signal() { if let Some(tx) = EVENTS.get() { let _ = tx.try_send(()); } }
    unsafe extern "system" fn address(_: PVOID, _: PMIB_UNICASTIPADDRESS_ROW, _: MIB_NOTIFICATION_TYPE) { signal(); }
    unsafe extern "system" fn route(_: PVOID, _: PMIB_IPFORWARD_ROW2, _: MIB_NOTIFICATION_TYPE) { signal(); }
    let _ = EVENTS.set(tx);
    // The callbacks and sender live until process exit. Neither touches a transient OS row.
    let (mut addresses, mut routes) = (null_mut(), null_mut());
    unsafe {
        let rc = NotifyUnicastIpAddressChange(AF_UNSPEC as _, Some(address), null_mut(), 0, &mut addresses);
        if rc != 0 { return Err(io::Error::from_raw_os_error(rc as _)); }
        let rc = NotifyRouteChange2(AF_UNSPEC as _, Some(route), null_mut(), 0, &mut routes);
        if rc != 0 {
            CancelMibChangeNotify2(addresses);
            return Err(io::Error::from_raw_os_error(rc as _));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn register(tx: mpsc::SyncSender<()>) -> io::Result<()> {
    use hbb_common::libc;
    use std::{io::Read, os::fd::{AsRawFd, FromRawFd}};
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    let mut socket = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as _;
    address.nl_groups = (libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV6_IFADDR |
        libc::RTMGRP_IPV4_ROUTE | libc::RTMGRP_IPV6_ROUTE) as _;
    let rc = unsafe { libc::bind(socket.as_raw_fd(), &address as *const _ as _, std::mem::size_of_val(&address) as _) };
    if rc < 0 { return Err(io::Error::last_os_error()); }
    std::thread::Builder::new().name("route-netlink".into()).spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match socket.read(&mut buffer) {
                Ok(0) => break,
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => (),
                Err(e) => { hbb_common::log::warn!("Network event stream closed: {e}"); break; }
            }
            if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(()) { break; }
        }
    })?;
    Ok(())
}
