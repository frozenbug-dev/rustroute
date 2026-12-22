"""Generate both Martin styles from the icon palettes and rustile's street geometry style."""

import argparse
import json
from pathlib import Path

STYLES = Path(__file__).parent / "styles"
STREETS = json.loads((STYLES / "streets.json").read_text())
KIND = ["get", "kind"]

# Light and dark share a layer stack. Reserve the saturated navigation blue for
# the route and transit stops, with a separate cyan scale for depth in metres.
PALETTE = {
    "route": ("#265AFF", "#467BFF"),
    "ground": ("#FFFCF1", "#182339"),
    "residential": ("#F4F7FA", "#182339"),
    "building": ("#CED8E2", "#24324B"),
    "roof_edge": ("#BBCAD9", "#2D3F5C"),
    "road": ("#A6B7CC", "#354561"),
    "arterial": ("#829DBF", "#536F98"),
    "edge": ("#FFFFFF", "#536581"),
    "lane": ("#FFFFFF", "#8194AE"),
    "crossing": ("#F9FCFF", "#9DAEC5"),
    "forest": ("#90E1B1", "#17544C"),
    "park": ("#A0E6BB", "#13483F"),
    "path": ("#CBF4D6", "#25665A"),
    "grass": ("#BCECCC", "#1C433E"),
    "field": ("#FAF7E5", "#1D333A"),
    "wetland": ("#A6DDD2", "#17434B"),
    "sand": ("#F4E9CD", "#453F3C"),
    "rock": ("#F5F1E2", "#333848"),
    "bare": ("#EEDFC6", "#443B39"),
    "site": ("#DBE2EC", "#202E46"),
    "water": ("#87CEF4", "#11436B"),
    "shelf": ("#72BEEB", "#103B60"),
    "deep": ("#4999D9", "#0B2549"),
    "trench": ("#2D6CC1", "#06132E"),
    "marine": ("#174C7B", "#9ADAF9"),
    "ink": ("#233853", "#F0F6FF"),
    "muted": ("#506580", "#ADC0DC"),
    "halo": ("#F9FCFF", "#111C30"),
    "shadow": ("#354561", "#091832"),
    "border": ("#827895", "#9187AF"),
    "rail": ("#7C869C", "#75849C"),
    "walk": ("#DAE4EF", "#42546F"),
    "tunnel": ("#C0CDDC", "#283751"),
    "gravel": ("#CCBFA8", "#574F46"),
    "cycle": ("#66CFB3", "#177B70"),
    "bus": ("#E9A397", "#88475B"),
    "signal": ("#DA533E", "#FF976F"),
}


def zoom(*stops):
    return ["interpolate", ["linear"], ["zoom"], *stops]


def kinds(*values):
    return ["in", KIND, ["literal", list(values)]]


def layer(layer_id, source_layer, kind, paint, *, start=0, end=None, where=None, layout=None):
    item = {"id": layer_id, "type": kind, "source": "streets", "source-layer": source_layer}
    if start:
        item["minzoom"] = start
    if end:
        item["maxzoom"] = end
    if where:
        item["filter"] = where
    if layout:
        item["layout"] = layout
    item["paint"] = paint
    return item


def fill(name, source, color, **options):
    return layer(name, source, "fill", {"fill-color": color}, **options)


def line(name, source, color, width, *, dash=None, opacity=1, **options):
    paint = {"line-color": color, "line-width": width}
    if opacity != 1:
        paint["line-opacity"] = opacity
    if dash:
        paint["line-dasharray"] = dash
    return layer(name, source, "line", paint, layout={"line-join": "round"}, **options)


