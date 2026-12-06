//! Plots every position in a ring buffer file onto a PNG, over Natural Earth
//! outlines, coloured by altitude in 3,000 ft bands.

use adsb_tracer::ring::{Record, read_records};
use anyhow::{Context, Result, bail};
use clap::Parser;
use plotters::prelude::*;
use plotters::style::{FontStyle, register_font};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(version, about = "Plot positions from an adsb-tracer ring file as a PNG map")]
struct Args {
    /// Ring buffer file written by adsb-tracer
    file: PathBuf,

    /// Output PNG file
    #[arg(short, long, default_value = "adsb.png")]
    output: PathBuf,

    /// Image width in pixels; the height follows the map's aspect ratio
    #[arg(short, long, default_value_t = 2000)]
    width: u32,

    /// Directory with Natural Earth 10m shapefiles (ne_10m_*.shp)
    #[arg(short, long, default_value = "/usr/local/share/adsb-tracer/naturalearth")]
    map_dir: PathBuf,

    /// Centre of the map as LAT,LON (default: fit to the data)
    #[arg(long, value_parser = parse_lat_lon, requires = "radius_km")]
    center: Option<(f64, f64)>,

    /// Half-width of the map in km, used with --center
    #[arg(long, requires = "center")]
    radius_km: Option<f64>,

    /// Size of each plotted point in pixels
    #[arg(long, default_value_t = 1)]
    point_size: u32,

    /// Plot only traffic below this altitude, with a unit: e.g. 10000ft, 3000m
    #[arg(long, value_parser = parse_altitude, conflicts_with = "above")]
    below: Option<Altitude>,

    /// Plot only traffic at or above this altitude, with a unit: e.g. 10000ft, 3000m
    #[arg(long, value_parser = parse_altitude)]
    above: Option<Altitude>,
}

/// An altitude limit as typed on the command line, kept for the legend.
#[derive(Debug, Clone, PartialEq)]
struct Altitude {
    metres: f32,
    text: String,
}

/// Parses an altitude with a required unit (`ft` or `m`), such as `10000ft`.
fn parse_altitude(s: &str) -> Result<Altitude, String> {
    let s = s.trim();
    let (num, factor) = [("ft", 0.3048), ("m", 1.0)]
        .iter()
        .find_map(|&(unit, f)| s.strip_suffix(unit).map(|n| (n, f)))
        .ok_or("add a unit: ft or m, e.g. 10000ft or 3000m")?;
    let value: f32 = num.trim().parse().map_err(|e| format!("{e}"))?;
    Ok(Altitude { metres: value * factor, text: s.to_string() })
}

fn parse_lat_lon(s: &str) -> Result<(f64, f64), String> {
    let (lat, lon) = s.split_once(',').ok_or("expected LAT,LON")?;
    let parse = |v: &str| v.trim().parse::<f64>().map_err(|e| e.to_string());
    Ok((parse(lat)?, parse(lon)?))
}

const FONT: &str = "sans";
const FT_TO_M: f32 = 0.3048;
const BAND_FT: u32 = 3_000;
/// Bands 0–3,000 ft … 39,000–42,000 ft, and 42,000 ft and above.
const N_BANDS: usize = 15;
/// Hue of the lowest and highest band: red to violet.
const HUE_LOW: f64 = 0.0;
const HUE_HIGH: f64 = 280.0;
/// Points outside these quantiles are ignored when fitting the view, so a
/// few stray positions don't shrink the interesting area to a dot.
const FIT_QUANTILE: f64 = 0.001;
const FIT_MARGIN: f64 = 0.05;
const KM_PER_DEG_LAT: f64 = 111.32;

const BACKGROUND: RGBColor = RGBColor(16, 20, 24);
const TEXT: RGBColor = RGBColor(220, 224, 228);

/// Natural Earth layers drawn when present, in order. Roads go under the
/// positions; outlines go on top so the geography stays readable where
/// traffic is dense.
struct Layer {
    file: &'static str,
    color: RGBColor,
    over_points: bool,
}

const LAYERS: &[Layer] = &[
    Layer { file: "ne_10m_roads", color: RGBColor(60, 64, 70), over_points: false },
    Layer { file: "ne_10m_admin_1_states_provinces_lines", color: RGBColor(150, 156, 164), over_points: true },
    Layer { file: "ne_10m_admin_0_boundary_lines_land", color: RGBColor(190, 196, 204), over_points: true },
    Layer { file: "ne_10m_lakes", color: RGBColor(140, 190, 230), over_points: true },
    Layer { file: "ne_10m_coastline", color: RGBColor(235, 240, 245), over_points: true },
];

