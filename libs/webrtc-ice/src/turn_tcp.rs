//! RFC 8656 section 12.4: TURN over a stream carries STUN and padded ChannelData.
use async_trait::async_trait;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpStream,
    },
    sync::Mutex,
    time::timeout,
};
use util::{Conn, Result};

struct TurnTcp {
    peer: SocketAddr,
    local: SocketAddr,
    reader: Mutex<OwnedReadHalf>,
    writer: Mutex<OwnedWriteHalf>,
}

pub(crate) async fn open(peer: SocketAddr) -> io::Result<Arc<dyn Conn + Send + Sync>> {
    let stream = timeout(Duration::from_secs(5), TcpStream::connect(peer)).await??;
    stream.set_nodelay(true)?;
    let local = stream.local_addr()?;
    let (reader, writer) = stream.into_split();
    Ok(Arc::new(TurnTcp {
        peer,
        local,
        reader: Mutex::new(reader),
        writer: Mutex::new(writer),
    }))
}

fn frame_len(header: &[u8]) -> io::Result<usize> {
    let len = u16::from_be_bytes([header[2], header[3]]) as usize;
    match header[0] >> 6 {
        0 if len % 4 == 0 => Ok(20 + len),
        1 => Ok(4 + len),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[async_trait]
impl Conn for TurnTcp {
    async fn connect(&self, addr: SocketAddr) -> Result<()> {
        if addr != self.peer {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        Ok(())
    }

    async fn recv(&self, buf: &mut [u8]) -> Result<usize> {
        let mut reader = self.reader.lock().await;
        let header = buf
            .get_mut(..4)
            .ok_or(io::ErrorKind::InvalidInput)
            .map_err(io::Error::from)?;
        reader.read_exact(header).await?;
        let len = frame_len(header)?;
        if len > buf.len() {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        reader.read_exact(&mut buf[4..len]).await?;
        let padding = (4 - len % 4) % 4;
        if padding > 0 {
            reader.read_exact(&mut [0; 3][..padding]).await?;
        }
        Ok(len)
    }

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        Ok((self.recv(buf).await?, self.peer))
    }

    async fn send(&self, buf: &[u8]) -> Result<usize> {
        if buf.len() < 4 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
        }
        let len = frame_len(buf)?;
        let padded = (len + 3) & !3;
        if buf.len() != len && buf.len() != padded {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        let mut writer = self.writer.lock().await;
        writer.write_all(buf).await?;
        writer.write_all(&[0; 3][..padded - buf.len()]).await?;
        Ok(buf.len())
    }

    async fn send_to(&self, buf: &[u8], target: SocketAddr) -> Result<usize> {
        self.connect(target).await?;
        self.send(buf).await
    }
    fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.local)
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        Some(self.peer)
    }
    async fn close(&self) -> Result<()> {
        self.writer.lock().await.shutdown().await?;
        Ok(())
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}
