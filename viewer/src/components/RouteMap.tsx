import { Layer, Map, Marker, ScaleControl, Source } from '@vis.gl/react-maplibre'
import type { MapLayerMouseEvent, MapRef } from '@vis.gl/react-maplibre'
import type { ExpressionSpecification, StyleSpecification } from 'maplibre-gl'
import { setWorkerUrl } from 'maplibre-gl'
import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?url'
import type { Ref } from 'react'
import { useMemo, useState } from 'react'

import type { Arc } from '../lib/geometry'
import { allSteps, arcLabel } from '../lib/geometry'
import type { Review } from '../lib/review'
import { colorOf, issueOf } from '../lib/review'
import type { LiveLayer, LngLat, Route } from '../lib/types'

// MapLibre finds its worker next to its own module, which the production bundle does not copy;
// point it at the worker file as an asset instead.
setWorkerUrl(workerUrl)

/**
 * Right-drag (or Ctrl-drag) turns the map by the pointer's horizontal movement, the same way
 * anywhere on the map. MapLibre's default, 'circular', spins it like a wheel round the center,
 * so the same drag turns it one way above the center and the other way below.
 */
const DRAG_ROTATE = { around: 'center', movement: 'linear' } as const

export const MODE_COLOR = { car: '#4F46E5', bike: '#0F766E', walk: '#C2410C' } as const
/** The top of a raised button's gradient and its edge, per mode (styles.css: --mode-light, --mode-edge). */
export const MODE_LIGHT = { car: '#6366F1', bike: '#14857B', walk: '#D4520F' } as const
export const MODE_EDGE = { car: '#4338CA', bike: '#115E59', walk: '#9A3412' } as const
const LANE_ZOOM = 16
const EMPTY = { type: 'FeatureCollection' as const, features: [] }
const laneWidth = (extra: number): ExpressionSpecification =>
  ['interpolate', ['exponential', 2], ['zoom'], 15, 2.5 + extra, 17, 3.5 + extra, 19, 11 + 2 * extra, 22, 88 + 8 * extra]
const lineWidth = (lo: number, hi: number): ExpressionSpecification => ['interpolate', ['linear'], ['zoom'], 10, lo, 18, hi]
const round = { 'line-join': 'round', 'line-cap': 'round' } as const
const line = (coordinates: LngLat[]) => ({ type: 'Feature' as const, properties: {}, geometry: { type: 'LineString' as const, coordinates } })

/** A route point: A, B, or the via point at that index. */
export type Slot = 'a' | 'b' | number

interface Props {
  mapRef: Ref<MapRef>
  mapStyle: string | StyleSpecification | null
  initialView: { zoom: number; center: LngLat; padding?: { top: number; bottom: number; left: number; right: number } }
  route: Route | null
  arcs: Arc[]
  a: LngLat | null
  b: LngLat | null
  via: LngLat[]
  stepLine: LngLat[] | null
  live: LiveLayer | null
  overlay: GeoJSON.FeatureCollection | null
  reviewing: boolean
  review: Review
  /** A click on the map outside review mode, not on a maneuver. */
  onMapClick: (p: LngLat, shift: boolean) => void
  onDrag: (slot: Slot, p: LngLat) => void
  /** A right-click outside review mode (with where it happened, in px from the map's corner), or null to close the menu. */
  onContext: (at: { at: LngLat; x: number; y: number } | null) => void
  onArc: (index: number, range: boolean) => void
  onPoint: (p: LngLat) => void
  onUnpoint: (n: number, k: number) => void
  onManeuver: (step: number) => void
  onLoad: () => void
}