fn band(alt_m: f32) -> usize {
    let band_m = BAND_FT as f32 * FT_TO_M;
    ((alt_m / band_m).floor().max(0.0) as usize).min(N_BANDS - 1)
}

fn band_color(band: usize) -> RGBColor {
    let hue = HUE_LOW + (HUE_HIGH - HUE_LOW) * band as f64 / (N_BANDS - 1) as f64;
    let rgb = HSLColor(hue / 360.0, 1.0, 0.5).to_rgba();
    RGBColor(rgb.0, rgb.1, rgb.2)
}

/// Formats a number with comma thousands separators, e.g. 42000 → "42,000".
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let first = digits.len() % 3;
    let groups = digits.as_bytes()[first..].chunks(3).map(|c| std::str::from_utf8(c).unwrap());
    std::iter::once(&digits[..first]).filter(|s| !s.is_empty()).chain(groups).collect::<Vec<_>>().join(",")
}

fn band_label(band: usize) -> String {
    match band {
        b if b == N_BANDS - 1 => format!("{}+ ft", thousands(b as u32 * BAND_FT)),
        b => format!("{}–{} ft", thousands(b as u32 * BAND_FT), thousands((b as u32 + 1) * BAND_FT)),
    }
}

/// Visible area in degrees, and an equirectangular projection onto pixels
/// with longitudes scaled by cos(centre latitude).
#[derive(Debug, Clone, Copy)]
struct View {
    lat_min: f64,
    lat_max: f64,
    lon_min: f64,
    lon_max: f64,
    width: u32,
    height: u32,
}

impl View {
    fn new(lat_min: f64, lat_max: f64, lon_min: f64, lon_max: f64, width: u32) -> Result<Self> {
        if !(lat_max > lat_min && lon_max > lon_min) {
            bail!("map area is empty");
        }
        let k = ((lat_min + lat_max) / 2.0).to_radians().cos();
        let aspect = (lat_max - lat_min) / ((lon_max - lon_min) * k);
        let height = (f64::from(width) * aspect).round().clamp(100.0, 4.0 * f64::from(width)) as u32;
        Ok(View { lat_min, lat_max, lon_min, lon_max, width, height })
    }

    fn around(lat: f64, lon: f64, radius_km: f64, width: u32) -> Result<Self> {
        let dlat = radius_km / KM_PER_DEG_LAT;
        let dlon = dlat / lat.to_radians().cos();
        Self::new(lat - dlat, lat + dlat, lon - dlon, lon + dlon, width)
    }

    /// Fits the view to the records, trimming outliers and adding a margin.
    fn fit(records: &[Record], width: u32) -> Result<Self> {
        if records.is_empty() {
            bail!("no positions to plot");
        }
        let range = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
            let (lo, hi) = (at(FIT_QUANTILE), at(1.0 - FIT_QUANTILE));
            let pad = ((hi - lo) * FIT_MARGIN).max(0.05);
            (lo - pad, hi + pad)
        };
        let (lat_min, lat_max) = range(records.iter().map(|r| f64::from(r.lat)).collect());
        let (lon_min, lon_max) = range(records.iter().map(|r| f64::from(r.lon)).collect());
        Self::new(lat_min, lat_max, lon_min, lon_max, width)
    }

    fn project(self, lat: f64, lon: f64) -> (i32, i32) {
        let x = (lon - self.lon_min) / (self.lon_max - self.lon_min) * f64::from(self.width);
        let y = (self.lat_max - lat) / (self.lat_max - self.lat_min) * f64::from(self.height);
        (x.round() as i32, y.round() as i32)
    }

    /// True if a lon/lat box overlaps the view.
    fn overlaps(&self, lon_min: f64, lat_min: f64, lon_max: f64, lat_max: f64) -> bool {
        lon_max >= self.lon_min && lon_min <= self.lon_max && lat_max >= self.lat_min && lat_min <= self.lat_max
    }
}

