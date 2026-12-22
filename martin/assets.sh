#!/bin/sh
# Prepare Martin's overview tiles and fonts once. Only publish complete files.
set -eu
mkdir -p martin/data
tmp=$(mktemp -d martin/data/.assets.XXXXXXXX)
trap 'rm -rf "$tmp"' EXIT

convert_tiles() {
    mise x github:versatiles-org/versatiles-rs@5.19.0 -- versatiles convert --compress gzip "$@"
}

if [ ! -s martin/data/world-cover.pmtiles ]; then
    # The bulk archive supports range reads, so skip the unused detail at z9 and z10.
    convert_tiles --max-zoom 8 \
        https://download.versatiles.org/landcover-vector/landcover-vector.versatiles \
        "$tmp/world-cover.pmtiles"
    mv "$tmp/world-cover.pmtiles" martin/data/
fi

if [ ! -s martin/data/regional.pmtiles ]; then
    # OpenFreeMap rotates its snapshots. Extract the contiguous prefix through z10
    # in bulk, then keep just landcover for the transition to local Shortbread.
    host=https://btrfs.openfreemap.com
    curl -fsSL --retry 3 "$host/files.txt" -o "$tmp/files.txt"
    planet=$(grep -E '^areas/planet/[0-9]{8}_[0-9]{6}_pt/tiles\.pmtiles$' "$tmp/files.txt" | sort | tail -n 1)
    if [ -z "$planet" ]; then
        echo "No planet PMTiles snapshot found in $host/files.txt" >&2
        exit 1
    fi
    mise x github:protomaps/go-pmtiles@1.31.2 -- pmtiles extract --maxzoom 10 \
        "$host/$planet" "$tmp/planet.pmtiles"
    convert_tiles --min-zoom 8 --max-zoom 10 \
        "[,vpl](from_container filename=\"$tmp/planet.pmtiles\" | vector_filter_layers filter=[\"landcover\"] invert=true)" \
        "$tmp/regional.pmtiles"
    mv "$tmp/regional.pmtiles" martin/data/
fi

noto=https://raw.githubusercontent.com/notofonts/noto-fonts/ffebf8c1ee449e544955a7e813c54f9b73848eac
mkdir -p martin/data/fonts
for file in OFL.txt NotoSans-Regular.ttf NotoSans-Bold.ttf; do
    if [ ! -s "martin/data/fonts/$file" ]; then
        path=hinted/ttf/NotoSans/$file
        if [ "$file" = OFL.txt ]; then path=LICENSE; fi
        curl -fsSL --retry 3 "$noto/$path" -o "$tmp/$file"
        mv "$tmp/$file" martin/data/fonts/
    fi
done
