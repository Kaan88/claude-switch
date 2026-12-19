//! Only explicit loopback ports. Never ask the Windows port allocator to find a port
//! under a policy that may deny it. A failed bind proves nothing about sending.

use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::time::Duration;

use socket2::{Domain, Socket, Type};

use super::sys::Res;

const DESTINATIONS: std::ops::Range<u16> = 38100..38132;
const SOURCES: std::ops::Range<u16> = 38132..38164;
const LIMIT: Duration = Duration::from_secs(5);

fn bounded<T: Send + 'static>(work: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(work()));
    receive.recv_timeout(LIMIT).map_err(|_| "the network check did not finish in time".to_owned())?
}

fn local(port: u16) -> SocketAddr {
    ([127, 0, 0, 1], port).into()
}

pub fn listen() -> Res<(u16, TcpListener, UdpSocket)> {
    bounded(|| {
        for port in DESTINATIONS {
            let Ok(tcp) = TcpListener::bind(local(port)) else { continue };
            let Ok(udp) = UdpSocket::bind(local(port)) else { continue };
            return Ok((port, tcp, udp));
        }
        Err("no local destination port available for the network check".into())
    })
}

pub fn verify(port: u16) -> Res<()> {
    if !DESTINATIONS.contains(&port) {
        return Err("invalid network check destination".into());
    }
    bounded(move || {
        let at = local(port);
        for source in SOURCES {
            let tcp = Socket::new(Domain::IPV4, Type::STREAM, None).map_err(|e| e.to_string())?;
            if tcp.bind(&local(source).into()).is_err() {
                continue;
            }
            let Ok(udp) = UdpSocket::bind(local(source)) else { continue };
            udp.set_write_timeout(Some(Duration::from_secs(1))).map_err(|e| e.to_string())?;
            refused(tcp.connect_timeout(&at.into(), Duration::from_secs(2)), "TCP")?;
            // A connectionless send can return success even when WFP drops the
            // datagram. Ask for a connected endpoint and require an explicit denial.
            return refused(udp.connect(at).and_then(|()| udp.send(b"x")).map(drop), "UDP");
        }
        Err("no local source port available for the network check".into())
    })
}

fn refused(result: std::io::Result<()>, what: &str) -> Res<()> {
    const WSAEACCES: i32 = 10013;
    match result {
        Err(e) if e.raw_os_error() == Some(WSAEACCES) => Ok(()),
        Err(e) => Err(format!("the network block cannot be checked ({what}: {e})")),
        Ok(()) => Err(format!("Windows did not confirm blocking {what}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_access_denied_counts_as_a_block() {
        assert!(refused(Ok(()), "UDP").is_err());
        for code in [10048, 10060, 10061, 10013] {
            assert_eq!(refused(Err(std::io::Error::from_raw_os_error(code)), "TCP").is_ok(), code == 10013);
        }
        assert!(verify(0).is_err());
    }
}
