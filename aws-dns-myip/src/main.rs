//! Update a Route 53 hostname with this machine's public IPv4 and IPv6
//! addresses, as reported by a client-ip server (see ../client-ip).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_config::BehaviorVersion;
use aws_config::meta::region::RegionProviderChain;
use aws_sdk_route53::Client;
use aws_sdk_route53::error::DisplayErrorContext;
use aws_sdk_route53::types::{
    Change, ChangeAction, ChangeBatch, ResourceRecord, ResourceRecordSet, RrType,
};
use clap::Parser;
use futures::future::{join_all, try_join_all};
use log::{LevelFilter, debug, error, info, warn};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(5);

/// Set a Route 53 hostname's A and AAAA records to the public addresses a
/// client-ip server sees you connecting from.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Hostname to update, e.g. home.example.com
    hostname: String,

    /// Route 53 hosted zone ID that contains the hostname
    #[arg(short, long)]
    zone_id: String,

    /// client-ip server hostname or IP address
    #[arg(short, long)]
    server: String,

    /// client-ip server TCP port
    #[arg(short, long, default_value_t = 7777)]
    port: u16,

    /// TTL in seconds for the records
    #[arg(short, long, default_value_t = 300)]
    ttl: i64,

    /// AWS profile from ~/.aws to use (default: AWS_PROFILE or "default")
    #[arg(long)]
    profile: Option<String>,

    /// Only update the A record
    #[arg(short = '4', conflicts_with = "ipv6_only")]
    ipv4_only: bool,

    /// Only update the AAAA record
    #[arg(short = '6')]
    ipv6_only: bool,

    /// Show what would change without touching Route 53
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Also log when nothing changed and other details
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Family {
    V4,
    V6,
}

impl Family {
    fn rr_type(self) -> RrType {
        match self {
            Family::V4 => RrType::A,
            Family::V6 => RrType::Aaaa,
        }
    }

    fn matches(self, addr: &SocketAddr) -> bool {
        match self {
            Family::V4 => addr.is_ipv4(),
            Family::V6 => addr.is_ipv6(),
        }
    }
}

// ---------------------------------------------------------------- client-ip

fn parse_reply(bytes: &[u8]) -> Result<IpAddr> {
    <[u8; 4]>::try_from(bytes)
        .map(|b| IpAddr::V4(Ipv4Addr::from(b)))
        .or_else(|_| <[u8; 16]>::try_from(bytes).map(|b| IpAddr::V6(Ipv6Addr::from(b))))
        .map_err(|_| anyhow!("unexpected reply of {} bytes", bytes.len()))
}

async fn connect(addrs: &[SocketAddr]) -> Result<TcpStream> {
    // Try each resolved address in order, stopping at the first that connects.
    let mut errs = Vec::new();
    for a in addrs {
        match timeout(TIMEOUT, TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => errs.push(format!("{a}: {e}")),
            Err(_) => errs.push(format!("{a}: timed out")),
        }
    }
    bail!("cannot connect: {}", errs.join("; "))
}

/// Ask the client-ip server, over the given address family, which address
/// it sees us connecting from.
async fn public_ip(server: &str, port: u16, family: Family) -> Result<IpAddr> {
    let addrs: Vec<SocketAddr> = lookup_host((server, port))
        .await
        .with_context(|| format!("cannot resolve {server}"))?
        .filter(|a| family.matches(a))
        .collect();
    if addrs.is_empty() {
        bail!("no {family:?} address found for {server}");
    }

    let mut reply = Vec::with_capacity(16);
    timeout(TIMEOUT, async {
        connect(&addrs).await?.take(17).read_to_end(&mut reply).await?;
        anyhow::Ok(())
    })
    .await
    .map_err(|_| anyhow!("read timed out"))??;

    let ip = parse_reply(&reply)?;
    match (family, ip) {
        (Family::V4, IpAddr::V4(_)) | (Family::V6, IpAddr::V6(_)) => Ok(ip),
        _ => bail!("server returned {ip} over {family:?}"),
    }
}

// ---------------------------------------------------------------- Route 53

