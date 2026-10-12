use hbb_common::{log, tokio::net::UdpSocket};
use std::os::windows::io::AsRawSocket;
use winapi::um::winsock2::{getsockopt, setsockopt, WSAGetLastError, SOCKET_ERROR, SOL_SOCKET, SO_RCVBUF};

// Turbo KCP can flush 1024 packets of 1200 bytes at once. Windows defaults to 64 KiB,
// which can drop that burst before the async reader runs and force retransmissions.
// This buffers a receive burst only; sender queues and congestion policy stay unchanged.
const RECEIVE_BUFFER_BYTES: i32 = 2 * 1024 * 1024;

fn receive_buffer(socket: &UdpSocket) -> std::io::Result<i32> {
    let mut size = 0i32;
    let mut len = std::mem::size_of_val(&size) as i32;
    // The socket remains borrowed and both output pointers cover `len` initialized bytes.
    let result = unsafe {
        getsockopt(socket.as_raw_socket() as _, SOL_SOCKET, SO_RCVBUF,
            &mut size as *mut _ as *mut i8, &mut len)
    };
    if result == SOCKET_ERROR {
        Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
    } else {
        Ok(size)
    }
}

pub(super) fn configure(socket: &UdpSocket) {
    let result = (|| -> std::io::Result<()> {
        if receive_buffer(socket)? >= RECEIVE_BUFFER_BYTES {
            return Ok(());
        }
        // setsockopt copies this integer synchronously; it neither owns nor closes the socket.
        let result = unsafe {
            setsockopt(socket.as_raw_socket() as _, SOL_SOCKET, SO_RCVBUF,
                &RECEIVE_BUFFER_BYTES as *const _ as *const i8,
                std::mem::size_of_val(&RECEIVE_BUFFER_BYTES) as i32)
        };
        if result == SOCKET_ERROR {
            return Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(())
    })();
    if let Err(error) = result {
        log::warn!("KCP receive buffer could not be enlarged: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[hbb_common::tokio::test]
    async fn enlarges_receive_buffer_and_preserves_socket_lifetime() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        configure(&socket);
        assert!(receive_buffer(&socket).unwrap() >= RECEIVE_BUFFER_BYTES);
        configure(&socket);
        peer.send_to(b"still open", socket.local_addr().unwrap()).await.unwrap();
        let mut data = [0; 16];
        let (n, _) = socket.recv_from(&mut data).await.unwrap();
        assert_eq!(&data[..n], b"still open");
    }
}
