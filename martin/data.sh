#!/bin/sh
# The two coastline resolutions and the Natural Earth sources read by rustile.
set -eu
mkdir -p data/in/natural-earth
cd data/in

for name in simplified-water-polygons-split-3857 water-polygons-split-3857; do
    if [ ! -d "$name" ]; then
        curl -fL --retry 3 "https://osmdata.openstreetmap.de/download/$name.zip" -o "$name.zip"
        unzip -qo "$name.zip"
        rm "$name.zip"
    fi
done

cd natural-earth
for source in \
    110m/physical/ne_110m_ocean 50m/physical/ne_50m_ocean 10m/physical/ne_10m_ocean \
    110m/physical/ne_110m_lakes 50m/physical/ne_50m_lakes \
    110m/cultural/ne_110m_admin_0_boundary_lines_land \
    50m/cultural/ne_50m_admin_0_boundary_lines_land \
    10m/cultural/ne_10m_admin_0_boundary_lines_land 50m/cultural/ne_50m_admin_0_countries \
    10m/physical/ne_10m_geography_regions_polys 10m/physical/ne_10m_geography_marine_polys \
    10m/physical/ne_10m_bathymetry_all; do
    name=${source##*/}
    # The bathymetry archive expands to one shapefile per depth band.
    if [ ! -f "$name.done" ]; then
        curl -fL --retry 3 "https://naciscdn.org/naturalearth/$source.zip" -o "$name.zip"
        unzip -qo "$name.zip"
        rm "$name.zip"
        touch "$name.done"
    fi
done
