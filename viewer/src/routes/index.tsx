import { discover, floorPicker, render } from '../../tiles/archives.js'
import { keepPreviousData, useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router'
import type { MapRef } from '@vis.gl/react-maplibre'
import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react'
import { Disclosure, DisclosurePanel, DropZone, Heading, Menu, MenuItem } from 'react-aria-components'
import type { DropItem, FileDropItem } from 'react-aria-components'

import { PointField } from '../components/PointField'
import { ReviewPanel } from '../components/ReviewPanel'
import { RouteInfo } from '../components/RouteInfo'
import { Icon, PATHS } from '../components/icons'
import type { Slot } from '../components/RouteMap'
import { MODE_COLOR, MODE_EDGE, MODE_LIGHT, RouteMap } from '../components/RouteMap'
import { Button, Num, Picker, Segmented, Text, Toggle } from '../components/ui'
import { allSteps, bounds, buildArcs, duration, haversine } from '../lib/geometry'
import type { Review } from '../lib/review'
import { buildReport, emptyReview, reduce } from '../lib/review'
import type { Search } from '../lib/search'
import { fmtPoint, fmtPoints, legacyHash, MAX_VIA, parseView, point, points, validateSearch } from '../lib/search'
import type { Detent } from '../lib/sheet'
import { detentPx, phone, useSheet } from '../lib/sheet'
import { BASES, loadStyle } from '../lib/style'
import type { LngLat, Mode, Route as RouteJson, RouteParams } from '../lib/types'
import { getConfig, getGraphs, getLive, getOutput, getRoute, parseLive, parseRoute, saveReport } from '../server/api.functions'

export const Route = createFileRoute('/')({
  validateSearch,
  // MapLibre needs a browser.
  ssr: false,
  component: Viewer,
})

const CENTERS: Record<string, { zoom: number; center: LngLat }> = {
  monaco: { zoom: 14, center: [7.4246, 43.7384] },
  romania: { zoom: 12, center: [26.1025, 44.4268] },
}
/** Width of the floating panel plus its 16 px margin on desktop, px. */
const PANEL_PX = 408

/**
 * The part of the map the panel covers. Given to MapLibre as the map's padding, so rotating,
 * pitching, the zoom buttons and `flyTo` all turn around the middle of the area you can see
 * instead of the middle of the window.
 */
function covered(detent: Detent) {
  if (!phone()) return { top: 0, bottom: 0, left: PANEL_PX, right: 0 }
  // A full-height sheet leaves too little map to centre on, so the map keeps the half-height centre.
  return { top: 0, bottom: Math.min(detentPx(detent), detentPx('half')), left: 0, right: 0 }
}

/** Extra room around a fitted route, on top of `covered`: clear of the map controls, px. */
function margin() {
  return phone() ? { top: 110, bottom: 30, left: 30, right: 70 } : { top: 60, bottom: 60, left: 40, right: 290 }
}

declare global {
  interface Window {
    viewerMap?: unknown
    viewerReady?: boolean
  }
}

function Viewer() {
  const search = Route.useSearch()
  const navigate = useNavigate({ from: '/' })
  const setSearch = useCallback(
    (patch: Partial<Search>) => navigate({ search: (prev) => ({ ...prev, ...patch }), replace: true }),
    [navigate],
  )
  const mapRef = useRef<MapRef>(null)

  // Old #graph=…&a=… links still work.
  useEffect(() => {
    const old = legacyHash(location.hash)
    if (old) navigate({ search: (prev) => ({ ...prev, ...Object.fromEntries(Object.entries(old).filter(([, v]) => v !== undefined)) }), hash: '', replace: true })
  }, [navigate])

  const mode: Mode = search.mode ?? 'car'
  const a = point(search.a)
  const b = point(search.b)
  const via = useMemo(() => points(search.via), [search.via])
  const reviewing = search.review === true
  const config = useQuery({ queryKey: ['config'], queryFn: () => getConfig(), staleTime: Infinity })
  const geocoder = config.data?.search ?? null
  const near = useCallback((): LngLat | null => {
    const c = mapRef.current?.getCenter()
    return c ? [c.lng, c.lat] : null
  }, [])
  const fallback = config.data?.base && BASES[config.data.base] ? config.data.base : 'reroute-light'
  const base = search.style ? 'custom' : (search.base && BASES[search.base] ? search.base : fallback)

  const archives = base === 'archives'
  const martin = search.martin ?? config.data?.tiles ?? `${location.protocol}//${location.hostname}:${archives ? 3000 : 3001}`
  const catalog = useQuery({
    queryKey: ['archives', martin],
    queryFn: () => discover(martin),
    enabled: archives && config.isFetched,
    staleTime: 60_000,
  })
  const archive = useQuery({
    queryKey: ['archive-style', martin, catalog.dataUpdatedAt, search.source, search.streets, search.indoor, search.buildings],
    enabled: archives && !!catalog.data,
    queryFn: () => {
      const params = new URLSearchParams()
      for (const key of ['source', 'streets', 'indoor'] as const) {
        const value = search[key]
        if (value) params.set(key, value === 'Off' ? '' : value)
      }
      return render(catalog.data!, params, martin, !!search.buildings)
    },
    placeholderData: keepPreviousData,
    staleTime: Infinity,
    retry: false,
  })
  const selection = archives ? archive.data?.selected : undefined
  const graphs = useQuery({ queryKey: ['graphs'], queryFn: () => getGraphs(), staleTime: 60_000 })
  const graph = search.graph && graphs.data?.graphs.includes(search.graph) ? search.graph : (graphs.data?.graphs.find((g) => g === 'romania') ?? graphs.data?.graphs[0])
  const tilesOnly = archives && !graph
  const hasLive = !!graph && !!graphs.data?.live.includes(graph)

  const style = useQuery({
    queryKey: ['style', base, search.style, martin],
    queryFn: () => (search.style ? Promise.resolve({ style: search.style, warning: undefined }) : loadStyle(base, martin)),
    // Keep the map mounted so switching bases preserves the camera and route.
    placeholderData: keepPreviousData,
    enabled: config.isFetched && !archives,
    staleTime: Infinity,
  })

  const [dropped, setDropped] = useState<RouteJson | null>(null)
  const params: RouteParams | null = graph && a && b ? {
    graph, mode, from: a.join(','), via: via.map((v) => v.join(',')), to: b.join(','), connected: search.connected ?? true, radius_m: search.radius ?? 100,
    depart: search.depart ?? null,
  } : null
  const routeQuery = useQuery({
    queryKey: ['route', params],
    queryFn: async () => parseRoute(await getRoute({ data: params! })),
    enabled: !!params && !dropped,
    placeholderData: keepPreviousData,
    staleTime: Infinity,
    retry: false,
  })
  const route = dropped ?? routeQuery.data ?? null
  const arcs = useMemo(() => (route ? buildArcs(route) : []), [route])

  const live = useQuery({
    queryKey: ['live', graph],
    queryFn: async () => parseLive(await getLive({ data: graph! })),
    enabled: hasLive && search.live === true,
  })
  const overlay = useQuery({
    queryKey: ['overlay', search.overlay],
    queryFn: async () => JSON.parse(await getOutput({ data: search.overlay! })) as GeoJSON.FeatureCollection,
    enabled: !!search.overlay,
  })

  // ---- Review state, saved per route request so a reload keeps the draft.
  const [review, dispatch] = useReducer(reduce, emptyReview)
  const draftKey = `rustroute-review:${JSON.stringify(params)}`
  const skipSave = useRef(true)
  useEffect(() => {
    let saved: Review = emptyReview
    try { saved = JSON.parse(localStorage.getItem(draftKey) ?? 'null') ?? emptyReview } catch { /* a broken draft is dropped */ }
    dispatch({ type: 'load', review: saved })
    skipSave.current = true
  }, [draftKey])
  useEffect(() => {
    if (skipSave.current) { skipSave.current = false; return }
    localStorage.setItem(draftKey, JSON.stringify(review))
  }, [review, draftKey])

  // ---- Camera
  const view = parseView(search.view)
  const initialView = useRef(view ?? CENTERS[Object.keys(CENTERS).find((k) => graph?.includes(k)) ?? 'romania'] ?? CENTERS.romania).current
  const fitted = useRef(!!view)
  const fit = useCallback((coords: LngLat[], maxZoom = 17) => {
    const bb = bounds(coords)
    if (bb) mapRef.current?.fitBounds(bb, { padding: margin(), maxZoom, duration: 500 })
  }, [])
  // The map is created once its style has loaded, which can be after the route arrives.
  const [mapLoaded, setMapLoaded] = useState(false)
  const floors = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const map = mapRef.current?.getMap()
    if (archives && mapLoaded && map && archive.data?.floors && floors.current) {
      return floorPicker(map, archive.data.floors, floors.current)
    }
  }, [mapLoaded, archives, archive.data])
  const center = selection?.base.metadata.center
  const archiveView = center && !view ? { center: [center[0], center[1]] as LngLat, zoom: center[2] ?? 12 } : initialView
  useEffect(() => {
    if (route && mapLoaded && !fitted.current) { fit(route.geometry.coordinates); fitted.current = true }
  }, [route, fit, mapLoaded])
  useEffect(() => {
    if (overlay.data) fit(overlay.data.features.flatMap((f: GeoJSON.Feature) => {
      const g = f.geometry
      return g.type === 'Point' ? [g.coordinates as LngLat] : g.type === 'LineString' ? (g.coordinates as LngLat[]) : []
    }))
  }, [overlay.data, fit])

  // ---- Steps
  const [step, setStep] = useState<number | null>(search.step ?? null)
  const stepLine = useMemo(() => {
    const s = step === null ? null : allSteps(route)[step]
    return s && route ? route.geometry.coordinates.slice(s.geometry_range[0], s.geometry_range[1] + 1) : null
  }, [route, step])
  const focusStep = useCallback((i: number) => {
    setStep(i)
    const s = allSteps(route)[i]
    const map = mapRef.current
    if (s && map) map.flyTo({ center: s.maneuver.location, zoom: Math.max(map.getZoom(), 17.5), duration: 600 })
  }, [route])

  // ---- Screenshot hooks for viewer/shoot.mjs
  useEffect(() => {
    window.viewerReady = !params || (!routeQuery.isFetching && (!!routeQuery.data || routeQuery.isError))
  }, [params, routeQuery.isFetching, routeQuery.data, routeQuery.isError])
  // A step in the URL opens once its route arrives.
  const openedStep = useRef(false)
  useEffect(() => {
    if (search.step !== undefined && route && !openedStep.current) { openedStep.current = true; focusStep(search.step) }
  }, [route, search.step, focusStep])

  // ---- Points: A, B and the via points between them
  const place = (slot: Slot, p: LngLat | null) => {
    setDropped(null)
    if (typeof slot === 'number') {
      const next = [...via]
      if (p) next[slot] = p
      else next.splice(slot, 1)
      setSearch({ via: fmtPoints(next), step: undefined })
    } else setSearch({ [slot]: p ? fmtPoint(p) : undefined, step: undefined })
  }
  /** Inserts a via point into the leg it lengthens least, measured as the crow flies. */
  const addVia = (p: LngLat) => {
    if (!a || !b || via.length >= MAX_VIA) return
    const stops = [a, ...via, b]
    let best = 0
    let least = Infinity
    for (let i = 0; i < stops.length - 1; i++) {
      const detour = haversine(stops[i], p) + haversine(p, stops[i + 1]) - haversine(stops[i], stops[i + 1])
      if (detour < least) { least = detour; best = i }
    }
    setDropped(null)
    setSearch({ via: fmtPoints([...via.slice(0, best), p, ...via.slice(best)]), step: undefined })
  }
  // A focused point field waits for a map click to set its point.
  const [picking, setPicking] = useState<Slot | null>(null)
  const [menu, setMenu] = useState<{ at: LngLat; x: number; y: number } | null>(null)
  const onMapClick = (p: LngLat, shift: boolean) => {
    setMenu(null)
    if (tilesOnly) return
    if (picking === null) return place(!a || shift ? 'a' : 'b', p)
    place(picking, p)
    setPicking(null)
    ;(document.activeElement as HTMLElement | null)?.blur()
  }
  const slotName = (s: Slot) => (typeof s === 'number' ? `via point ${s + 1}` : s.toUpperCase())
  // A right-click menu closes on a press anywhere else.
  useEffect(() => {
    if (!menu) return
    const close = (e: PointerEvent) => { if (!(e.target as HTMLElement).closest('.context-menu')) setMenu(null) }
    addEventListener('pointerdown', close, true)
    return () => removeEventListener('pointerdown', close, true)
  }, [menu])

  // ---- Keyboard
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') { setMenu(null); setPicking(null) }
      if ((e.target as HTMLElement).closest('input, textarea, [role=listbox], [role=combobox]')) return
      if (e.key === 'r' || e.key === 'R') setSearch({ review: reviewing ? undefined : true })
      else if (e.key === 'Escape' && reviewing) setSearch({ review: undefined })
      else if ((e.key === 'n' || e.key === 'N') && reviewing) dispatch({ type: 'new' })
    }
    addEventListener('keydown', onKey)
    return () => removeEventListener('keydown', onKey)
  }, [reviewing, setSearch])

  // ---- Export
  const [message, setMessage] = useState<{ kind: 'ok' | 'warn'; text: string; path?: string } | null>(null)
  const report = () => {
    const map = mapRef.current
    const c = map?.getCenter()
    return buildReport({
      review, route, arcs, search: { ...search, graph, mode },
      view: { zoom: +(map?.getZoom() ?? 0).toFixed(2), center: c ? [+c.lng.toFixed(6), +c.lat.toFixed(6)] : [0, 0] },
    })
  }
  // The canvas right after a frame is drawn, without preserveDrawingBuffer.
  const snapshot = () => new Promise<string | null>((done) => {
    const map = mapRef.current?.getMap()
    if (!map) return done(null)
    map.once('render', () => { try { done(map.getCanvas().toDataURL('image/png')) } catch { done(null) } })
    map.triggerRepaint()
  })
  const save = useMutation({
    mutationFn: async () => saveReport({ data: { report: `${JSON.stringify(report(), null, 1)}\n`, mode, png: await snapshot() } }),
    onSuccess: (out) => setMessage({ kind: 'ok', text: 'Saved. Give Claude this path:', path: out.path }),
    onError: (err) => setMessage({ kind: 'warn', text: `Could not save on the server (${err.message}); use Download instead.` }),
  })
  const download = () => {
    const blob = new Blob([JSON.stringify(report(), null, 1)], { type: 'application/json' })
    const link = document.createElement('a')
    link.href = URL.createObjectURL(blob)
    link.download = `rustroute-review-${new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)}.json`
    link.click()
    URL.revokeObjectURL(link.href)
  }
  const copy = async () => {
    const { route: _full, ...rest } = report()
    await navigator.clipboard.writeText(JSON.stringify(rest, null, 1))
    setMessage({ kind: 'ok', text: 'Copied without the full route JSON.' })
  }

  // ---- Drop a route JSON, a saved review or a FeatureCollection
  const [dropError, setDropError] = useState<string | null>(null)
  const [droppedOverlay, setDroppedOverlay] = useState<GeoJSON.FeatureCollection | null>(null)
  const onDrop = async (items: DropItem[]) => {
    const file = items.find((i): i is FileDropItem => i.kind === 'file')
    if (!file) return
    try {
      let r = JSON.parse(await file.getText())
      if (r.type === 'FeatureCollection') return setDroppedOverlay(r)
      if (r.schema === 'rustroute-review/1') r = r.route
      if (r?.geometry?.type !== 'LineString' || !r.snaps) throw new Error('not a rustroute route JSON')
      setDropped(r)
      fitted.current = false
      const located: LngLat[] = r.snaps.map((s: { location: LngLat }) => s.location)
      setSearch({ a: fmtPoint(located[0]), via: fmtPoints(located.slice(1, -1)), b: fmtPoint(located[located.length - 1]), mode: r.mode })
      setDropError(null)
    } catch (err) {
      setDropError(`${file.name}: ${(err as Error).message}`)
    }
  }

  const [depart, setDepart] = useState(search.depart ?? '')
  const sheet = useSheet()
  useEffect(() => {
    const map = mapRef.current
    if (!map || !mapLoaded) return
    // setPadding is a camera jump that would cut short a running fit, so only call it on a change.
    const apply = () => {
      const want = covered(sheet.detent), have = map.getPadding()
      if (want.top !== have.top || want.bottom !== have.bottom || want.left !== have.left || want.right !== have.right) map.setPadding(want)
    }
    apply()
    window.addEventListener('resize', apply)
    return () => window.removeEventListener('resize', apply)
  }, [mapLoaded, sheet.detent])
  const error = routeQuery.isError ? (routeQuery.error as Error).message : null
  const modeLabel = { car: 'Car', bike: 'Bike', walk: 'Walk' }[mode]
  const reviewSummary = route ? `${modeLabel} · ${(route.distance_mm / 1e6).toFixed(2)} km · ${duration(route.duration_ms)}` : modeLabel
  const appStyle = { '--mode': MODE_COLOR[mode], '--mode-light': MODE_LIGHT[mode], '--mode-edge': MODE_EDGE[mode], '--sheet-h': `${sheet.heightPx}px` } as React.CSSProperties

  return (
    <div className="app" style={appStyle}>
      <DropZone className="map-wrap" aria-label="Drop a route JSON" onDrop={(e) => onDrop(e.items)}>
        <RouteMap
          mapRef={mapRef}
          mapStyle={(archives ? archive.data?.style : style.data?.style) ?? null}
          initialView={{ ...archiveView, padding: covered('half') }}
          route={route}
          arcs={arcs}
          a={a}
          b={b}
          via={via}
          stepLine={stepLine}
          live={live.data ?? null}
          overlay={droppedOverlay ?? overlay.data ?? null}
          reviewing={reviewing}
          review={review}
          onMapClick={onMapClick}
          onDrag={place}
          onContext={setMenu}
          onArc={(index, range) => dispatch({ type: 'arc', index, range })}
          onPoint={(at) => dispatch({ type: 'point', at })}
          onUnpoint={(n, k) => dispatch({ type: 'unpoint', n, k })}
          onManeuver={focusStep}
          onLoad={() => { window.viewerMap = mapRef.current?.getMap(); setMapLoaded(true) }}
        />
      </DropZone>
      {picking !== null && !reviewing && (
        <div className="banner"><span className="dot pick" />Click the map to set {slotName(picking)} · <kbd>Esc</kbd> to cancel</div>
      )}
      {menu && (
        <Menu className="context-menu" aria-label="Route from this point" autoFocus="first"
          style={{ left: Math.min(menu.x, innerWidth - 230), top: Math.min(menu.y, innerHeight - 150) }}
          disabledKeys={a && b && via.length < MAX_VIA ? [] : ['via']}
          onAction={(key) => {
            if (key === 'via') addVia(menu.at)
            else place(key as 'a' | 'b', menu.at)
            setMenu(null)
          }}>
          <MenuItem id="a" className="menu-item"><span className="pin-mark">A</span>Route from here</MenuItem>
          <MenuItem id="b" className="menu-item"><span className="pin-mark">B</span>Route to here</MenuItem>
          <MenuItem id="via" className="menu-item"><span className="pin-mark via"><Icon d={PATHS.via} size={10} width={3} /></span>Add a via point here</MenuItem>
        </Menu>
      )}

      <div id="floors" ref={floors} hidden role="group" aria-label="Floor"><div /><div /></div>
      <aside className={`panel${sheet.dragging ? ' dragging' : ''}`} data-detent={sheet.detent}>
        <div className="sheet-grab" {...sheet.bind}>
          <Button className="sheet-handle" aria-label={sheet.detent === 'peek' ? 'Expand the panel' : 'Collapse the panel'} onPress={sheet.toggle}>
            <span />
          </Button>
          <header className="panel-head">
            <span className="logo"><Icon d={PATHS.logo} size={22} /></span>
            <h1>reroute</h1>
            {!tilesOnly && <>
            <Picker label="Graph" compact className="chip-picker" value={graph ?? null} options={graphs.data?.graphs ?? []}
              onChange={(g) => { fitted.current = false; setSearch({ graph: g }) }} />
            <span className="grow" />
            <Link className="btn docs-link" to="/docs">API</Link>
            <Button className={`btn${reviewing ? ' danger-solid' : ' dark'}`} onPress={() => setSearch({ review: reviewing ? undefined : true })}>
              {reviewing ? 'Done' : 'Review'}
            </Button>
            </>}
          </header>
        </div>

        {!tilesOnly && !reviewing && (
          <>
            <div className="points">
              <div className="point-fields">
                <PointField label="A" value={search.a} search={geocoder} near={near} picking={picking === 'a'} onPick={() => setPicking('a')} onCommit={(p) => { setPicking(null); place('a', p) }} />
                {via.map((v, i) => (
                  <PointField key={i} label={String(i + 1)} via value={fmtPoint(v)} search={geocoder} near={near} picking={picking === i} onPick={() => setPicking(i)}
                    onCommit={(p) => { setPicking(null); place(i, p) }} onRemove={() => { setPicking(null); place(i, null) }} />
                ))}
                <PointField label="B" value={search.b} search={geocoder} near={near} picking={picking === 'b'} onPick={() => setPicking('b')} onCommit={(p) => { setPicking(null); place('b', p) }} />
              </div>
              <Button className="btn icon" aria-label="Swap A and B" onPress={() => setSearch({ a: search.b, b: search.a, via: fmtPoints([...via].reverse()), step: undefined })}>
                <Icon d={PATHS.swap} />
              </Button>
            </div>
            <Segmented label="Mode" className="modes" value={mode} onChange={(m) => { setDropped(null); setSearch({ mode: m }) }}
              options={(['car', 'bike', 'walk'] as const).map((m) => ({ id: m, label: <><Icon d={PATHS[m]} />{{ car: 'Car', bike: 'Bike', walk: 'Walk' }[m]}</> }))} />
          </>
        )}

        <div className="scroll">
          {archives && (catalog.error || archive.error) && <div className="notice err">{(catalog.error ?? archive.error)?.message}</div>}
          {archives && catalog.isPending && <div className="hint">Loading tile archives…</div>}
          {selection && <div className="archive-fields">
            <Picker label="Basemap archive" value={selection.base.id} options={catalog.data?.filter(a => a.base).map(a => a.id) ?? []}
              onChange={source => setSearch({ source, streets: undefined, indoor: undefined })} />
            {(['streets', 'indoor'] as const).map(key => (
              <Picker key={key} label={key === 'streets' ? 'Street detail' : 'Indoor floors'} value={selection[key]?.id ?? 'Off'}
                options={['Off', ...catalog.data?.filter(a => a[key]).map(a => a.id) ?? []]}
                onChange={id => setSearch({ [key]: id })} />
            ))}
            {selection.base.buildings3d && <Toggle isSelected={!!search.buildings} onChange={enabled => {
              setSearch({ buildings: enabled || undefined })
              mapRef.current?.easeTo({ pitch: enabled ? 55 : 0 })
            }}>3D buildings</Toggle>}
          </div>}
          {!archives && style.data?.warning && <div className="notice warn">{style.data.warning}</div>}
          {!tilesOnly && graphs.isError && <div className="notice err">No API: {(graphs.error as Error).message}</div>}
          {!tilesOnly && graphs.data && !graphs.data.graphs.length && <div className="notice err">No reroute server answers at {graphs.data.servers.join(', ')}. Start one with <code>mise run serve:romania</code>, or point <code>RUSTROUTE_SERVE</code> at yours.</div>}
          {graphs.data && graphs.data.graphs.length > 0 && graphs.data.down.length > 0 && <div className="notice warn">Not answering: {graphs.data.down.join(', ')}</div>}
          {dropError && <div className="notice err">{dropError}</div>}
          {reviewing ? (
            route ? (
              <ReviewPanel review={review} arcs={arcs} summary={reviewSummary} dispatch={dispatch}
                onZoom={(n) => {
                  const issue = review.issues.find((i) => i.n === n)
                  if (issue) fit([...issue.arcs.flatMap((k) => arcs[k]?.centre ?? []), ...issue.points], 18.5)
                }}
                onExport={() => save.mutate()} onDownload={download} onCopy={copy} exporting={save.isPending} message={message} />
            ) : <p className="hint">Place A and B first, then flag what is wrong with the route.</p>
          ) : (
            <>
              {!tilesOnly && !route && !routeQuery.isFetching && (
                <p className="hint">
                  Search for an address, or click the map to place <b>A</b>, then <b>B</b>. To move a point, click its field and then the map, or drag its pin.
                  Right-click the map to route from or to a place, or to add a via point. Drop a route JSON on the map to show it.
                </p>
              )}
              {routeQuery.isFetching && !route && <div className="hint">Routing…</div>}
              {error && <div className="notice err">{error}</div>}
              {route && !error && <RouteInfo route={route} step={step} onStep={focusStep} />}
              {(a || b) && (
                <p className="hint small">
                  <Button className="link" onPress={() => { setDropped(null); setSearch({ a: undefined, b: undefined, via: undefined, step: undefined }) }}>Clear the route</Button>
                  {routeQuery.isFetching && route && <span> · updating…</span>}
                </p>
              )}
            </>
          )}
        </div>
      </aside>

      <div className="controls">
        <Picker label="Base map" compact className="bases" value={base} onChange={(v) => setSearch({ base: v })}
          options={search.style ? ['custom'] : Object.keys(BASES)} />
        {!tilesOnly && <div className="card options">
          <h2 className="eyebrow">Layers</h2>
          {hasLive ? (
            <>
              <Toggle isSelected={search.live === true} onChange={(v) => setSearch({ live: v || undefined })}>
                Live traffic <span className="legend" aria-hidden="true"><i className="closed" /><i className="slow" /></span>
              </Toggle>
              {live.data?.live && <span className="small muted">{live.data.live.closed_arcs} closed, {live.data.live.speed_arcs} slowed · revision {live.data.live.revision}</span>}
            </>
          ) : <span className="small muted">No live traffic on this server.</span>}
          <Disclosure className="more">
            <Heading><Button slot="trigger" className="more-trigger"><Icon d="M9 6l6 6-6 6" size={12} width={2.5} />Route options</Button></Heading>
            <DisclosurePanel className="more-panel">
              <Num label="Snap radius" unit="m" value={search.radius ?? 100} onChange={(v) => setSearch({ radius: Math.round(v) })} />
              <Toggle isSelected={search.connected ?? true} onChange={(v) => setSearch({ connected: v ? undefined : false })}>Connected snapping</Toggle>
              <form onSubmit={(e) => { e.preventDefault(); setSearch({ depart: depart.trim() || undefined }) }}
                onBlur={() => setSearch({ depart: depart.trim() || undefined })}>
                <Text label="Depart at (UTC, typical speeds)" value={depart} onChange={setDepart} placeholder="e.g. 2026-12-16T06:15:00Z" />
              </form>
            </DisclosurePanel>
          </Disclosure>
        </div>}
        <div className="zoom" role="group" aria-label="Zoom">
          <Button className="zoom-btn" aria-label="Zoom in" onPress={() => mapRef.current?.zoomIn()}><Icon d={PATHS.plus} /></Button>
          <Button className="zoom-btn" aria-label="Zoom out" onPress={() => mapRef.current?.zoomOut()}><Icon d={PATHS.minus} /></Button>
        </div>
      </div>
    </div>
  )
}

/**
 * A route point as "lon,lat": shows the pin's coordinates, and moves the pin when a new pair is
 * typed. Clicking it also arms the map, so the next map click sets this point.
 */