def overview(c):
    # WorldCover combines exposed rock and sand into a single bare-ground class.
    # At regional scale OSM can distinguish the two, including beach and scree.
    yield {
        "id": "world-cover", "type": "fill", "source": "world-cover", "source-layer": "landcover",
        "maxzoom": 9,
        "paint": {
            "fill-color": ["match", KIND, "forest", c["forest"],
                           ["grassland", "heath", "scrub"], c["grass"],
                           ["marsh", "swamp"], c["wetland"], "bare_rock", c["bare"],
                           "glacier", c["crossing"], "water", c["water"],
                           "farmland", c["field"], "transparent"],
            "fill-opacity": zoom(0, 0.65, 5, 0.8, 8, 0.65, 9, 0),
            "fill-antialias": False,
        },
    }
    yield {
        "id": "regional-cover", "type": "fill", "source": "regional-cover", "source-layer": "landcover",
        "minzoom": 8, "maxzoom": 11,
        "paint": {
            "fill-color": ["match", ["get", "class"], "wood", c["forest"], "grass", c["grass"],
                           "wetland", c["wetland"], "sand", c["sand"], "rock", c["rock"],
                           "ice", c["crossing"], "transparent"],
            "fill-opacity": zoom(8, 0, 9, 1),
        },
    }


def geography(c):
    yield {"id": "background", "type": "background", "paint": {"background-color": c["ground"]}}
    yield from overview(c)
    # Draw parks above larger residential polygons regardless of source order.
    yield fill("residential", "land", c["residential"], start=10, where=kinds("residential"))
    yield fill("districts", "land", c["site"], start=10,
               where=kinds("industrial", "railway", "commercial", "retail", "garages", "quarry"))
    yield fill("fields", "land", c["field"], start=10,
               where=kinds("farmland", "farmyard", "allotments", "vineyard", "orchard", "plant_nursery"))
    yield fill("nature", "land", [
        "match", KIND, "forest", c["forest"],
        ["park", "garden", "playground", "recreation_ground", "golf_course"], c["park"],
        ["grass", "meadow", "scrub", "heath", "grassland", "village_green", "cemetery", "grave_yard"], c["grass"],
        ["swamp", "bog", "string_bog", "wet_meadow", "marsh"], c["wetland"],
        ["beach", "sand", "shingle"], c["sand"], ["bare_rock", "scree"], c["rock"], "transparent",
    ], start=7)
    yield fill("sites", "sites", ["match", KIND, "sports_centre", c["grass"], c["site"]], start=14)
    yield fill("ocean", "ocean", c["water"])
    # Natural Earth polygons are nested and the deeper ones sort last.
    yield layer("bathymetry", "bathymetry", "fill", {
        "fill-color": ["interpolate", ["linear"], ["get", "depth"],
                       200, c["shelf"], 4000, c["deep"], 10000, c["trench"]],
        "fill-opacity": zoom(7, 1, 9, 0), "fill-antialias": False,
    }, end=9)
    yield fill("lakes", "water_polygons", ["match", KIND, "glacier", c["crossing"], c["water"]])
    yield line("rivers", "water_lines", c["water"], zoom(9, 0.8, 14, 3, 18, 12, 21, 64),
               start=9, where=kinds("river", "canal"))
    yield line("streams", "water_lines", c["water"], zoom(14, 0.8, 18, 3, 21, 18),
               start=14, where=kinds("stream", "ditch"))
    for feature in ("pier", "dam"):
        yield fill(feature + "-areas", feature + "_polygons", c["building"], start=12)
        yield line(feature, feature + "_lines", c["building"], zoom(12, 1, 16, 5, 20, 42), start=12)
    yield line("ferries", "ferries", c["marine"], 1.4, start=10, dash=[3, 3])
    yield line("regions", "boundaries", c["border"], 1, start=7, dash=[4, 3], opacity=0.6,
               where=["==", ["get", "admin_level"], 4])
    for disputed in (False, True):
        yield line("disputed" if disputed else "borders", "boundaries", c["border"],
                   zoom(1, 0.6, 6, 1.6, 12, 2.5), dash=[3, 2] if disputed else None,
                   where=["all", ["==", ["get", "admin_level"], 2],
                          ["!=", ["get", "maritime"], True], ["==", ["get", "disputed"], disputed]])
    yield layer("buildings", "buildings", "fill", {
        "fill-color": c["building"], "fill-outline-color": c["roof_edge"],
        "fill-opacity": zoom(14, 0.55, 15, 1),
    }, start=14)


