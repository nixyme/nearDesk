use hbb_common::{
    anyhow::{anyhow, bail, Context},
    config::{Config, CONNECT_TIMEOUT, READ_TIMEOUT},
    log,
    rendezvous_proto::{rendezvous_message, OnlineRequest, RendezvousMessage},
    socket_client::connect_tcp,
    ResultType, Stream,
};
use std::net::SocketAddrV6;

pub async fn query_online_states<F: FnOnce(Vec<String>, Vec<String>)>(ids: Vec<String>, f: F) {
    if ids.is_empty() {
        return;
    }
    match query(ids).await {
        Ok((online, offline)) => f(online, offline),
        // Only the signaling server can report a peer offline. Let stale observations expire.
        Err(error) => log::debug!("query onlines: {error}"),
    }
}

fn online_endpoint(server: &str) -> ResultType<String> {
    let (host, port) = server
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("Missing rendezvous port"))?;
    if host.is_empty() || (host.contains(':') && server.parse::<SocketAddrV6>().is_err()) {
        bail!("Invalid rendezvous host");
    }
    let port: u16 = port.parse()?;
    if port < 2 {
        bail!("Invalid rendezvous port");
    }
    Ok(format!("{host}:{}", port - 1))
}

async fn query(ids: Vec<String>) -> ResultType<(Vec<String>, Vec<String>)> {
    let (server, _, _) = crate::get_rendezvous_server(READ_TIMEOUT).await;
    let mut stream = connect_tcp(online_endpoint(&server)?, CONNECT_TIMEOUT)
        .await
        .context("Connecting to the peer status service")?;
    request_states(&mut stream, Config::get_id(), ids).await
}

async fn request_states(
    stream: &mut Stream,
    requester: String,
    ids: Vec<String>,
) -> ResultType<(Vec<String>, Vec<String>)> {
    let mut request = RendezvousMessage::new();
    request.set_online_request(OnlineRequest {
        id: requester,
        peers: ids.clone(),
        ..Default::default()
    });
    stream.send(&request).await?;
    for _ in 0..2 {
        let reply = crate::get_next_nonkeyexchange_msg(stream, Some(3000))
            .await
            .ok_or_else(|| anyhow!("No reply from the peer status service"))?;
        if let Some(rendezvous_message::Union::OnlineResponse(response)) = reply.union {
            return decode_states(ids, &response.states);
        }
    }
    bail!("Missing peer status response")
}

fn decode_states(ids: Vec<String>, states: &[u8]) -> ResultType<(Vec<String>, Vec<String>)> {
    if states.len() < ids.len().div_ceil(8) {
        bail!("Incomplete peer status response");
    }
    let mut online = Vec::new();
    let mut offline = Vec::new();
    for (index, id) in ids.into_iter().enumerate() {
        if states[index / 8] & (0x80 >> (index % 8)) != 0 {
            online.push(id);
        } else {
            offline.push(id);
        }
    }
    Ok((online, offline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{
        rendezvous_proto::OnlineResponse,
        tokio::{
            self,
            net::{TcpListener, TcpStream},
        },
    };

    #[test]
    fn status_endpoint_uses_the_adjacent_port_for_all_server_types() {
        for (server, expected) in [
            ("example.test:21116", "example.test:21115"),
            ("127.0.0.1:22000", "127.0.0.1:21999"),
            ("[::1]:21116", "[::1]:21115"),
        ] {
            assert_eq!(online_endpoint(server).unwrap(), expected);
        }
        for server in [
            "",
            ":2",
            "example.test",
            "example.test:1",
            "::1",
            "2001:db8::3",
            "host:65536",
        ] {
            assert!(online_endpoint(server).is_err(), "{server}");
        }
    }

    #[tokio::test]
    async fn truncated_response_then_valid_bitmap_on_the_next_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let client_addr = client.local_addr().unwrap();
        let mut client = Stream::from(client, client_addr);
        let mut server = Stream::from(server, listener.local_addr().unwrap());
        let ids: Vec<_> = (0..10).map(|i| i.to_string()).collect();
        let respond = async {
            for bitmap in [vec![0xff], vec![0x81, 0x40]] {
                let request = crate::get_next_nonkeyexchange_msg(&mut server, Some(3000))
                    .await
                    .unwrap();
                assert!(
                    matches!(request.union, Some(rendezvous_message::Union::OnlineRequest(r)) if r.peers == ids)
                );
                let mut reply = RendezvousMessage::new();
                reply.set_online_response(OnlineResponse {
                    states: bitmap.into(),
                    ..Default::default()
                });
                server.send(&reply).await.unwrap();
            }
        };
        let query = async {
            assert!(request_states(&mut client, "test".into(), ids.clone())
                .await
                .is_err());
            let (on, off) = request_states(&mut client, "test".into(), ids.clone())
                .await
                .unwrap();
            assert_eq!(on, ["0", "7", "9"]);
            assert_eq!(off, ["1", "2", "3", "4", "5", "6", "8"]);
        };
        tokio::join!(respond, query);
    }
}
