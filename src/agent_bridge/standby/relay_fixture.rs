//! Test-only loopback worker. Use real standby tickets and signed greetings
//! without opening any network connection outside the test machine.
use super::*;

const TOKEN: [u8; 32] = [7; 32];

pub(in crate::agent_bridge) fn reserve(id: &str, key: &[u8], port: u16, helper: bool) {
    fs::create_dir_all(dir()).unwrap();
    publish(id, port, &TOKEN, "TCP", key, Some(false), Some(helper)).unwrap();
    assert_eq!(offers_relay(id, key), helper);
}

pub(in crate::agent_bridge) async fn activate(
    listener: TcpListener,
    id: &str,
    key: &[u8],
) -> (Stream, u32) {
    let greeting = preflight::Greeting::new(id, key).unwrap();
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut token = [0; 32];
    socket.read_exact(&mut token).await.unwrap();
    assert_eq!(token, TOKEN);
    preflight::forward_greeting(&mut socket, &greeting.bytes)
        .await
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let mut stream = Stream::from(socket, addr);
    let role = greeting.finish(&mut stream, id, key).await.unwrap();
    (stream, role)
}
