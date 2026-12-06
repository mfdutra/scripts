# adsb-tracer

Tools for recording ADS-B positions from a dump1090 receiver and viewing them.

- **`adsb-tracer`** connects to dump1090's Beast binary output (port 30005) and stores each position in a fixed-size ring buffer file.
- **`adsb-png`** plots that file as a PNG over a Natural Earth outline map, coloured by altitude. This copes with millions of points.
- **`adsb-kml`** writes all positions as KML points for Google Earth. Google Earth struggles with large files, so use `adsb-png` for those.

## Build

```bash
cargo build --release
```

## Record

```bash
target/release/adsb-tracer 192.168.18.64 --file tracks.ring --records 1000000
```

- `--records` sets the ring size in records (16 bytes each, so 1,000,000 records is about 16 MB). You need it to create a file. For an existing file you can omit it; if you pass it, it must match.
- `--port` defaults to 30005 (`--net-bo-port`).
- On restart, recording resumes at the saved position.
- SIGINT and SIGTERM stop the recorder cleanly: it finishes the current record, saves the header and fsyncs.
- If the server drops or goes silent for 60 s, the recorder reconnects with backoff (1 s up to 30 s).
- A lock stops two recorders from writing the same file.

Only DF17 airborne position messages are recorded. A position is stored only when its geometric altitude is known, either:

- from a GNSS position message (TC 20–22), or
- from barometric altitude plus the GNSS−baro difference in that aircraft's latest velocity message (no older than 60 s). dump1090 derives `alt_geom` the same way.

Positions without a known geometric altitude are skipped. That usually costs only the first second or two of each track. Surface positions are not recorded.

### Run as a systemd service (Raspberry Pi)

[systemd/adsb-tracer.service](systemd/adsb-tracer.service) runs the recorder at boot as an unprivileged `adsb-tracer` user. It writes to `/var/lib/adsb-tracer/tracks.ring`. Set `ADSB_HOST` and `ADSB_RECORDS` in the unit before installing.

Build for the Pi on the Mac, then copy the binaries and the unit across:

```bash
cargo zigbuild --release --target aarch64-unknown-linux-musl
```

```bash
scp target/aarch64-unknown-linux-musl/release/adsb-{tracer,png,kml} systemd/adsb-tracer.service fetch-naturalearth.sh pi:
```

On the Pi:

```bash
sudo useradd --system --no-create-home --shell /usr/sbin/nologin adsb-tracer
```

```bash
sudo install -m 755 adsb-tracer adsb-png adsb-kml /usr/local/bin/
```

```bash
sudo install -m 644 adsb-tracer.service /etc/systemd/system/
```

```bash
sudo systemctl daemon-reload && sudo systemctl enable --now adsb-tracer
```

Check it with `journalctl -u adsb-tracer -f`. Stopping the service (`systemctl stop`) sends SIGTERM, so the ring file is closed cleanly. The data directory is world-readable, so you can export without sudo:

```bash
adsb-kml /var/lib/adsb-tracer/tracks.ring -o tracks.kml
```

## Plot a PNG map

```bash
adsb-png /var/lib/adsb-tracer/tracks.ring -o tracks.png
```

- By default the map fits the data. It ignores the outermost 0.1 % of positions so a few stray points don't zoom it out, then adds a 5 % margin.
- To get the same frame every time (for example, to compare days), use `--center 37.558,-122.041 --radius-km 300`.
- `--width` sets the image width (default 2000 px); the height follows the map's aspect ratio. `--point-size` sets the dot size (default 1 px).
- `--below ALT` plots only traffic below an altitude; `--above ALT` plots only traffic at or above it. You can't use both at once. The unit is required: `--below 10000ft` or `--above 3000m`. The map fits to the filtered points, and the filter is noted in the image footer.
- Each 3,000 ft altitude band has its own colour, running from red (0–3,000 ft) through the rainbow to violet (42,000 ft and above). A legend sits in the top-left corner.
- Positions are drawn from high to low altitude, so low traffic around airports stays on top. Coastline, lakes and borders are drawn over the points; roads go underneath.

### Map data

The base map uses [Natural Earth](https://www.naturalearthdata.com) 10m shapefiles, which are public domain. Download them once with:

```bash
sudo ./fetch-naturalearth.sh
```

This puts about 30 MB in `/usr/local/share/adsb-tracer/naturalearth`, which is where `adsb-png` looks by default. Use `--map-dir` to point elsewhere. Pass `--no-roads` to skip the 14 MB roads layer. Without the map files, `adsb-png` prints a warning and draws the points on a plain background.

## Export KML

```bash
target/release/adsb-kml tracks.ring -o tracks.kml
```

Without `-o`, the KML goes to stdout. All positions go into one Placemark as a `MultiGeometry` of points, with `altitudeMode` set to `absolute`.

You can point it at a file the recorder is writing. It checks the header, stops cleanly at the end of a short file, and skips any record with impossible values (a partly written record or garbage).

## File format

All values are little-endian.

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | magic `ADSBRNG1` |
| 8 | 8 | `u64` capacity (records) |
| 16 | 8 | `u64` next slot to write |
| 24 | 8 | `u64` slots filled (stops at capacity) |
| 32 | 16 × capacity | records |

Record (16 bytes):

| Offset | Type | Field |
|---|---|---|
| 0 | `u32` | Unix time, seconds |
| 4 | `f32` | latitude, degrees |
| 8 | `f32` | longitude, degrees |
| 12 | `f32` | geometric altitude, **metres** |

Records are written in place as they arrive. The header is saved every second, and again with an fsync on shutdown. If the process is killed before the header catches up, the recorder fixes it on the next start. It scans forward from the saved position past any records newer than the last one, so it never overwrites them.

## Notes

- ADS-B geometric altitude is normally height above the WGS-84 ellipsoid (HAE). KML `absolute` means height above mean sea level. Around the Bay Area the geoid lies about 32 m below the ellipsoid, so HAE values are about 32 m smaller than MSL heights, and points may sit about 30 m low in Google Earth.

## Tests

```bash
cargo test
```