/// Reads a shapefile layer as lists of (lon, lat) lines that touch the view.
fn load_layer(path: &Path, view: &View) -> Result<Vec<Vec<(f64, f64)>>> {
    use shapefile::Shape;
    let shapes = shapefile::read_shapes(path).with_context(|| format!("reading {}", path.display()))?;
    let to_xy = |pts: &[shapefile::Point]| pts.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
    Ok(shapes
        .iter()
        .flat_map(|shape| match shape {
            Shape::Polyline(l) if view.overlaps(l.bbox().min.x, l.bbox().min.y, l.bbox().max.x, l.bbox().max.y) => {
                l.parts().iter().map(|p| to_xy(p)).collect()
            }
            Shape::Polygon(p) if view.overlaps(p.bbox().min.x, p.bbox().min.y, p.bbox().max.x, p.bbox().max.y) => {
                p.rings().iter().map(|r| to_xy(r.points())).collect()
            }
            _ => Vec::new(),
        })
        .collect())
}

fn main() -> Result<()> {
    let args = Args::parse();
    register_font(FONT, FontStyle::Normal, dejavu::sans::regular()).map_err(|_| anyhow::anyhow!("bad embedded font"))?;

    // Altitude range [low, high) to keep, and how to describe it in the image.
    let (low, high, filter_text) = match (&args.below, &args.above) {
        (Some(a), _) => (f32::NEG_INFINITY, a.metres, format!(" below {}", a.text)),
        (_, Some(a)) => (a.metres, f32::INFINITY, format!(" at or above {}", a.text)),
        _ => (f32::NEG_INFINITY, f32::INFINITY, String::new()),
    };
    let mut records: Vec<Record> =
        read_records(&args.file)?.filter(|r| (low..high).contains(&r.alt_m)).collect();
    let view = match (args.center, args.radius_km) {
        (Some((lat, lon)), Some(r)) => View::around(lat, lon, r, args.width)?,
        _ => View::fit(&records, args.width)?,
    };

    let root = BitMapBackend::new(&args.output, (view.width, view.height)).into_drawing_area();
    root.fill(&BACKGROUND)?;

    // Draws the map layers above or below the points; returns how many were found.
    let draw_layers = |over: bool| -> Result<usize> {
        LAYERS
            .iter()
            .filter(|l| l.over_points == over)
            .map(|l| {
                let path = args.map_dir.join(format!("{}.shp", l.file));
                if !path.exists() {
                    return Ok(0);
                }
                load_layer(&path, &view)?.into_iter().try_for_each(|line| {
                    let px: Vec<_> = line.iter().map(|&(lon, lat)| view.project(lat, lon)).collect();
                    root.draw(&PathElement::new(px, l.color.mix(0.85).stroke_width(1)))
                })?;
                Ok(1)
            })
            .sum()
    };
    let mut layers_drawn = draw_layers(false)?;

    // Positions: high altitudes first so low traffic stays visible on top.
    records.sort_by_key(|r| std::cmp::Reverse(band(r.alt_m)));
    let size = args.point_size.max(1) as i32;
    let (w, h) = (view.width as i32, view.height as i32);
    let plotted = records
        .iter()
        .map(|r| (view.project(f64::from(r.lat), f64::from(r.lon)), band_color(band(r.alt_m))))
        .filter(|&((x, y), _)| (0..w).contains(&x) && (0..h).contains(&y))
        .map(|((x, y), color)| {
            if size == 1 {
                root.draw_pixel((x, y), &color)
            } else {
                let half = size / 2;
                root.draw(&Rectangle::new([(x - half, y - half), (x - half + size - 1, y - half + size - 1)], color.filled()))
            }
        })
        .try_fold(0u64, |n, res| res.map(|()| n + 1))?;

    layers_drawn += draw_layers(true)?;
    if layers_drawn == 0 {
        eprintln!("warning: no Natural Earth shapefiles in {}, drawing without a map", args.map_dir.display());
    }
    draw_legend(&root, plotted, &filter_text)?;
    root.present().with_context(|| format!("writing {}", args.output.display()))?;
    eprintln!("{plotted} of {} positions plotted to {} ({}x{})", records.len(), args.output.display(), view.width, view.height);
    Ok(())
}

