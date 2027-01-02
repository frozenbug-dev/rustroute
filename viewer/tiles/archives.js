import { classify, selection, configureStyle } from './sources.js';
import streetStyle from './streets.json' with { type: 'json' };

const lineColor = ['match', ['get', 'kind'],
  ['motorway', 'trunk'], '#e892a2', 'primary', '#fcd6a4', ['secondary', 'tertiary'], '#f7fabf',
  ['rail', 'narrow_gauge', 'tram', 'light_rail', 'subway', 'funicular', 'monorail'], '#707070',
  ['footway', 'path', 'steps', 'cycleway', 'track', 'pedestrian'], '#c88', '#ffffff'];
// Zoom must be the top-level input, so the casing gets its own expression (`extra` px wider).
const lineWidth = (extra = 0) => ['interpolate', ['exponential', 1.6], ['zoom'],
  5, ['+', extra, ['match', ['get', 'kind'], ['motorway', 'trunk'], 1, 0.3]],
  14, ['+', extra, ['match', ['get', 'kind'], ['motorway', 'trunk', 'primary'], 8,
    ['secondary', 'tertiary'], 6, ['footway', 'path', 'steps', 'cycleway'], 1.2, 4]]];

const hidden = ['==', ['get', 'complex_id'], ''];
const byId = id => ['==', ['get', 'complex_id'], id];
const indoorLayers = [
  { id: 'indoor-areas', type: 'fill', source: 'sb', 'source-layer': 'indoor_areas',
    paint: { 'fill-color': ['match', ['get', 'kind'], 'level', '#f7f4ef', 'corridor', '#ffffff',
               'wall', '#6d6259', 'area', '#f3ead9', '#fbe3c0'],
             'fill-outline-color': '#a08c78' } },
  { id: 'indoor-walls', type: 'line', source: 'sb', 'source-layer': 'indoor_lines',
    paint: { 'line-color': ['match', ['get', 'kind'], 'wall', '#6d6259',
               ['steps', 'escalator'], '#c0504d', '#5b8db8'],
             'line-width': ['interpolate', ['linear'], ['zoom'], 15, 1, 20, 3] } },
  { id: 'indoor-points', type: 'circle', source: 'sb', 'source-layer': 'indoor_points', minzoom: 16,
    paint: { 'circle-radius': ['match', ['get', 'kind'], ['door', 'entrance'], 2.5, 4],
             'circle-color': ['match', ['get', 'kind'], ['door', 'entrance'], '#6d6259',
               'elevator', '#2b5d8a', '#b5651d'],
             'circle-stroke-color': '#fff', 'circle-stroke-width': 1 } },
  ...['indoor_points', 'indoor_labels'].map((layer) => (
    { id: `${layer.replace("_", "-")}-names`, type: 'symbol', source: 'sb', 'source-layer': layer, minzoom: 17,
      layout: { 'text-field': ['coalesce', ['get', 'name'], ['get', 'ref'], ''],
                'text-font': ['Open Sans Semibold'], 'text-size': 11, 'text-max-width': 7,
                ...(layer === 'indoor_points' && { 'text-offset': [0, 0.6], 'text-anchor': 'top' }) },
      paint: { 'text-color': '#4a3b2c', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } })),
];

