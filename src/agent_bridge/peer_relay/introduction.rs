//! A relays the introduction. C can verify a first-time caller without trusting
//! a key chosen by A. The ordinary service signs ID/key pairs, including in a
//! response where there is no usable direct transport. Never use that address.
use super::*;
use hbb_common::{
    rendezvous_proto::{rendezvous_message::Union, PunchHoleRequest, RendezvousMessage},
    socket_client::connect_tcp,
};

pub(super) async fn origin_key(id: &str) -> ResultType<(Vec<u8>, bool)> {
    if let Some(key) = ssh_trust::service_peer_key(id) {
        return Ok((key, true));
    }
    if config::is_incoming_only() || !receiving() {
        bail!("unregistered controller");
    }
    let root = crate::get_key(true).await;
    let server = Config::get_rendezvous_server();
    let mut socket = connect_tcp(server, 3000).await?;
    let mut request = RendezvousMessage::new();
    request.set_punch_hole_request(PunchHoleRequest {
        id: id.into(),
        licence_key: root.clone(),
        version: crate::VERSION.to_string(),
        ..Default::default()
    });
    socket.send(&request).await?;
    let reply = crate::get_next_nonkeyexchange_msg(&mut socket, Some(3000))
        .await
        .ok_or_else(|| anyhow!("no signed controller identity"))?;
    verify(id, reply, &root).map(|key| (key, false))
}

pub(super) fn verify(id: &str, reply: RendezvousMessage, root: &str) -> ResultType<Vec<u8>> {
    let signed = match &reply.union {
        Some(Union::PunchHoleResponse(reply))
            if !reply.socket_addr.is_empty() && reply.other_failure.is_empty() =>
        {
            reply.pk.as_ref()
        }
        Some(Union::RelayResponse(reply)) => reply.pk(),
        _ => bail!("unavailable controller identity"),
    };
    crate::nearlink_transport::mapped_udp::peer_key(id, signed, root)
        .map(|key| key.to_vec())
        .ok_or_else(|| anyhow!("invalid signed controller identity"))
}
