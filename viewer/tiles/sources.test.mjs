import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { classify, configureStyle, selection } from './sources.js';

const streetStyle = JSON.parse(readFileSync(new URL('./streets.json', import.meta.url)));
const base = ['buildings', 'streets', 'street_labels', 'pois'];
const indoor = ['indoor_areas', 'indoor_complexes'];
const streets = ['street_surfaces'];
function archive(id, names, content_type = 'application/vnd.maplibre-tile') {
  return classify(id, { content_type }, { vector_layers: names.map(id => ({ id })) });
}

function style(archives, query, show3d = false) {
  const sources = selection(archives, new URLSearchParams(query));
  const layers = [...base, ...indoor].map(name => ({
    id: name.replaceAll('_', '-'), source: 'sb', 'source-layer': name,
    type: name === 'street_labels' ? 'symbol' : name === 'pois' ? 'circle' : 'fill',
  }));
  return configureStyle({ sources: {}, layers }, sources, streetStyle, 'http://localhost:3000', show3d);
}

const split = [
  archive('region-streets-only', streets, 'application/x-protobuf'),
  archive('region-indoor-only', indoor),
  archive('region', base),
  archive('other', base),
];

test('matching standalone archives draw detail while the basemap keeps road names', () => {
  const { sources, layers } = style(split, 'source=region');
  assert.equal(sources.sb.encoding, 'mlt');
  assert.equal(sources.streets.encoding, 'mvt');
  assert.equal(sources.indoor.url, 'http://localhost:3000/region-indoor-only');
  assert.equal(layers.find(l => l.id === 'streets').maxzoom, 16);
  assert.deepEqual(layers.filter(l => l['source-layer'] === 'street_labels').map(l => l.source), ['sb']);
  assert.ok(layers.some(l => l.source === 'streets' && l['source-layer'] === 'lane_markings'));
  assert.ok(layers.some(l => l.source === 'indoor' && l.id === 'indoor-complexes'));
});

test('disabled and unmatched overlays leave the basemap usable at every zoom', () => {
  for (const query of ['source=region&streets=&indoor=', 'source=other']) {
    const { sources, layers } = style(split, query);
    assert.deepEqual(Object.keys(sources), ['sb']);
    assert.equal(layers.find(l => l.id === 'streets').maxzoom, undefined);
    assert.ok(!layers.some(l => l.id.startsWith('indoor-')));
  }
  const override = style(split, 'source=other&indoor=region-indoor-only');
  assert.deepEqual(Object.keys(override.sources), ['sb', 'indoor']);
});

test('combined archives reuse the basemap source and show outdoor POIs', () => {
  const { sources, layers } = style([archive('all', [...base, ...indoor, ...streets])], '');
  assert.deepEqual(Object.keys(sources), ['sb']);
  assert.ok(layers.some(l => l.id.startsWith('detail-')));
  assert.ok(layers.every(l => l.source === 'sb'));
  assert.deepEqual(layers.find(l => l.id === 'pois').filter, undefined);
});

test('construction stays dashed on the basemap above the lane transition', () => {
  for (const query of ['source=region', 'source=region&streets=']) {
    const { layers } = style(split, query);
    const works = layers.find(l => l.id === 'construction');
    assert.equal(works.source, 'sb');
    assert.equal(works.maxzoom, undefined);
    assert.ok(works.paint['line-dasharray']);
    assert.deepEqual(works.filter, ['==', ['get', 'kind'], 'construction']);
    assert.deepEqual(layers.find(l => l.id === 'streets').filter, ['!=', ['get', 'kind'], 'construction']);
  }
});

test('3D uses basemap measurements and hides indoor layers only while enabled', () => {
  for (const fields of [{ height: 'Number' }, { levels: 'Number' }]) {
    const city = classify('city', {}, {
      vector_layers: [...base, ...indoor].map(id => ({ id, fields: id === 'buildings' ? fields : {} })),
    });
    for (const enabled of [false, true]) {
      const { layers } = style([city], '', enabled);
      const extrusion = layers.find(l => l.id === 'buildings-3d');
      assert.equal(extrusion.type, 'fill-extrusion');
      assert.equal(extrusion.source, 'sb');
      assert.equal(extrusion.layout.visibility, enabled ? 'visible' : 'none');
      assert.equal(layers.find(l => l.id === 'indoor-areas').layout?.visibility === 'none', enabled);
      assert.equal(!!layers.find(l => l.id === 'pois').filter, false);
      assert.equal(layers.find(l => l.id === 'buildings').layout?.visibility === 'none', enabled);
      assert.ok(extrusion.layout['fill-extrusion-rounded-corner-distance'] > 0);
      assert.ok(extrusion.paint['fill-extrusion-ambient-occlusion-wall-intensity'] > 0);
      assert.ok(extrusion.paint['fill-extrusion-ambient-occlusion-wall-radius'] > 0);
    }
  }
});

test('footprints without measurements get one storey above their base', () => {
  const { layers } = style(split, 'source=region', true);
  const extrusion = layers.find(l => l.id === 'buildings-3d');
  assert.equal(extrusion.layout.visibility, 'visible');
  assert.equal(extrusion.filter, undefined);
  const height = extrusion.paint['fill-extrusion-height'];
  assert.deepEqual(height[1], ['get', 'height']);
  const top = height[2][1];
  assert.deepEqual(top.slice(0, 3), ['case', ['has', 'levels'], ['*', 3, ['get', 'levels']]]);
  assert.deepEqual(top[3], ['+', extrusion.paint['fill-extrusion-base'][1], 3]);
});

