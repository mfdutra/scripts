//! Client for the client-ip server: connects, reads the 4- or 16-byte
//! binary address the server sends back, and prints it as text.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

const TIMEOUT: Duration = Duration::from_secs(5);

/// Ask a client-ip server which address it sees you connecting from.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Server hostname or IP address
    server: String,

    /// Server TCP port
    #[arg(default_value_t = 7777)]
    port: u16,

    /// Connect over IPv4 only
    #[arg(short = '4', conflicts_with = "ipv6")]
    ipv4: bool,

    /// Connect over IPv6 only
    #[arg(short = '6')]
    ipv6: bool,
}

fn parse_reply(bytes: &[u8]) -> Result<IpAddr, String> {
    <[u8; 4]>::try_from(bytes)
        .map(|b| IpAddr::V4(Ipv4Addr::from(b)))
        .or_else(|_| <[u8; 16]>::try_from(bytes).map(|b| IpAddr::V6(Ipv6Addr::from(b))))
        .map_err(|_| format!("unexpected reply of {} bytes", bytes.len()))
}

fn resolve(args: &Args) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = (args.server.as_str(), args.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}: {e}", args.server))?
        .filter(|a| (!args.ipv4 || a.is_ipv4()) && (!args.ipv6 || a.is_ipv6()))
        .collect();

    if addrs.is_empty() {
        let family = if args.ipv4 { "IPv4 " } else if args.ipv6 { "IPv6 " } else { "" };
        Err(format!("no {family}address found for {}", args.server))
    } else {
        Ok(addrs)
    }
}

fn connect(addrs: &[SocketAddr]) -> Result<TcpStream, String> {
    // Try each resolved address in the order the OS returned them, stopping
    // at the first that connects.
    let mut errs = Vec::new();
    addrs
        .iter()
        .find_map(|a| {
            TcpStream::connect_timeout(a, TIMEOUT)
                .map_err(|e| errs.push(format!("{a}: {e}")))
                .ok()
        })
        .ok_or_else(|| format!("cannot connect: {}", errs.join("; ")))
}

fn run(args: &Args) -> Result<IpAddr, String> {
    let stream = connect(&resolve(args)?)?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .map_err(|e| e.to_string())?;

    let mut reply = Vec::with_capacity(16);
    stream
        .take(17)
        .read_to_end(&mut reply)
        .map_err(|e| format!("read failed: {e}"))?;

    parse_reply(&reply)
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(ip) => {
            println!("{ip}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("myip: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv4() {
        assert_eq!(parse_reply(&[192, 0, 2, 1]), Ok("192.0.2.1".parse().unwrap()));
    }

    #[test]
    fn parses_ipv6() {
        let b: [u8; 16] = "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets();
        assert_eq!(parse_reply(&b), Ok("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn rejects_other_lengths() {
        assert!(parse_reply(&[]).is_err());
        assert!(parse_reply(&[1, 2, 3]).is_err());
        assert!(parse_reply(&[0; 17]).is_err());
    }
}