def roads(c):
    yield fill("street-areas", "street_polygons", c["walk"], start=11)
    yield line("airfields", "streets", c["road"], zoom(11, 2, 15, 12, 19, 144),
               start=11, where=kinds("runway", "taxiway"))
    yield line("tracks", "streets", c["gravel"], zoom(13, 1, 16, 3, 20, 40),
               start=13, where=kinds("track"), dash=[3, 1])
    yield line("cables", "aerialways", c["rail"], 1.3, start=12, dash=[4, 2])
    yield fill("bridge-outlines", "bridges", c["roof_edge"], start=12, end=16)
    # Centre lines give way to the actual carriageway widths on the z15 tiles.
    classes = [
        ("paths", ["path", "footway", "steps", "pedestrian"], "path", 13, 0.8, 2.2),
        ("cycleways", ["cycleway"], "cycle", 13, 1, 2.5),
        ("service", ["service", "living_street"], "road", 13, 0.9, 3.5),
        ("local", ["residential", "unclassified", "busway", "bus_guideway"], "road", 12, 0.65, 5),
        ("secondary", ["secondary", "tertiary"], "road", 9, 1.1, 7),
        ("primary", ["primary"], "arterial", 8, 1.3, 8),
        ("highways", ["motorway", "trunk"], "arterial", 5, 1.4, 10),
    ]
    for casing in (True, False):
        for name, values, tone, start, thin, wide in classes:
            if casing and tone in ("path", "cycle"):
                continue
            extra = 1.8 if casing else 0
            width = ["interpolate", ["exponential", 1.5], ["zoom"],
                     start, thin + extra / 2, 15.9, wide + extra]
            color = c["edge"] if casing else ["case", ["==", ["get", "tunnel"], True],
                                             c["tunnel"], c[tone]]
            yield line(name + ("-edge" if casing else ""), "streets", color, width,
                       start=14 if casing else start, end=16,
                       opacity=zoom(15.5, 1, 16, 0), where=kinds(*values))


def railways(c):
    # Keep surface rail above ground-level streets, below bridge decks.
    for name, color, width, dash in (("rail", "rail", 3, None), ("ties", "ground", 1.5, [3, 3])):
        yield line(name, "streets", c[color], zoom(8, 0.5, 15, width, 19, width * 4),
                   start=8, dash=dash, opacity=0.8,
                   where=["all", ["==", ["get", "rail"], True],
                          ["!=", ["get", "tunnel"], True], ["!=", KIND, "subway"]])


def details(c):
    # Keep rustile's geometry filters, widths, arrow rotations and draw order.
    # Fail on a new colour so updates cannot leak light surfaces into dark mode.
    tones = {
        "#7c888c": "edge", "#838f93": "road", "#cbdadf": "walk", "#8a9ca3": "rail",
        "#fffdf1": "lane", "#8a7b63": "gravel", "#cbbd9f": "sand", "#86d2c0": "cycle",
        "#e19d91": "bus", "#ff775d": "signal", "#263b42": "shadow", "#c8d6d4": "lane",
        "#b4bfc3": "tunnel", "#dbe6ea": "walk", "#dce6e6": "edge",
    }

    def recolor(value):
        if isinstance(value, list):
            return [recolor(item) for item in value]
        if isinstance(value, str) and value.startswith("#"):
            return c[tones[value]]
        return value

    for original in STREETS["layers"]:
        name = original["id"]
        if original["type"] == "background" or name == "label-street-names":
            continue
        if name == "bridge-shadow":
            yield from railways(c)
            yield fill("bridge-decks", "bridge_areas", c["roof_edge"], start=16)
        kind = original["type"]
        item = dict(original, id="detail-" + name, minzoom=max(15.5, original.get("minzoom", 0)))
        paint = {key: recolor(v) for key, v in original.get("paint", {}).items()}
        if name in ("crossings", "crossings-legacy", "bridge-crossings", "bridge-crossings-legacy"):
            paint[kind + "-color"] = c["crossing"]
            paint[kind + "-opacity"] = 0.94
        if name in ("walking", "bridge-walking"):
            paint["fill-color"] = ["case", kinds("path", "footway"), c["path"], paint["fill-color"]]
        if item["minzoom"] < 16 and "fill-pattern" not in paint:
            key = kind + "-opacity"
            paint[key] = zoom(15.5, 0, 16, paint.get(key, 1))
        if paint:
            item["paint"] = paint
        yield item


