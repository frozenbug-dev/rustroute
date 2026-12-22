# Reroute base maps

Choose `reroute-light` or `reroute-dark` in the viewer's base map picker. Both use the same local tiles. The car route uses the navigation blue from the matching icon. Bike and walk keep their mode colours. The default `rustile` base still overlays detailed streets on Positron.

## Build and serve

Run these commands from the repository root with mise, Docker, curl and unzip installed.

```sh
mise run tiles:data
mise run tiles:build
mise run tiles
```

The first command downloads about 1 GB of [Natural Earth](https://www.naturalearthdata.com/) and [OSM water polygons](https://osmdata.openstreetmap.de/data/water-polygons.html) into `data/in/`. The build automatically includes any of these inputs present. You can skip the download for a smaller regional map with inland water, streets and lanes. If you add the data later, rebuild the tiles.

The build uses Romania by default. Set `TILES_REGION=monaco` for Monaco or supply `data/in/<region>.osm.pbf` and set `TILES_REGION=<region>`. Each build replaces the same `data/out/streets.mbtiles` and restarts Martin if it is running. The routing graph is separate.

## Use in MapLibre

Pass [reroute-light](http://127.0.0.1:3001/style/reroute-light) or [reroute-dark](http://127.0.0.1:3001/style/reroute-dark) as the style URL to MapLibre GL JS 6. Martin resolves the tile and sprite URLs relative to its own host. Both styles use MLT vector tiles and fetch Noto Sans glyphs from tiles.versatiles.org. The style metadata key `reroute:route-color` gives the suggested colour for a route overlay.

The [Martin catalog](http://127.0.0.1:3001/catalog) lists the available styles. You can also inspect [ocean depths](http://127.0.0.1:3001/style/reroute-dark/static/-30,35,2.1/960x540.png) or [Bucharest lanes](http://127.0.0.1:3001/style/reroute-light/static/26.0969,44.4469,18.5/960x540.png) without running the viewer.

## Coverage

- With Natural Earth, zooms 0–5 cover the world. Higher zooms cover the selected extract. OSM ocean polygons supply the coastline from zoom 6 onward.
- Natural Earth supplies depth bands from 200 to 10,000 metres through zoom 8. Physical labels include mountain ranges, deserts, islands and seas. Each label has its own zoom range. The tiles contain no elevation model or hillshade.
- Shortbread supplies local land cover, including forests, parks, wetlands, sand, bare rock and scree, plus buildings, roads, rail, transit, boundaries and labels.
- From zoom 15.5 to 16 the road lines fade into rustile's detailed surfaces. Overzooming the zoom 15 tiles reveals lane markings, crossings, sidewalks, parking, cycle and bus lanes, turn arrows and signals.

## Change a palette

Edit `tiles/reroute.py`, which uses the layer rules and sprite references in `tiles/streets.json`. Run `python3 tiles/reroute.py` after editing the generator or updating rustile's street style, then `docker compose restart martin` and reload the viewer. Style changes alone need no tile rebuild. Commit both generated JSON files. `mise run check` checks that they are current and `mise run viewer:check` validates them against the MapLibre style specification.