test('maps without a buildings layer keep indoor overlays usable on 3D links', () => {
  const { layers } = style([archive('region', ['streets', ...indoor])], '', true);
  assert.ok(!layers.some(l => l.id === 'buildings-3d'));
  assert.notEqual(layers.find(l => l.id === 'indoor-areas').layout?.visibility, 'none');
});

test('3D buildings cover streets and markings but leave names visible', () => {
  for (const combined of [false, true]) {
    const city = classify('city', {}, {
      vector_layers: [...base, ...(combined ? streets : [])].map(id => ({
        id, fields: id === 'buildings' ? { height: 'Number' } : {},
      })),
    });
    for (const enabled of [false, true]) {
      const { layers } = style([city, split[0]], 'source=city&streets=' +
        (combined ? 'city' : 'region-streets-only'), enabled);
      const ids = layers.map(l => l.id);
      const buildings = ids.indexOf('buildings-3d');
      assert.ok(ids.some(id => id.startsWith('detail-')));
      assert.ok(buildings > ids.lastIndexOf('construction'));
      assert.ok(ids.every((id, i) => !id.startsWith('detail-') || i < buildings));
      assert.ok(buildings < ids.indexOf('street-labels'));
    }
  }
});

test('the viewer can change archive and floor modes without leaking styles', async () => {
  const { render } = await import('./archives.js');
  const city = archive('city', [...base, ...indoor, ...streets]);
  const draw = (params, buildings) => render([city], new URLSearchParams(params), 'http://localhost:3000', buildings);
  const original = draw('', false);
  assert.equal(original.floors, 'sb');
  const raised = draw('', true);
  assert.equal(raised.floors, undefined);
  assert.equal(raised.style.layers.find(l => l.id === 'indoor-complexes').layout.visibility, 'none');
  assert.notEqual(original.style.layers.find(l => l.id === 'indoor-complexes').layout?.visibility, 'none');
  const plain = draw('streets=&indoor=', false);
  assert.equal(plain.floors, undefined);
  assert.equal(plain.style.sprite, undefined);
});

test('the picker scopes fractional floors and duplicate places to the selected complex', async t => {
  const { floorPicker } = await import('./archives.js');
  const handlers = new Map(), filters = new Map();
  const underground = { complex_id: 'w90000000001', levels: '-2;-0.5', default_level: -0.5, underground: true, area_m2: 900 };
  const mall = { complex_id: 'r13', levels: '0;1', default_level: 0, area_m2: 600 };
  let hits = [underground, underground, mall];
  let zoom = 17;
  let loaded = ['n11'];
  const map = {
    on: (event, fn) => handlers.set(event, fn), off: event => handlers.delete(event),
    triggerRepaint() {}, getZoom: () => zoom, getLayer: () => true, getSource: () => true,
    project: p => p, getCenter: () => [0, 0],
    queryRenderedFeatures: () => hits.map(properties => ({ properties })),
    querySourceFeatures: (source, { filter }) => {
      assert.equal(source, 'indoor');
      const places = filter[2] === 'r13' ? ['n10'] : loaded;
      return places.map(source_id => ({ properties: { source_id } }));
    },
    setFilter: (id, filter) => filters.set(id, filter),
  };
  const buttons = { children: [], append(b) { this.children.push(b); }, replaceChildren() { this.children = []; } };
  const box = { children: [{}, buttons] };
  const previous = globalThis.document;
  globalThis.document = { createElement: () => ({ setAttribute() {} }) };
  t.after(() => { globalThis.document = previous; });
  const stop = floorPicker(map, 'indoor', box);
  handlers.get('idle')();
  assert.deepEqual(buttons.children.map(b => b.textContent), ['-0.5', '-2', 'Outdoors']);
  assert.deepEqual(filters.get('indoor-areas'), ['==', ['get', 'complex_id'], '']);
  buttons.children[0].onclick();
  const expected = ['all', ['==', ['get', 'complex_id'], underground.complex_id], ['==', ['get', 'level'], -0.5]];
  for (const id of ['indoor-areas', 'indoor-points', 'indoor-walls', 'indoor-labels-names']) {
    assert.deepEqual(filters.get(id), expected);
  }
  assert.deepEqual(filters.get('pois')[1][2], ['literal', ['n11']]);
  loaded = ['n12', 'n11', 'n12'];
  handlers.get('idle')();
  assert.deepEqual(filters.get('pois')[1][2], ['literal', ['n11', 'n12']]);
  handlers.get('click')({ point: [0, 0] });
  assert.equal(filters.get('indoor-areas')[1][2], 'r13');
  assert.deepEqual(filters.get('pois')[1][2], ['literal', ['n10']]);
  buttons.children.at(-1).onclick();
  assert.equal(filters.get('pois'), null);
  buttons.children[0].onclick();
  zoom = 14;
  handlers.get('move')();
  handlers.get('idle')();
  assert.equal(box.hidden, true);
  assert.equal(filters.get('pois'), null);
  zoom = 17;
  hits = [];
  handlers.get('move')();
  handlers.get('idle')();
  assert.equal(box.hidden, true);
  stop();
  assert.equal(handlers.size, 0);
});