/// Route 53 returns names fully qualified and lowercased.
fn normalize(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// The current values and TTL of `hostname`'s record of `rr_type`, if any.
async fn current_record(
    r53: &Client,
    zone_id: &str,
    hostname: &str,
    rr_type: RrType,
) -> Result<Option<(Vec<String>, Option<i64>)>> {
    let out = r53
        .list_resource_record_sets()
        .hosted_zone_id(zone_id)
        .start_record_name(hostname)
        .start_record_type(rr_type.clone())
        .max_items(1)
        .send()
        .await
        .map_err(|e| anyhow!("{}", DisplayErrorContext(e)))
        .with_context(|| format!("cannot list records in zone {zone_id}"))?;

    Ok(out
        .resource_record_sets()
        .iter()
        .find(|r| normalize(r.name()) == normalize(hostname) && *r.r#type() == rr_type)
        .map(|r| {
            let values = r.resource_records().iter().map(|v| v.value().to_owned()).collect();
            (values, r.ttl())
        }))
}

fn upsert(hostname: &str, rr_type: RrType, ip: IpAddr, ttl: i64) -> Result<Change> {
    let record = ResourceRecordSet::builder()
        .name(hostname)
        .r#type(rr_type)
        .ttl(ttl)
        .resource_records(ResourceRecord::builder().value(ip.to_string()).build()?)
        .build()?;
    Ok(Change::builder()
        .action(ChangeAction::Upsert)
        .resource_record_set(record)
        .build()?)
}

// ---------------------------------------------------------------- main

async fn run(args: Args) -> Result<()> {
    let families: Vec<Family> = [Family::V4, Family::V6]
        .into_iter()
        .filter(|f| match f {
            Family::V4 => !args.ipv6_only,
            Family::V6 => !args.ipv4_only,
        })
        .collect();

    // Look up both families concurrently; a failure in one is only a warning.
    let (server, port) = (args.server.as_str(), args.port);
    let lookups = families
        .iter()
        .map(|&f| async move { (f, public_ip(server, port, f).await) });
    let found: Vec<(Family, IpAddr)> = join_all(lookups)
        .await
        .into_iter()
        .filter_map(|(f, r)| {
            r.inspect_err(|e| warn!("no {f:?} address: {e:#}"))
                .ok()
                .map(|ip| (f, ip))
        })
        .inspect(|(f, ip)| debug!("public {f:?} address is {ip}"))
        .collect();
    if found.is_empty() {
        bail!("could not determine any public address");
    }

    let region = RegionProviderChain::default_provider().or_else("us-east-1");
    let loader = aws_config::defaults(BehaviorVersion::latest()).region(region);
    let loader = match &args.profile {
        Some(p) => loader.profile_name(p),
        None => loader,
    };
    let r53 = Client::new(&loader.load().await);

    // Fetch the current records, then keep only those whose value or TTL differ.
    let currents = try_join_all(
        found
            .iter()
            .map(|&(f, _)| current_record(&r53, &args.zone_id, &args.hostname, f.rr_type())),
    )
    .await?;

    let changes: Vec<Change> = found
        .iter()
        .zip(currents)
        .filter_map(|(&(f, ip), current)| {
            let rr_type = f.rr_type();
            match current {
                Some((values, ttl)) if values == [ip.to_string()] && ttl == Some(args.ttl) => {
                    debug!("{} {rr_type} {ip} (unchanged)", args.hostname);
                    None
                }
                current => {
                    let old = current.map_or("none".to_owned(), |(v, _)| v.join(","));
                    let note = if args.dry_run { " (dry run)" } else { "" };
                    info!("{} {rr_type} {old} -> {ip}{note}", args.hostname);
                    Some(upsert(&args.hostname, rr_type, ip, args.ttl))
                }
            }
        })
        .collect::<Result<_>>()?;

    if changes.is_empty() {
        debug!("no changes needed for {}", args.hostname);
        return Ok(());
    }
    if args.dry_run {
        return Ok(());
    }

    let out = r53
        .change_resource_record_sets()
        .hosted_zone_id(&args.zone_id)
        .change_batch(
            ChangeBatch::builder()
                .comment("aws-dns-myip")
                .set_changes(Some(changes))
                .build()?,
        )
        .send()
        .await
        .map_err(|e| anyhow!("{}", DisplayErrorContext(e)))
        .context("cannot update records")?;

    if let Some(info) = out.change_info() {
        info!("submitted change {} ({})", info.id(), info.status());
    }
    Ok(())
}

/// Log to stderr as "2026-12-16 09:41:07 INFO  message", in local time.
/// Only this crate logs at the chosen level; dependencies log warnings and up.
fn init_logging(verbose: bool) {
    let level = if verbose { LevelFilter::Debug } else { LevelFilter::Info };
    env_logger::Builder::new()
        .filter_level(LevelFilter::Warn)
        .filter_module(module_path!(), level)
        .format(|buf, record| {
            writeln!(
                buf,
                "{} {:<5} {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                record.args()
            )
        })
        .init();
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    init_logging(args.verbose);
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv4() {
        assert_eq!(parse_reply(&[192, 0, 2, 1]).unwrap(), "192.0.2.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn parses_ipv6() {
        let b = "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets();
        assert_eq!(parse_reply(&b).unwrap(), "2001:db8::1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn rejects_other_lengths() {
        assert!(parse_reply(&[]).is_err());
        assert!(parse_reply(&[1, 2, 3]).is_err());
        assert!(parse_reply(&[0; 17]).is_err());
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize("Home.Example.com."), "home.example.com");
        assert_eq!(normalize("home.example.com"), "home.example.com");
    }
}
