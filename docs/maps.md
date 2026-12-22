# Reroute base maps

Choose `reroute-light` or `reroute-dark` in the viewer's base map picker. Both use the same local tiles. The car route uses the navigation blue from the matching icon. Bike and walk keep their mode colours. The viewer starts with `reroute-light`. Both Reroute maps work without internet access after setup. The optional `rustile`, `positron` and `liberty` bases use hosted tiles. Address search and reverse geocoding use `https://search.frozenbug.dev` by default, independently of Martin. Set `RUSTROUTE_SEARCH` to another geocoder URL or leave it explicitly empty to disable lookup.

## Martin files

Docker mounts [`martin/`](../martin/) read-only at `/martin`. The [configuration](../martin/martin.yaml) points to `styles/` for the three MapLibre styles, `sprites/` for the SVG arrows and patterns, and `data/` for the tile archives and fonts. Only `martin/data/` is excluded from Git. The raw OSM and coastline inputs stay in `data/in/` for rustile.

If you have the previous layout, move `streets.mbtiles`, `world-cover.pmtiles`, `regional.pmtiles` and `fonts/` from `data/out/` into `martin/data/` before running `mise run tiles`. Existing archives work without a rebuild.

## Build and serve

Run these commands from the repository root with mise, Docker, curl and unzip installed.

```sh
mise run tiles:data
mise run tiles:build
mise run tiles
```

The first command downloads about 1 GB of [Natural Earth](https://www.naturalearthdata.com/) and [OSM water polygons](https://osmdata.openstreetmap.de/data/water-polygons.html) into `data/in/`. The build automatically includes any of these inputs present. You can skip the download for a smaller regional map with inland water, streets and lanes. If you add the data later, rebuild the tiles.

The build uses Romania by default. Set `TILES_REGION=monaco` for Monaco or supply `data/in/<region>.osm.pbf` and set `TILES_REGION=<region>`. Each build replaces the same `martin/data/streets.mbtiles` and restarts Martin if it is running. The routing graph is separate.

The first `mise run tiles` runs `tiles:assets` to prepare two PMTiles archives and Noto Sans. It uses mise to run VersaTiles and go-pmtiles against the [VersaTiles](https://download.versatiles.org/landcover-vector/) and [OpenFreeMap](https://btrfs.openfreemap.com/files.txt) bulk downloads. Allow about 4.5 GB of downloads and 6 GB of free space during preparation. The finished assets take about 1.5 GB in addition to the street tiles. Subsequent starts reuse them.

For an offline host with the Martin image installed, copy the prepared `martin/data/` directory into the checkout. Run `docker compose up -d martin`. To refresh an archive, remove its PMTiles file, run `mise run tiles:assets` and restart Martin.

## Use in MapLibre

Pass [reroute-light](http://127.0.0.1:3001/style/reroute-light) or [reroute-dark](http://127.0.0.1:3001/style/reroute-dark) as the style URL to MapLibre GL JS 6. Martin resolves tile, sprite and glyph URLs relative to its own host. It serves the MLT street tiles, both vector land-cover archives and the Noto Sans glyphs. The viewer bundles its own interface fonts. The style metadata key `reroute:route-color` gives the suggested colour for a route overlay.

Keep Docker’s normal bridge networking for static PNGs. Martin’s renderer needs a local network route to load its own sprites, even when the host has no internet access. With `--network none`, the renderer reports that connectivity is disabled.

The [Martin catalog](http://127.0.0.1:3001/catalog) lists the available styles. You can also inspect [ocean depths](http://127.0.0.1:3001/style/reroute-dark/static/-30,35,2.1/960x540.png) or [Bucharest lanes](http://127.0.0.1:3001/style/reroute-light/static/26.0969,44.4469,18.5/960x540.png) without running the viewer.

## Coverage

- With Natural Earth, the local map covers the world at zooms 0–5. Higher zooms cover the selected extract. OSM ocean polygons supply the coastline from zoom 6 onward.
- At zooms 0–8, [VersaTiles](https://download.versatiles.org/landcover-vector/) supplies global land cover from [ESA WorldCover 2021](https://esa-worldcover.org/en/data-access) and OpenStreetMap. Sand and exposed rock share a warm bare-ground colour at this scale. © ESA WorldCover project 2021 / Contains modified Copernicus Sentinel data (2021) processed by ESA WorldCover consortium, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
- Between zooms 8 and 9 the map fades to [OpenFreeMap](https://openfreemap.org/) land cover. This separates sand from rock and scree. At zoom 11 the local Shortbread layer takes over completely. In the light style, the land background, farmland and exposed rock use shades of ivory. Sand and desert areas use deeper tans.
- Natural Earth supplies depth bands from 200 to 10,000 metres through zoom 8. Physical labels include mountain ranges, deserts, islands and seas. Each label has its own zoom range. The tiles contain no elevation model or hillshade.
- Shortbread supplies local land cover, including forests, parks, wetlands, sand, bare rock and scree, plus buildings, roads, rail, transit, boundaries and labels.
- From zoom 15.5 to 16 the road lines fade into rustile's detailed surfaces. Overzooming the zoom 15 tiles reveals lane markings, crossings, sidewalks, parking, cycle and bus lanes, turn arrows and signals.

## Change a palette

Edit `martin/reroute.py`, which uses the layer rules and sprite references in `martin/styles/streets.json`. Run `python3 martin/reroute.py` after editing the generator or updating rustile's street style, then `docker compose restart martin` and reload the viewer. Style changes alone need no tile rebuild. Commit both generated JSON files. `mise run check` checks that they are current and `mise run viewer:check` validates them against the MapLibre style specification.