def labels(c):
    def text(name, source, size, color="ink", *, field="name", bold=False, along=False,
             layout=None, **options):
        placement = {"text-field": ["get", field], "text-size": size, "text-padding": 4,
                     "text-font": ["Noto Sans Bold" if bold else "Noto Sans Regular"]}
        if along:
            placement.update({"symbol-placement": "line", "symbol-spacing": 350})
        placement.update(layout or {})
        return layer(name, source, "symbol", {
            "text-color": c[color], "text-halo-color": c["halo"], "text-halo-width": 1.6,
            "text-halo-blur": 0.5,
        }, layout=placement, **options)

    # MapLibre places the last symbol layers first. Street names and towns
    # should never have to compete with house numbers or minor businesses.
    yield text("numbers", "addresses", zoom(17, 10, 20, 14), "muted", start=17, field="housenumber")
    yield text("pois", "pois", zoom(16, 11, 19, 14), "muted", start=16, where=["has", "name"],
               layout={"text-max-width": 9, "text-padding": 8})
    yield text("squares", "streets_polygons_labels", 12, "muted", start=15)
    yield text("river-names", "water_lines_labels", 12, "marine", along=True, start=12)
    yield text("lake-names", "water_polygons_labels", zoom(6, 11, 16, 15), "marine", start=4)
    local = kinds("bus_stop", "tram_stop")
    for name, start, where in (("stations", 13, ["!", local]), ("stops", 15, local)):
        yield layer(name, "public_transport", "circle", {
            "circle-color": c["route"], "circle-radius": zoom(13, 2, 18, 4),
            "circle-stroke-color": "#FFFFFF", "circle-stroke-width": 1.3,
        }, start=start, where=where)
        yield text(name + "-names", "public_transport", 12, start=start, where=where,
                   layout={"text-anchor": "top", "text-offset": [0, 0.55]})
    yield text("exits", "street_labels_points", 12, "muted", field="ref", start=12, bold=True)
    yield text("route-numbers", "street_labels", 11, "ink", field="ref", start=10, end=15,
               along=True, bold=True, where=kinds("motorway", "trunk", "primary"))
    yield text("street-names", "street_labels", zoom(12, 11, 16, 12.5, 19, 16), start=12,
               along=True, where=["all", ["has", "name"], ["!", kinds("subway", "rail", "tram",
                                "light_rail", "monorail", "narrow_gauge", "funicular")]])
    yield text("district-names", "place_labels", zoom(11, 11, 15, 15), "muted", start=11, end=17,
               where=kinds("suburb", "quarter", "neighbourhood", "locality", "island"),
               layout={"text-transform": "uppercase", "text-letter-spacing": 0.1, "text-padding": 16})
    yield text("villages", "place_labels", zoom(10, 11, 15, 15), start=10, end=16,
               where=kinds("village", "hamlet", "isolated_dwelling", "farm"))
    yield text("region-names", "boundary_labels", 12, "muted", start=6, end=10,
               where=["==", ["get", "admin_level"], 4], layout={"text-letter-spacing": 0.12})
    yield text("towns", "place_labels", zoom(7, 11, 13, 16), start=7, end=15, where=kinds("town"))
    marine = kinds("ocean", "sea", "gulf", "bay", "strait", "channel", "sound", "lagoon",
                   "fjord", "inlet", "reef", "river", "water", "lake")
    for sea in (True, False):
        # A range covers more than its label point. Try several placements
        # around it so a nearby town needn't hide the entire range.
        yield text("marine" if sea else "physical", "physical_labels",
                   ["interpolate", ["linear"], ["get", "rank"], 0, 17 if sea else 15, 6, 11],
                   "marine" if sea else "muted", where=marine if sea else ["!", marine],
                   layout={"text-letter-spacing": 0.09, "text-padding": 6,
                           "text-variable-anchor": ["center", "top", "bottom", "left", "right",
                                                    "top-left", "bottom-right", "top-right", "bottom-left"],
                           "text-radial-offset": 0.7})
    yield text("cities", "place_labels", zoom(4, 12, 9, 16, 13, 23), bold=True, start=4, end=14,
               where=kinds("capital", "state_capital", "city"), layout={"text-padding": 9})
    yield text("countries", "boundary_labels", zoom(1, 11, 5, 15, 7, 19), bold=True, end=8,
               where=["==", ["get", "admin_level"], 2],
               layout={"text-letter-spacing": 0.08, "text-transform": "uppercase"})


