//! Records ADS-B positions from a dump1090 Beast feed into a ring buffer file.

use adsb_tracer::beast::BeastParser;
use adsb_tracer::ring::RingWriter;
use adsb_tracer::tracker::Tracker;
use anyhow::{Context, Result};
use clap::Parser;
use signal_hook::consts::{SIGINT, SIGTERM};
use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the header is saved, idle aircraft are pruned and stats printed.
const HOUSEKEEPING: Duration = Duration::from_secs(1);
const STATS_EVERY: Duration = Duration::from_secs(60);
/// Socket read timeout: bounds how long a shutdown signal can go unnoticed.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// Reconnect if the feed is silent for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(version, about = "Record ADS-B positions from dump1090 into a ring buffer file")]
struct Args {
    /// dump1090 host (IP address or name)
    host: String,

    /// Ring buffer file; created if missing, resumed if it exists
    #[arg(short, long)]
    file: PathBuf,

    /// Number of records the file holds (16 bytes each). Required to create
    /// a new file; if given for an existing file it must match.
    #[arg(short = 'n', long)]
    records: Option<u64>,

    /// Beast binary output port of dump1090 (--net-bo-port)
    #[arg(short, long, default_value_t = 30005)]
    port: u16,
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

struct Recorder {
    ring: RingWriter,
    tracker: Tracker,
    stop: Arc<AtomicBool>,
    stored: u64,
}

impl Recorder {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Sleeps up to `d`, waking early on shutdown.
    fn pause(&self, d: Duration) {
        let until = Instant::now() + d;
        while !self.stopping() && Instant::now() < until {
            sleep(Duration::from_millis(100));
        }
    }

    fn run(&mut self, addr: SocketAddr) -> Result<()> {
        let mut backoff = Duration::from_secs(1);
        while !self.stopping() {
            match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(stream) => {
                    eprintln!("connected to {addr}");
                    backoff = Duration::from_secs(1);
                    // Ring file errors (Err) are fatal; network errors are retried.
                    if let Some(e) = self.session(stream)? {
                        eprintln!("connection lost: {e}");
                    }
                }
                Err(e) => eprintln!("connect to {addr} failed: {e}"),
            }
            if !self.stopping() {
                eprintln!("reconnecting in {}s", backoff.as_secs());
                self.pause(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
        Ok(())
    }

    /// Reads one connection until it fails, goes idle or a signal arrives.
    /// Returns the network error that ended it (`None` on shutdown), or
    /// `Err` for a ring file error.
    fn session(&mut self, mut stream: TcpStream) -> Result<Option<std::io::Error>> {
        if let Err(e) = stream.set_read_timeout(Some(READ_TIMEOUT)) {
            return Ok(Some(e));
        }
        let mut parser = BeastParser::default();
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_data = Instant::now();
        let mut last_housekeeping = Instant::now();
        let mut last_stats = Instant::now();

        while !self.stopping() {
            match stream.read(&mut buf) {
                Ok(0) => {
                    return Ok(Some(std::io::Error::new(ErrorKind::UnexpectedEof, "closed by server")));
                }
                Ok(n) => {
                    last_data = Instant::now();
                    parser.feed(&buf[..n]);
                    let now = now_s();
                    std::iter::from_fn(|| parser.next_frame())
                        .filter(|f| f.kind == b'3')
                        .filter_map(|f| self.tracker.process(&f.payload, now))
                        .try_for_each(|rec| {
                            self.stored += 1;
                            self.ring.push(&rec)
                        })
                        .context("writing ring file")?;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if last_data.elapsed() > IDLE_TIMEOUT {
                        return Ok(Some(std::io::Error::new(ErrorKind::TimedOut, "no data from server")));
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Ok(Some(e)),
            }

            if last_housekeeping.elapsed() >= HOUSEKEEPING {
                last_housekeeping = Instant::now();
                self.ring.flush_header().context("writing ring header")?;
                self.tracker.prune(now_s());
            }
            if last_stats.elapsed() >= STATS_EVERY {
                last_stats = Instant::now();
                let h = self.ring.header();
                eprintln!(
                    "{} aircraft, {} positions stored this run, ring {}/{} next={}",
                    self.tracker.aircraft_count(),
                    self.stored,
                    h.filled,
                    h.capacity,
                    h.next
                );
            }
        }
        Ok(None)
    }
}

fn main() -> Result<()> {
    let args = Args::parse();

    let stop = Arc::new(AtomicBool::new(false));
    [SIGINT, SIGTERM]
        .iter()
        .try_for_each(|&sig| signal_hook::flag::register(sig, Arc::clone(&stop)).map(|_| ()))
        .context("installing signal handlers")?;

    let addr = (args.host.as_str(), args.port)
        .to_socket_addrs()
        .with_context(|| format!("resolving {}", args.host))?
        .next()
        .with_context(|| format!("no address for {}", args.host))?;

    let ring = RingWriter::open(&args.file, args.records)?;
    let h = ring.header();
    eprintln!(
        "{}: {} records, {} filled, resuming at {}",
        args.file.display(),
        h.capacity,
        h.filled,
        h.next
    );

    let mut recorder = Recorder { ring, tracker: Tracker::default(), stop, stored: 0 };
    let result = recorder.run(addr);

    // Save the header and sync even if the loop failed, so a restart resumes cleanly.
    eprintln!("shutting down, {} positions stored this run", recorder.stored);
    recorder.ring.close().context("closing ring file")?;
    result
}