export function RouteMap(p: Props) {
  const [hover, setHover] = useState<{ index: number; text: string } | null>(null)
  const metadata = typeof p.mapStyle === 'object' ? p.mapStyle?.metadata : null
  const routeBlue = metadata && typeof metadata === 'object' && 'reroute:route-color' in metadata
    ? metadata['reroute:route-color'] : undefined
  const modeColor = p.route ? MODE_COLOR[p.route.mode] : '#333'
  const color = p.route?.mode === 'car' && typeof routeBlue === 'string' ? routeBlue : modeColor

  const arcFeatures = useMemo(() => ({
    type: 'FeatureCollection' as const,
    features: p.arcs.flatMap((arc) => {
      const issue = issueOf(p.review, arc.index)
      const props = { index: arc.index, ...(issue ? { color: colorOf(issue.n) } : {}) }
      return ([[arc.centre, false], [arc.laneLine, true]] as const)
        .filter(([c]) => c.length > 1)
        .map(([c, lane]) => ({ ...line(c), properties: { ...props, lane } }))
    }),
  }), [p.arcs, p.review])

  const maneuvers = useMemo(() => ({
    type: 'FeatureCollection' as const,
    features: allSteps(p.route).slice(1, -1).map((s, i) => ({
      type: 'Feature' as const, properties: { i: i + 1 }, geometry: { type: 'Point' as const, coordinates: s.maneuver.location },
    })),
  }), [p.route])

  const snaps = useMemo(() => ({
    type: 'FeatureCollection' as const,
    features: (p.route?.snaps ?? []).flatMap((s, i) => {
      const input = [p.a, ...p.via, p.b][i]
      return [
        { type: 'Feature' as const, properties: {}, geometry: { type: 'Point' as const, coordinates: s.location } },
        ...(input ? [line([input, s.location])] : []),
      ]
    }),
  }), [p.route, p.a, p.b, p.via])

  const onClick = (e: MapLayerMouseEvent) => {
    const f = e.features?.[0]
    const shift = e.originalEvent.shiftKey
    if (p.reviewing) {
      if (f && f.layer.id.startsWith('arcs-hit')) return p.onArc(f.properties.index as number, shift)
      return p.onPoint([e.lngLat.lng, e.lngLat.lat])
    }
    if (f?.layer.id === 'maneuvers') return p.onManeuver(f.properties.i as number)
    p.onMapClick([e.lngLat.lng, e.lngLat.lat], shift)
  }
  const onMove = (e: MapLayerMouseEvent) => {
    const f = p.reviewing ? e.features?.find((x) => x.layer.id.startsWith('arcs-hit')) : undefined
    if (!f) return hover && setHover(null)
    const arc = p.arcs[f.properties.index as number]
    if (!arc || hover?.index === arc.index) return
    const issue = issueOf(p.review, arc.index)
    setHover({ index: arc.index, text: `${arcLabel(arc)} · way ${arc.a.span.way}${issue ? ` · issue ${issue.n}` : ''}` })
  }

  const hoverFilter = (lane: boolean): ExpressionSpecification => ['all', ['==', ['get', 'lane'], lane], ['==', ['get', 'index'], hover?.index ?? -1]]
  const arcLayers = (lane: boolean) => {
    const zoom = lane ? { minzoom: LANE_ZOOM } : { maxzoom: LANE_ZOOM }
    const width = lane ? laneWidth(4) : lineWidth(7, 18)
    const sfx = lane ? '-lane' : ''
    return [
      <Layer key={`f${sfx}`} id={`arcs-flag${sfx}`} type="line" {...zoom} layout={{ 'line-join': 'round', 'line-cap': 'butt' }}
        filter={['all', ['==', ['get', 'lane'], lane], ['has', 'color']]} paint={{ 'line-color': ['get', 'color'], 'line-opacity': 0.85, 'line-width': width }} />,
      <Layer key={`h${sfx}`} id={`arcs-hover${sfx}`} type="line" {...zoom} layout={{ 'line-join': 'round', 'line-cap': 'butt', visibility: p.reviewing ? 'visible' : 'none' }}
        filter={hoverFilter(lane)} paint={{ 'line-color': '#000', 'line-opacity': 0.35, 'line-width': width }} />,
      <Layer key={`x${sfx}`} id={`arcs-hit${sfx}`} type="line" {...zoom} layout={{ visibility: p.reviewing ? 'visible' : 'none' }}
        filter={['==', ['get', 'lane'], lane]} paint={{ 'line-color': '#000', 'line-opacity': 0, 'line-width': 22 }} />,
    ]
  }

  if (!p.mapStyle) return <div className="map" />
  return (
    <>
      <Map
        ref={p.mapRef}
        initialViewState={{ longitude: p.initialView.center[0], latitude: p.initialView.center[1], zoom: p.initialView.zoom, padding: p.initialView.padding }}
        mapStyle={p.mapStyle}
        style={{ position: 'absolute', inset: 0 }}
        interactiveLayerIds={p.reviewing ? ['arcs-hit', 'arcs-hit-lane'] : ['maneuvers']}
        cursor={p.reviewing ? (hover ? 'pointer' : 'crosshair') : undefined}
        onClick={onClick}
        onMouseMove={onMove}
        onMouseLeave={() => setHover(null)}
        onLoad={p.onLoad}
        onContextMenu={(e) => {
          if (p.reviewing) return
          e.preventDefault()
          p.onContext({ at: [e.lngLat.lng, e.lngLat.lat], x: e.point.x, y: e.point.y })
        }}
        onMoveStart={() => p.onContext(null)}
        dragRotate={DRAG_ROTATE}
      >
        <ScaleControl position="bottom-right" />

        {/* Live closures (red dashes) and slowed arcs (orange) from `rustroute live show`, under the route. */}
        <Source id="live" type="geojson" data={(p.live ?? EMPTY) as GeoJSON.FeatureCollection}>
          <Layer id="live-casing" type="line" layout={round} paint={{ 'line-color': '#fff', 'line-width': ['interpolate', ['linear'], ['zoom'], 12, 5, 18, 14] }} />
          <Layer id="live" type="line" layout={round} paint={{
            'line-color': ['get', 'stroke'], 'line-width': ['interpolate', ['linear'], ['zoom'], 12, 3, 18, 10],
            'line-dasharray': ['case', ['==', ['get', 'kind'], 'closure'], ['literal', [1, 1]], ['literal', [1, 0]]],
          }} />
        </Source>

        <Source id="snaps" type="geojson" data={snaps}>
          <Layer id="snap-lines" type="line" filter={['==', ['geometry-type'], 'LineString']} paint={{ 'line-color': '#555', 'line-width': 1.5, 'line-dasharray': [2, 2] }} />
        </Source>

        {/* Centreline up to z16, then the route drawn in its selected lane or strip, sized to stay inside rustile's strips. */}
        <Source id="route" type="geojson" data={p.route ? { ...line(p.route.geometry.coordinates), properties: { color } } : EMPTY}>
          <Layer id="route-casing" type="line" maxzoom={LANE_ZOOM} layout={round} paint={{ 'line-color': '#fff', 'line-width': lineWidth(5, 14) }} />
          <Layer id="route" type="line" maxzoom={LANE_ZOOM} layout={round} paint={{ 'line-color': color, 'line-width': lineWidth(3, 9) }} />
          <Layer id="route-vertices" type="circle" minzoom={17} paint={{ 'circle-radius': 2, 'circle-color': '#fff', 'circle-stroke-color': color, 'circle-stroke-width': 1 }} />
        </Source>
        <Source id="lane-route" type="geojson" data={p.route ? line((p.route.lanes?.geometry ?? p.route.geometry).coordinates) : EMPTY}>
          <Layer id="lane-casing" type="line" minzoom={LANE_ZOOM} layout={round} paint={{ 'line-color': '#fff', 'line-width': laneWidth(2), 'line-opacity': 0.9 }} />
          <Layer id="lane-route" type="line" minzoom={LANE_ZOOM} layout={round} paint={{ 'line-color': color, 'line-width': laneWidth(0) }} />
        </Source>

        {/* Review: the route split per traversed arc, coloured by the issue it is flagged in. */}
        <Source id="arcs" type="geojson" data={arcFeatures}>
          {arcLayers(false)}
          {arcLayers(true)}
        </Source>

        <Source id="step" type="geojson" data={p.stepLine && p.stepLine.length > 1 ? line(p.stepLine) : EMPTY}>
          <Layer id="step" type="line" layout={round} paint={{
            'line-color': '#fab005', 'line-width': lineWidth(4, 12), 'line-opacity': ['interpolate', ['linear'], ['zoom'], 15.9, 0.8, 16, 0.3],
          }} />
        </Source>
        <Source id="maneuvers" type="geojson" data={maneuvers}>
          <Layer id="maneuvers" type="circle" paint={{
            'circle-radius': ['interpolate', ['linear'], ['zoom'], 12, 3, 18, 7], 'circle-color': '#fff', 'circle-stroke-color': '#212529', 'circle-stroke-width': 2,
          }} />
        </Source>
        <Source id="snap-points" type="geojson" data={snaps}>
          <Layer id="snap-points" type="circle" filter={['==', ['geometry-type'], 'Point']} paint={{ 'circle-radius': 4, 'circle-color': '#fff', 'circle-stroke-color': '#333', 'circle-stroke-width': 2 }} />
        </Source>

        {/* Any GeoJSON FeatureCollection: lines coloured by `vehicle`, points labelled by `stop`. */}
        <Source id="overlay" type="geojson" data={p.overlay ?? EMPTY}>
          <Layer id="overlay-casing" type="line" filter={['==', ['geometry-type'], 'LineString']} layout={round} paint={{ 'line-color': '#fff', 'line-width': 8 }} />
          <Layer id="overlay-lines" type="line" filter={['==', ['geometry-type'], 'LineString']} layout={round} paint={{
            'line-color': ['match', ['get', 'vehicle'], 0, '#e8590c', 1, '#1971c2', 2, '#2f9e44', 3, '#9c36b5', '#495057'], 'line-width': 4,
          }} />
          <Layer id="overlay-points" type="circle" filter={['==', ['geometry-type'], 'Point']} paint={{
            'circle-radius': ['case', ['has', 'depot'], 9, 6], 'circle-color': ['case', ['has', 'depot'], '#212529', '#fff'],
            'circle-stroke-color': '#212529', 'circle-stroke-width': 2,
          }} />
        </Source>

        {(['a', 'b'] as const).map((k) => {
          const at = p[k]
          return at && (
            <Marker key={k} longitude={at[0]} latitude={at[1]} draggable
              onDragEnd={(e) => p.onDrag(k, [e.lngLat.lng, e.lngLat.lat])}>
              <div className="pin">{k.toUpperCase()}</div>
            </Marker>
          )
        })}
        {p.via.map((at, i) => (
          <Marker key={`via${i}`} longitude={at[0]} latitude={at[1]} draggable
            onDragEnd={(e) => p.onDrag(i, [e.lngLat.lng, e.lngLat.lat])}>
            <div className="pin via" title={`Via point ${i + 1}: drag to move`}>{i + 1}</div>
          </Marker>
        ))}
        {p.review.issues.flatMap((issue) => issue.points.map((pt, k) => (
          <Marker key={`${issue.n}-${k}`} longitude={pt[0]} latitude={pt[1]}
            onClick={(e) => { e.originalEvent.stopPropagation(); p.onUnpoint(issue.n, k) }}>
            <div className="ptmark" style={{ background: colorOf(issue.n) }} title={`Issue ${issue.n}, point ${k + 1}: click to remove`}>{issue.n}</div>
          </Marker>
        )))}
      </Map>
      {hover && <div className="hover">{hover.text}</div>}
      {p.reviewing && <div className="banner"><span className="dot" />Review mode: click the route to flag it · <kbd>Shift</kbd>-click for a range · <kbd>Esc</kbd> to leave</div>}
    </>
  )
}
