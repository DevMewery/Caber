//! Framing for the first bidirectional QUIC stream and file streams.
#![forbid(unsafe_code)]
use sorcery_proto::codec::{self, Packet};

/// Prefer Quinn's optimized socket. Some Windows network providers lack
/// ancillary packet/ECN options; only those errors warrant plain UDP I/O.
pub fn endpoint(
    addr: std::net::SocketAddr,
    server: Option<quinn::ServerConfig>,
) -> std::io::Result<quinn::Endpoint> {
    let result = match &server {
        Some(config) => quinn::Endpoint::server(config.clone(), addr),
        None => quinn::Endpoint::client(addr),
    };
    #[cfg(windows)]
    if let Err(e) = &result {
        if matches!(e.raw_os_error(), Some(10045 | 10042))
            || e.kind() == std::io::ErrorKind::Unsupported
        {
            return basic_udp::open(addr, server);
        }
    }
    result
}

#[cfg(windows)]
mod basic_udp {
    use quinn::{
        AsyncUdpSocket, Endpoint, ServerConfig, TokioRuntime, UdpPoller,
        udp::{RecvMeta, Transmit},
    };
    use std::{
        io::{self, IoSliceMut},
        net::SocketAddr,
        pin::Pin,
        sync::Arc,
        task::{Context, Poll, ready},
    };
    use tokio::{io::ReadBuf, net::UdpSocket};

    pub fn open(addr: SocketAddr, server: Option<ServerConfig>) -> io::Result<Endpoint> {
        let socket = std::net::UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Endpoint::new_with_abstract_socket(
            Default::default(),
            server,
            Arc::new(Socket(UdpSocket::from_std(socket)?)),
            Arc::new(TokioRuntime),
        )
    }

    #[derive(Debug)]
    struct Socket(UdpSocket);
    type Writable = Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>;
    struct Poller(Arc<Socket>, Option<Writable>);
    impl std::fmt::Debug for Poller {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("UDP writable")
        }
    }
    impl UdpPoller for Poller {
        fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            let future = this.1.get_or_insert_with(|| {
                let socket = this.0.clone();
                Box::pin(async move { socket.0.writable().await })
            });
            let result = ready!(future.as_mut().poll(cx));
            this.1 = None;
            Poll::Ready(result)
        }
    }
    impl AsyncUdpSocket for Socket {
        fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
            Box::pin(Poller(self, None))
        }
        fn local_addr(&self) -> io::Result<SocketAddr> {
            self.0.local_addr()
        }
        fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
            self.0.try_send_to(t.contents, t.destination).map(|_| ())
        }
        fn poll_recv(
            &self,
            cx: &mut Context<'_>,
            bufs: &mut [IoSliceMut<'_>],
            meta: &mut [RecvMeta],
        ) -> Poll<io::Result<usize>> {
            let mut buf = ReadBuf::new(&mut bufs[0]);
            let addr = ready!(self.0.poll_recv_from(cx, &mut buf))?;
            let len = buf.filled().len();
            meta[0] = RecvMeta {
                addr,
                len,
                stride: len,
                ecn: None,
                dst_ip: None,
            };
            Poll::Ready(Ok(1))
        }
    }
}

pub async fn read<T: Packet>(recv: &mut quinn::RecvStream) -> anyhow::Result<T> {
    let mut prefix = [0; codec::PREFIX];
    recv.read_exact(&mut prefix).await?;
    let size = codec::frame_size::<T>(&prefix)?;
    let mut frame = vec![0; size];
    frame[..codec::PREFIX].copy_from_slice(&prefix);
    recv.read_exact(&mut frame[codec::PREFIX..]).await?;
    Ok(codec::decode(&frame)?)
}

pub async fn write<T: Packet>(send: &mut quinn::SendStream, packet: &T) -> anyhow::Result<()> {
    send.write_all(&codec::encode(packet)?).await?;
    Ok(())
}
