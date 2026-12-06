#!/bin/sh
# Downloads the Natural Earth 10m layers used by adsb-png (public domain,
# https://www.naturalearthdata.com) and unpacks them into DIR.
#
# Usage: fetch-naturalearth.sh [DIR] [--no-roads]
#   DIR defaults to /usr/local/share/adsb-tracer/naturalearth (needs sudo).
set -eu

dir=/usr/local/share/adsb-tracer/naturalearth
roads=1
for arg in "$@"; do
    case "$arg" in
        --no-roads) roads=0 ;;
        *) dir=$arg ;;
    esac
done

layers="physical/ne_10m_coastline physical/ne_10m_lakes
cultural/ne_10m_admin_0_boundary_lines_land
cultural/ne_10m_admin_1_states_provinces_lines"
[ "$roads" = 1 ] && layers="$layers cultural/ne_10m_roads"

mkdir -p "$dir"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

for layer in $layers; do
    name=$(basename "$layer")
    echo "fetching $name"
    curl -fsSL -o "$tmp/$name.zip" "https://naciscdn.org/naturalearth/10m/$layer.zip"
    # adsb-png needs only the geometry (.shp) and its index (.shx).
    unzip -o -q -j "$tmp/$name.zip" "$name.shp" "$name.shx" -d "$dir"
done
echo "done: $dir"