// Keep discovery independent of entering a floor. A click cycles through stacked
// complexes. A pan keeps the current choice for as long as it remains under the centre.
export function floorPicker(map, source, box) {
  const [title, buttons] = box.children;
  let active;
  let floor = null;
  let moved = true;
  let applied;
  let suppressed = '';

  function draw() {
    const id = active?.complex_id;
    const key = JSON.stringify([id, floor]);
    if (applied !== key) {
      applied = key;
      box.hidden = !active;
      const filter = floor === null ? hidden : ['all', byId(id), ['==', ['get', 'level'], floor]];
      for (const layer of indoorLayers) map.setFilter(layer.id, filter);
      map.setFilter('indoor-outline', active ? byId(id) : hidden);
      buttons.replaceChildren();
      if (active) {
        title.textContent = active.name || 'Indoor map';
        const levels = active.levels.split(';').map(Number).reverse();
        for (const level of [...levels, null]) {
          const b = document.createElement('button');
          b.textContent = level === null ? 'Outdoors' : String(level);
          b.setAttribute('aria-pressed', String(level === floor));
          b.onclick = () => { floor = level; draw(); };
          buttons.append(b);
        }
      }
    }
    // Query only loaded tiles. A place on a different floor must also lose its
    // basemap dot, while a shop in a neighbouring building must keep its dot.
    if (!map.getLayer('pois')) return;
    const matches = floor === null ? [] : map.querySourceFeatures(source, {
      sourceLayer: 'indoor_points', filter: byId(id),
    });
    const ids = [...new Set(matches.map(f => f.properties.source_id).filter(Boolean))].sort();
    const next = ids.join(',');
    if (suppressed !== next) {
      suppressed = next;
      map.setFilter('pois', ids.length ? ['!', ['in', ['get', 'indoor_ref'], ['literal', ids]]] : null);
    }
  }

  function pick(point, cycle) {
    if (!map.getLayer('indoor-complexes') || !map.getSource(source)) return;
    const found = map.getZoom() < 15 ? [] : map.queryRenderedFeatures(point, { layers: ['indoor-complexes'] });
    const choices = [...new Map(found.map(f => [f.properties.complex_id, f.properties])).values()]
      .sort((a, b) => b.area_m2 - a.area_m2 || a.complex_id.localeCompare(b.complex_id));
    const current = choices.findIndex(c => c.complex_id === active?.complex_id);
    const chosen = choices[current < 0 ? 0 : cycle ? (current + 1) % choices.length : current];
    if (active?.complex_id !== chosen?.complex_id) {
      active = chosen;
      floor = !active || active.underground ? null : active.default_level;
    }
    moved = false;
    draw();
  }

  const move = () => { moved = true; };
  const click = event => pick(event.point, true);
  const idle = () => {
    if (moved) pick(map.project(map.getCenter()), false);
    else if (map.getSource(source) && map.getLayer('indoor-complexes')) draw();
  };
  map.on('move', move);
  map.on('click', click);
  map.on('idle', idle);
  map.triggerRepaint();
  return () => {
    map.off('move', move);
    map.off('click', click);
    map.off('idle', idle);
    box.hidden = true;
    buttons.replaceChildren();
  };
}

const pisteColor = ['match', ['get', 'difficulty'], 'novice', '#2e9e5b', 'easy', '#2b7fd0',
  'intermediate', '#d8433b', 'advanced', '#2a3342', ['expert', 'freeride', 'extreme'], '#e07b1a',
  '#7d5bc4'];

