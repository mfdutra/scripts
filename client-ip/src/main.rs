//! Tiny TCP server: on each accepted connection, write the client's IP
//! address in binary (4 bytes for IPv4, 16 bytes for IPv6) and close.
//!
//! Usage: client-ip [PORT]   (default 7777)
//!
//! Listens on a dual-stack [::] socket, so IPv4 clients arrive as
//! IPv4-mapped IPv6 addresses (::ffff:a.b.c.d); those are converted back
//! to plain 4-byte IPv4.

use std::io::Write;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};

use socket2::{Domain, Socket, Type};

const DEFAULT_PORT: u16 = 7777;

fn ip_bytes(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

fn dual_stack_listener(port: u16) -> std::io::Result<TcpListener> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    socket.set_only_v6(false)?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port).into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

fn handle(mut stream: TcpStream) -> std::io::Result<()> {
    let peer = stream.peer_addr()?;
    stream.write_all(&ip_bytes(peer.ip()))?;
    // Dropping the stream closes the connection.
    Ok(())
}

fn main() -> std::io::Result<()> {
    let port = std::env::args()
        .nth(1)
        .map(|p| p.parse::<u16>().expect("PORT must be a number 0-65535"))
        .unwrap_or(DEFAULT_PORT);

    let listener = dual_stack_listener(port)?;
    eprintln!("listening on [::]:{port}");

    listener
        .incoming()
        .filter_map(|conn| conn.map_err(|e| eprintln!("accept error: {e}")).ok())
        .for_each(|stream| {
            if let Err(e) = handle(stream) {
                eprintln!("client error: {e}");
            }
        });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_is_4_bytes() {
        assert_eq!(ip_bytes("192.0.2.1".parse().unwrap()), vec![192, 0, 2, 1]);
    }

    #[test]
    fn mapped_ipv4_is_4_bytes() {
        assert_eq!(ip_bytes("::ffff:192.0.2.1".parse().unwrap()), vec![192, 0, 2, 1]);
    }

    #[test]
    fn ipv6_is_16_bytes() {
        let b = ip_bytes("2001:db8::1".parse().unwrap());
        assert_eq!(b.len(), 16);
        assert_eq!(&b[..4], &[0x20, 0x01, 0x0d, 0xb8]);
        assert_eq!(b[15], 1);
    }
}
