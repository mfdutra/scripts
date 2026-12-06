//! Exports every position in a ring buffer file as KML points.
//!
//! Safe on a file that is being written or is damaged: see
//! [`adsb_tracer::ring::read_records`].

use adsb_tracer::ring::{Record, read_records};
use anyhow::{Context, Result};
use clap::Parser;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Export positions from an adsb-tracer ring file as KML")]
struct Args {
    /// Ring buffer file written by adsb-tracer
    file: PathBuf,

    /// Output KML file (default: stdout)
    #[arg(short, long)]
    output: Option<PathBuf>,
}

const HEADER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2">
<Document>
<name>ADS-B positions</name>
<Style id="pos">
<IconStyle><scale>0.3</scale><Icon><href>http://maps.google.com/mapfiles/kml/shapes/shaded_dot.png</href></Icon></IconStyle>
<LabelStyle><scale>0</scale></LabelStyle>
</Style>
<Placemark>
<name>Positions</name>
<styleUrl>#pos</styleUrl>
<MultiGeometry>
"#;

const FOOTER: &str = "</MultiGeometry>\n</Placemark>\n</Document>\n</kml>\n";

fn write_point(out: &mut impl Write, r: &Record) -> std::io::Result<()> {
    writeln!(
        out,
        "<Point><altitudeMode>absolute</altitudeMode><coordinates>{:.6},{:.6},{:.0}</coordinates></Point>",
        r.lon, r.lat, r.alt_m
    )
}

fn main() -> Result<()> {
    let args = Args::parse();
    let records = read_records(&args.file)?;

    let sink: Box<dyn Write> = match &args.output {
        Some(path) => Box::new(
            File::create(path).with_context(|| format!("creating {}", path.display()))?,
        ),
        None => Box::new(std::io::stdout().lock()),
    };
    let mut out = BufWriter::with_capacity(1 << 16, sink);

    out.write_all(HEADER.as_bytes())?;
    let count = records.map(|r| write_point(&mut out, &r)).try_fold(0u64, |n, res| res.map(|()| n + 1))?;
    out.write_all(FOOTER.as_bytes())?;
    out.flush()?;

    eprintln!("{count} positions exported");
    Ok(())
}