function style() {
  return {
    version: 8,
    sources: {},
    glyphs: 'https://demotiles.maplibre.org/font/{fontstack}/{range}.pbf',
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#f2efe9' } },
      { id: 'ocean', type: 'fill', source: 'sb', 'source-layer': 'ocean',
        paint: { 'fill-color': '#aad3df' } },
      // Bands stack: deeper ones lie on top of shallower ones, so the ocean darkens with depth.
      { id: 'bathymetry', type: 'fill', source: 'sb', 'source-layer': 'bathymetry',
        paint: { 'fill-color': '#1f5f8b', 'fill-opacity': 0.07, 'fill-antialias': false } },
      { id: 'land', type: 'fill', source: 'sb', 'source-layer': 'land', paint: {
        'fill-color': ['match', ['get', 'kind'],
          ['forest', 'park', 'garden', 'grass', 'meadow', 'village_green', 'recreation_ground',
           'golf_course', 'cemetery', 'grave_yard', 'scrub', 'heath', 'playground'], '#cdebb0',
          ['residential'], '#e0dfdf', ['industrial', 'railway', 'garages'], '#ebdbe8',
          ['commercial', 'retail'], '#f2dad9', ['beach', 'sand'], '#fff1ba', '#e8e4d8'] } },
      { id: 'water', type: 'fill', source: 'sb', 'source-layer': 'water_polygons',
        paint: { 'fill-color': '#aad3df' } },
      { id: 'sites', type: 'fill', source: 'sb', 'source-layer': 'sites',
        paint: { 'fill-color': '#f0e0e0', 'fill-opacity': 0.5 } },
      { id: 'piers', type: 'fill', source: 'sb', 'source-layer': 'pier_polygons',
        paint: { 'fill-color': '#f8f8f8' } },
      { id: 'dams', type: 'fill', source: 'sb', 'source-layer': 'dam_polygons',
        paint: { 'fill-color': '#adadad' } },
      { id: 'golf', type: 'fill', source: 'sb', 'source-layer': 'golf_areas', paint: {
        'fill-color': ['match', ['get', 'kind'], 'bunker', '#f2e2b0', 'water_hazard', '#aad3df',
          'green', '#8fd694', 'tee', '#9fd99a', 'rough', '#b5dd9c', '#aee09a'] } },
      { id: 'golf-holes', type: 'line', source: 'sb', 'source-layer': 'golf_holes',
        paint: { 'line-color': '#2e8f5e', 'line-width': 1, 'line-dasharray': [4, 3] } },
      { id: 'piste-areas', type: 'fill', source: 'sb', 'source-layer': 'piste_areas',
        paint: { 'fill-color': pisteColor, 'fill-opacity': 0.2 } },
      { id: 'street-polygons', type: 'fill', source: 'sb', 'source-layer': 'street_polygons',
        paint: { 'fill-color': '#f4f4f4', 'fill-outline-color': '#ccc' } },
      { id: 'water-lines', type: 'line', source: 'sb', 'source-layer': 'water_lines',
        paint: { 'line-color': '#aad3df', 'line-width': 1.5 } },
      { id: 'buildings', type: 'fill', source: 'sb', 'source-layer': 'buildings',
        paint: { 'fill-color': '#d9d0c9', 'fill-outline-color': '#c4b6ab' } },
      { id: 'street-casing', type: 'line', source: 'sb', 'source-layer': 'streets',
        filter: ['!', ['get', 'rail']],
        layout: { 'line-join': 'round', 'line-cap': 'round' },
        paint: { 'line-color': '#bbb', 'line-width': lineWidth(1.5) } },
      { id: 'streets', type: 'line', source: 'sb', 'source-layer': 'streets',
        layout: { 'line-join': 'round', 'line-cap': 'round' },
        paint: { 'line-color': lineColor, 'line-width': lineWidth() } },
      { id: 'ferries', type: 'line', source: 'sb', 'source-layer': 'ferries',
        paint: { 'line-color': '#6a8fd6', 'line-width': 1, 'line-dasharray': [4, 3] } },
      { id: 'pistes', type: 'line', source: 'sb', 'source-layer': 'piste_lines',
        paint: { 'line-color': pisteColor, 'line-width': 2 } },
      { id: 'aerialways', type: 'line', source: 'sb', 'source-layer': 'aerialways',
        paint: { 'line-color': '#555', 'line-width': 1 } },
      { id: 'boundaries', type: 'line', source: 'sb', 'source-layer': 'boundaries',
        filter: ['!', ['get', 'maritime']],
        paint: { 'line-color': '#9e6a9e',
                 'line-width': ['match', ['get', 'admin_level'], 2, 2, 4, 1.2, 0.6],
                 'line-dasharray': [3, 2] } },
      { id: 'pois', type: 'circle', source: 'sb', 'source-layer': 'pois',
        paint: { 'circle-radius': 3, 'circle-color': '#734a08', 'circle-stroke-color': '#fff',
                 'circle-stroke-width': 1 } },
      // Keep the discovery fill queryable without obscuring surface streets.
      { id: 'indoor-complexes', type: 'fill', source: 'sb', 'source-layer': 'indoor_complexes',
        paint: { 'fill-opacity': 0.004 } },
      ...indoorLayers.map((l) => ({ ...l, filter: hidden })),
      // The outline of the complex whose floors are offered.
      { id: 'indoor-outline', type: 'line', source: 'sb', 'source-layer': 'indoor_complexes',
        filter: hidden,
        paint: { 'line-color': '#2b5d8a', 'line-width': 2 } },
      { id: 'places', type: 'circle', source: 'sb', 'source-layer': 'place_labels',
        paint: { 'circle-radius': 2, 'circle-color': '#333' } },
      { id: 'street-labels', type: 'symbol', source: 'sb', 'source-layer': 'street_labels',
        layout: { 'symbol-placement': 'line', 'text-field': ['get', 'name'],
                  'text-font': ['Open Sans Semibold'], 'text-size': 11 },
        paint: { 'text-color': '#555', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } },
      ...['aerialways', 'piste_lines', 'golf_labels'].map((layer) => (
        { id: `${layer}-labels`, type: 'symbol', source: 'sb', 'source-layer': layer, minzoom: 14,
          layout: { 'symbol-placement': layer === 'golf_labels' ? 'point' : 'line',
                    'text-field': ['coalesce', ['get', 'ref'], ['get', 'name'], ''],
                    'text-font': ['Open Sans Semibold'], 'text-size': 11 },
          paint: { 'text-color': '#333', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } })),
      { id: 'place-labels', type: 'symbol', source: 'sb', 'source-layer': 'place_labels',
        layout: { 'text-field': ['get', 'name'], 'text-font': ['Open Sans Semibold'],
                  'text-size': ['match', ['get', 'kind'], ['capital', 'state_capital', 'city'], 15,
                                'town', 13, 11], 'text-offset': [0, 0.6], 'text-anchor': 'top' },
        paint: { 'text-color': '#222', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } },
      { id: 'boundary-labels', type: 'symbol', source: 'sb', 'source-layer': 'boundary_labels',
        filter: ['==', ['get', 'admin_level'], 2],
        layout: { 'text-field': ['get', 'name'], 'text-font': ['Open Sans Semibold'],
                  'text-size': 16, 'text-transform': 'uppercase', 'text-letter-spacing': 0.2 },
        paint: { 'text-color': '#8a5a8a', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } },
      { id: 'physical-labels', type: 'symbol', source: 'sb', 'source-layer': 'physical_labels',
        layout: { 'text-field': ['get', 'name'], 'text-font': ['Open Sans Semibold'],
                  'symbol-sort-key': ['get', 'rank'], 'text-max-width': 8,
                  'text-size': ['match', ['get', 'kind'], ['continent', 'ocean'], 16, 'sea', 13, 11],
                  'text-transform': ['match', ['get', 'kind'], ['continent', 'ocean'], 'uppercase', 'none'],
                  'text-letter-spacing': ['match', ['get', 'kind'], ['continent', 'ocean'], 0.3, 0.05] },
        paint: { 'text-color': ['match', ['get', 'kind'],
                   ['ocean', 'sea', 'gulf', 'bay', 'strait', 'channel', 'sound', 'lagoon', 'fjord',
                    'inlet', 'reef', 'river', 'water'], '#3b6e8f',
                   'continent', '#6b5a48', '#8a7560'],
                 'text-halo-color': 'rgba(255,255,255,0.7)', 'text-halo-width': 1.2 } },
    ],
  };
}

async function json(url) {
  const response = await fetch(url);
  if (!response.ok) throw Error(`${url}: ${response.statusText}`);
  return response.json();
}

export async function discover(MARTIN) {
  const catalog = (await json(`${MARTIN}/catalog`)).tiles;
  const archives = (await Promise.all(Object.entries(catalog).map(async ([id, entry]) => {
    try {
      return classify(id, entry, await json(`${MARTIN}/${encodeURIComponent(id)}`));
    } catch (error) {
      console.warn(error);
    }
  }))).filter(Boolean);
  return archives;
}

export function render(archives, params, martin, buildings) {
  const selected = selection(archives, params);
  const {base, indoor} = selected;
  const show3d = buildings && base.buildings3d;
  return {
    selected,
    style: configureStyle(style(), selected, streetStyle, martin, show3d),
    floors: !show3d && indoor ? (indoor === base ? 'sb' : 'indoor') : undefined,
  };
}