def style(theme):
    c = {name: pair[theme == "dark"] for name, pair in PALETTE.items()}
    source = dict(STREETS["sources"]["streets"], minzoom=0,
                  attribution="© OpenStreetMap contributors · Natural Earth")
    header = {
        "version": 8, "name": "reroute-" + theme,
        "metadata": {"reroute:route-color": c["route"]},
        "center": [26.0969, 44.4469], "zoom": 16,
        "sprite": STREETS["sprite"], "glyphs": STREETS["glyphs"],
        "sources": {
            "streets": source,
            "world-cover": {
                "type": "vector",
                "tiles": ["/world-cover/{z}/{x}/{y}"],
                "minzoom": 0, "maxzoom": 8,
                "attribution": '<a href="https://versatiles.org/">VersaTiles</a> · '
                               '<a href="https://esa-worldcover.org/en/data-access">© ESA WorldCover 2021</a> '
                               '(<a href="https://creativecommons.org/licenses/by/4.0/">CC BY 4.0</a>)',
            },
            "regional-cover": {
                "type": "vector",
                "tiles": ["/regional/{z}/{x}/{y}"],
                "minzoom": 8, "maxzoom": 10,
                "attribution": '<a href="https://openfreemap.org/">OpenFreeMap</a> · '
                               '<a href="https://openmaptiles.org/">OpenMapTiles</a> · '
                               '<a href="https://www.openstreetmap.org/copyright">© OpenStreetMap contributors</a>',
            },
        },
    }
    layers = [*geography(c), *roads(c), *details(c), *labels(c)]
    # One layer per line keeps generated diffs local to the changed rules.
    rows = ",\n".join("    " + json.dumps(item, ensure_ascii=False) for item in layers)
    return json.dumps(header, indent=2, ensure_ascii=False)[:-2] + ',\n  "layers": [\n' + rows + '\n  ]\n}\n'


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the committed styles are stale")
    args = parser.parse_args()
    for theme in ("light", "dark"):
        path = STYLES / f"reroute-{theme}.json"
        data = style(theme)
        if args.check:
            spec = json.loads(data)
            assets = [spec["glyphs"], spec["sprite"]]
            for source in spec["sources"].values():
                if "url" in source:
                    assets.append(source["url"])
                assets.extend(source.get("tiles", []))
            if any(not url.startswith("/") or url.startswith("//") for url in assets):
                raise SystemExit(f"{path.name} must load all map resources from Martin")
            if path.read_text() != data:
                raise SystemExit(f"Run python3 martin/reroute.py to update {path.name}")
        else:
            path.write_text(data)
