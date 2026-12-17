use super::{connect_tcp, rendezvous_message, secure_tcp, udp_mapping, PunchHoleRequest, Stream, WebRTCStream};
use hbb_common::{anyhow::anyhow, log, tokio, ResultType};
use std::time::Duration;

pub(super) fn arm(connection: &Stream, server: &str, initial: &PunchHoleRequest) {
    let Stream::WebRTC(stream) = connection else { return };
    let Some(mut health) = stream.restart_health() else { return };
    let stream = stream.clone();
    let server = server.to_owned();
    let mut request = initial.clone();
    request.socket_addr_v6.clear();
    request.udp_port = 0;
    request.webrtc_sdp_offer.clear();
    tokio::spawn(async move {
        loop {
            let state = *health.borrow_and_update();
            match state {
                None => break,
                Some(true) => match tokio::time::timeout(Duration::from_secs(9),
                    exchange(&stream, &server, &mut request)).await {
                    Ok(Ok(())) => log::debug!("WebRTC exchanged new ICE credentials"),
                    Ok(Err(error)) => log::debug!("WebRTC ICE restart ended: {error}"),
                    Err(_) => log::debug!("WebRTC ICE restart timed out"),
                },
                Some(false) => {}
            }
            if health.changed().await.is_err() { break; }
        }
    });
}

async fn exchange(stream: &WebRTCStream, server: &str, request: &mut PunchHoleRequest) -> ResultType<()> {
    let mut signal = connect_tcp(server, 3000).await?;
    if !request.licence_key.is_empty() && (!request.token.is_empty() || !request.switch_code.is_empty()) {
        secure_tcp(&mut signal, &request.licence_key).await?;
    }
    let (generation, offer) = stream.create_restart_offer().await?;
    request.webrtc_sdp_offer = offer;
    udp_mapping::send_request(&mut signal, request).await?;
    let message = crate::get_next_nonkeyexchange_msg(&mut signal, Some(5000)).await
        .ok_or_else(|| anyhow!("missing restart reply"))?;
    let answer = match message.union {
        Some(rendezvous_message::Union::RelayResponse(r)) => r.webrtc_sdp_answer,
        Some(rendezvous_message::Union::PunchHoleResponse(p)) => p.webrtc_sdp_answer,
        _ => return Err(anyhow!("unexpected restart reply")),
    };
    stream.finish_restart(generation, &answer).await
}
