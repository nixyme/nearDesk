//! A full send buffer must not stall reverse-direction input or video receipts.
use super::*;
use hbb_common::{
    bytes::Bytes,
    futures::{SinkExt, StreamExt},
};

pub(super) const CHUNK: usize = 32 * 1024;

pub(super) async fn forward(
    local: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    tcp: &mut FramedStream,
) -> ResultType<()> {
    let (mut reader, mut writer) = tokio::io::split(local);
    // Split the existing codec, retaining any bytes read ahead during activation.
    // Each direction exclusively advances its own counter from the parked state.
    let (mut sink, mut source) = (&mut tcp.0).split();
    let mut tx = tcp.2.take();
    let mut rx = tx.clone();
    let timeout = Duration::from_millis(tcp.3);
    let outbound = async {
        let mut buf = vec![0; CHUNK];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            let payload = match &mut tx {
                Some(key) => Bytes::from(key.enc(&buf[..n])),
                None => Bytes::copy_from_slice(&buf[..n]),
            };
            let send = sink.send(payload);
            if timeout.is_zero() {
                send.await?;
            } else {
                tokio::time::timeout(timeout, send).await??;
            }
        }
    };
    let inbound = async {
        while let Some(frame) = source.next().await {
            let mut bytes = frame?;
            if let Some(key) = &mut rx {
                key.dec(&mut bytes)?;
            }
            if bytes.is_empty() || bytes.len() > CHUNK {
                bail!("unexpected peer frame");
            }
            writer.write_all(&bytes).await?;
        }
        Ok(())
    };
    // One outstanding record each way. EOF or failure tears down both halves,
    // including any partial encrypted write. Neither half is ever reused.
    tokio::select! { result = outbound => result, result = inbound => result }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::sodiumoxide::crypto::secretbox;
    use tokio::io::duplex;

    #[tokio::test]
    async fn input_and_receipts_cross_a_blocked_video_write_in_either_direction() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let addr = "127.0.0.1:1".parse().unwrap();
            let (a, b) = duplex(128);
            let mut outer = FramedStream::from(a, addr);
            let mut peer = FramedStream::from(b, addr);
            let (tx, rx) = (secretbox::gen_key(), secretbox::gen_key());
            outer.set_session_keys(rx.clone(), tx.clone());
            peer.set_session_keys(tx, rx);
            outer.send_raw(READY.to_vec()).await.unwrap();
            assert_eq!(peer.next().await.unwrap().unwrap().as_ref(), READY);
            peer.send_raw(OPEN.to_vec()).await.unwrap();
            assert_eq!(outer.next().await.unwrap().unwrap().as_ref(), OPEN);

            let (mut app, local) = duplex(128);
            let pump = tokio::spawn(bridge(local, Stream::Tcp(outer)));
            // The encrypted record exceeds the wire buffer. A second local write
            // proves that the bridge has consumed the first one.
            app.write_all(&[7; 128]).await.unwrap();
            app.write_all(&[8; 128]).await.unwrap();
            peer.send_raw(b"key".to_vec()).await.unwrap();
            let mut key = [0; 3];
            app.read_exact(&mut key).await.unwrap();
            assert_eq!(&key, b"key");
            for byte in [7, 8] {
                assert_eq!(peer.next().await.unwrap().unwrap().as_ref(), &[byte; 128]);
            }
            // Reverse the pressure. The complete record must have been read
            // before send_raw returns, but it cannot fit in the local buffer.
            peer.send_raw(vec![9; 512]).await.unwrap();
            app.write_all(b"ack").await.unwrap();
            assert_eq!(peer.next().await.unwrap().unwrap().as_ref(), b"ack");
            let mut picture = [0; 512];
            app.read_exact(&mut picture).await.unwrap();
            assert_eq!(picture, [9; 512]);
            drop(app);
            pump.await.unwrap();
        })
        .await
        .unwrap();
    }
}