fn draw_legend(root: &DrawingArea<BitMapBackend, plotters::coord::Shift>, plotted: u64, filter: &str) -> Result<()> {
    let (w, h) = root.dim_in_pixel();
    let scale = (f64::from(w) / 2000.0).max(0.5);
    let font_px = (22.0 * scale).round();
    let style = TextStyle::from((FONT, font_px).into_font()).color(&TEXT);
    let small = TextStyle::from((FONT, font_px * 0.7).into_font()).color(&TEXT);
    let line_h = (font_px * 1.3) as i32;
    let pad = (font_px * 0.6) as i32;
    let swatch = (font_px * 0.8) as i32;

    const TITLE: &str = "Altitude (geo)";
    let text_w = std::iter::once(TITLE.to_string())
        .chain((0..N_BANDS).map(band_label))
        .map(|t| root.estimate_text_size(&t, &style).map(|(w, _)| w as i32))
        .try_fold(0, |max, w| w.map(|w| max.max(w)))?;
    let box_w = pad * 3 + swatch + text_w;
    let box_h = pad * 2 + line_h * (N_BANDS as i32 + 1);
    root.draw(&Rectangle::new([(pad, pad), (pad + box_w, pad + box_h)], BACKGROUND.mix(0.8).filled()))?;
    root.draw(&Rectangle::new([(pad, pad), (pad + box_w, pad + box_h)], TEXT.mix(0.4).stroke_width(1)))?;
    root.draw_text(TITLE, &style, (pad * 2, pad * 2))?;

    (0..N_BANDS).rev().enumerate().try_for_each(|(row, b)| {
        let y = pad * 2 + line_h * (row as i32 + 1);
        root.draw(&Rectangle::new([(pad * 2, y), (pad * 2 + swatch, y + swatch)], band_color(b).filled()))?;
        root.draw_text(&band_label(b), &style, (pad * 3 + swatch, y - (font_px * 0.1) as i32))
    })?;

    let footer = format!("{plotted} positions{filter} · map data: Natural Earth");
    root.draw_text(&footer, &small, (pad, h as i32 - pad - (font_px * 0.7) as i32))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altitude_units() {
        assert_eq!(parse_altitude("10000ft").unwrap().metres, 3048.0);
        assert_eq!(parse_altitude("3000m").unwrap().metres, 3000.0);
        assert_eq!(parse_altitude(" 500 m ").unwrap().text, "500 m");
        assert!(parse_altitude("3000").is_err());
        assert!(parse_altitude("3000km").is_err());
        assert!(parse_altitude("ft").is_err());
    }

    #[test]
    fn below_and_above_conflict() {
        let parse = |a: &[&str]| Args::try_parse_from([&["adsb-png", "f"], a].concat());
        assert!(parse(&["--below", "1000m"]).is_ok());
        assert!(parse(&["--above", "1000m"]).is_ok());
        assert!(parse(&["--below", "1000m", "--above", "2000m"]).is_err());
    }

    #[test]
    fn bands() {
        let ft = |f: f32| f * FT_TO_M;
        assert_eq!(band(-50.0), 0);
        assert_eq!(band(ft(2_999.0)), 0);
        assert_eq!(band(ft(3_000.5)), 1);
        assert_eq!(band(ft(41_999.0)), 13);
        assert_eq!(band(ft(42_000.5)), N_BANDS - 1);
        assert_eq!(band(ft(60_000.0)), N_BANDS - 1);
        assert_eq!(band_label(0), "0–3,000 ft");
        assert_eq!(band_label(13), "39,000–42,000 ft");
        assert_eq!(band_label(N_BANDS - 1), "42,000+ ft");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn colors_run_red_to_violet() {
        assert_eq!(band_color(0), RGBColor(255, 0, 0));
        let RGBColor(r, g, b) = band_color(N_BANDS - 1);
        assert!(b > 200 && r > 100 && g < 10, "{r} {g} {b}");
    }

    #[test]
    fn fit_ignores_outliers_and_keeps_aspect() {
        let rec = |lat, lon| Record { time: 1, lat, lon, alt_m: 0.0 };
        let mut v: Vec<Record> = (0..2000).map(|i| rec(37.0 + (i % 100) as f32 * 0.01, -122.0 + (i / 20) as f32 * 0.01)).collect();
        v.push(rec(10.0, 50.0)); // stray position
        let view = View::fit(&v, 1000).unwrap();
        assert!(view.lat_min > 36.8 && view.lon_max < -120.9, "{view:?}");
        assert_eq!(view.project(view.lat_max, view.lon_min), (0, 0));
        assert_eq!(view.project(view.lat_min, view.lon_max), (1000, view.height as i32));
    }

    #[test]
    fn around_is_square_on_the_ground() {
        let v = View::around(37.5, -122.0, 100.0, 1000).unwrap();
        assert_eq!(v.height, 1000);
        assert!(!v.overlaps(-130.0, 30.0, -125.0, 35.0));
        assert!(v.overlaps(-123.0, 37.0, -121.0, 38.0));
    }
}
