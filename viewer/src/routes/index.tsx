import { keepPreviousData, useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router'
import type { MapRef } from '@vis.gl/react-maplibre'
import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react'
import { Disclosure, DisclosurePanel, DropZone, Heading, Input, TextField } from 'react-aria-components'
import type { DropItem, FileDropItem } from 'react-aria-components'

import { ReviewPanel } from '../components/ReviewPanel'
import { RouteInfo } from '../components/RouteInfo'
import { Icon, PATHS } from '../components/icons'
import { MODE_COLOR, MODE_EDGE, MODE_LIGHT, RouteMap } from '../components/RouteMap'
import { Button, Num, Picker, Segmented, Text, Toggle } from '../components/ui'
import { bounds, buildArcs, duration } from '../lib/geometry'
import type { Review } from '../lib/review'
import { buildReport, emptyReview, reduce } from '../lib/review'
import type { Search } from '../lib/search'
import { fmtPoint, legacyHash, parseView, point, validateSearch } from '../lib/search'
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
/** Height of the collapsed bottom sheet on phones, px; matches `.panel.collapsed` in styles.css. */
const SHEET_COLLAPSED_PX = 152
const phone = () => typeof window !== 'undefined' && window.innerWidth <= 640

/**
 * The part of the map the panel covers. Given to MapLibre as the map's padding, so rotating,
 * pitching, the zoom buttons and `flyTo` all turn around the middle of the area you can see
 * instead of the middle of the window.
 */
function covered(sheetOpen: boolean) {
  if (!phone()) return { top: 0, bottom: 0, left: PANEL_PX, right: 0 }
  return { top: 0, bottom: sheetOpen ? Math.min(window.innerHeight * 0.62, 560) : SHEET_COLLAPSED_PX, left: 0, right: 0 }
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
  const reviewing = search.review === true
  const config = useQuery({ queryKey: ['config'], queryFn: () => getConfig(), staleTime: Infinity })
  const martin = search.martin ?? config.data?.tiles ?? `${location.protocol}//${location.hostname}:3001`
  const fallback = config.data?.base && BASES[config.data.base] ? config.data.base : 'rustile'
  const base = search.style ? 'custom' : (search.base && BASES[search.base] ? search.base : fallback)

  const graphs = useQuery({ queryKey: ['graphs'], queryFn: () => getGraphs(), staleTime: 60_000 })
  const graph = search.graph && graphs.data?.graphs.includes(search.graph) ? search.graph : (graphs.data?.graphs.find((g) => g === 'romania') ?? graphs.data?.graphs[0])
  const hasLive = !!graph && !!graphs.data?.live.includes(graph)

  const style = useQuery({
    queryKey: ['style', base, search.style, martin],
    queryFn: () => (search.style ? Promise.resolve({ style: search.style, warning: undefined }) : loadStyle(base, martin)),
    enabled: config.isFetched,
    staleTime: Infinity,
  })

  const [dropped, setDropped] = useState<RouteJson | null>(null)
  const params: RouteParams | null = graph && a && b ? {
    graph, mode, from: a.join(','), to: b.join(','), connected: search.connected ?? true, radius_m: search.radius ?? 100,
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
    const s = step === null ? null : route?.legs?.[0]?.steps?.[step]
    return s && route ? route.geometry.coordinates.slice(s.geometry_range[0], s.geometry_range[1] + 1) : null
  }, [route, step])
  const focusStep = useCallback((i: number) => {
    setStep(i)
    const s = route?.legs?.[0]?.steps?.[i]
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

  // ---- Pins
  const place = (k: 'a' | 'b', p: LngLat | null) => {
    setDropped(null)
    setSearch({ [k]: p ? fmtPoint(p) : undefined, step: undefined })
  }

  // ---- Keyboard
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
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
      setSearch({ a: fmtPoint(r.snaps[0].location), b: fmtPoint(r.snaps[1].location), mode: r.mode })
      setDropError(null)
    } catch (err) {
      setDropError(`${file.name}: ${(err as Error).message}`)
    }
  }

  const [depart, setDepart] = useState(search.depart ?? '')
  const [sheetOpen, setSheetOpen] = useState(true)
  useEffect(() => {
    const map = mapRef.current
    if (!map || !mapLoaded) return
    // setPadding is a camera jump that would cut short a running fit, so only call it on a change.
    const apply = () => {
      const want = covered(sheetOpen), have = map.getPadding()
      if (want.top !== have.top || want.bottom !== have.bottom || want.left !== have.left || want.right !== have.right) map.setPadding(want)
    }
    apply()
    window.addEventListener('resize', apply)
    return () => window.removeEventListener('resize', apply)
  }, [mapLoaded, sheetOpen])
  const error = routeQuery.isError ? (routeQuery.error as Error).message : null
  const modeLabel = { car: 'Car', bike: 'Bike', walk: 'Walk' }[mode]
  const reviewSummary = route ? `${modeLabel} · ${(route.distance_mm / 1e6).toFixed(2)} km · ${duration(route.duration_ms)}` : modeLabel
  const appStyle = { '--mode': MODE_COLOR[mode], '--mode-light': MODE_LIGHT[mode], '--mode-edge': MODE_EDGE[mode] } as React.CSSProperties

  return (
    <div className="app" style={appStyle}>
      <DropZone className="map-wrap" aria-label="Drop a route JSON" onDrop={(e) => onDrop(e.items)}>
        <RouteMap
          mapRef={mapRef}
          mapStyle={style.data?.style ?? null}
          initialView={{ ...initialView, padding: covered(true) }}
          route={route}
          arcs={arcs}
          a={a}
          b={b}
          stepLine={stepLine}
          live={live.data ?? null}
          overlay={droppedOverlay ?? overlay.data ?? null}
          reviewing={reviewing}
          review={review}
          onPlace={(k, p) => place(k, p)}
          onDrag={(k, p) => place(k, p)}
          onArc={(index, range) => dispatch({ type: 'arc', index, range })}
          onPoint={(at) => dispatch({ type: 'point', at })}
          onUnpoint={(n, k) => dispatch({ type: 'unpoint', n, k })}
          onManeuver={focusStep}
          onLoad={() => { window.viewerMap = mapRef.current?.getMap(); setMapLoaded(true) }}
        />
      </DropZone>

      <aside className={`panel${sheetOpen ? '' : ' collapsed'}`}>
        <Button className="sheet-handle" aria-label={sheetOpen ? 'Collapse the panel' : 'Expand the panel'} onPress={() => setSheetOpen(!sheetOpen)}>
          <span />
        </Button>
        <header className="panel-head">
          <span className="logo"><Icon d={PATHS.logo} size={22} /></span>
          <h1>rustroute</h1>
          <Picker label="Graph" compact className="chip-picker" value={graph ?? null} options={graphs.data?.graphs ?? []}
            onChange={(g) => { fitted.current = false; setSearch({ graph: g }) }} />
          <span className="grow" />
          <Link className="btn docs-link" to="/docs">API</Link>
          <Button className={`btn${reviewing ? ' danger-solid' : ' dark'}`} onPress={() => setSearch({ review: reviewing ? undefined : true })}>
            {reviewing ? 'Done' : 'Review'}
          </Button>
        </header>

        {!reviewing && (
          <>
            <div className="points">
              <div className="point-fields">
                <PointField label="A" value={search.a} onCommit={(p) => place('a', p)} />
                <PointField label="B" value={search.b} onCommit={(p) => place('b', p)} />
              </div>
              <Button className="btn icon" aria-label="Swap A and B" onPress={() => setSearch({ a: search.b, b: search.a, step: undefined })}>
                <Icon d={PATHS.swap} />
              </Button>
            </div>
            <Segmented label="Mode" className="modes" value={mode} onChange={(m) => { setDropped(null); setSearch({ mode: m }) }}
              options={(['car', 'bike', 'walk'] as const).map((m) => ({ id: m, label: <><Icon d={PATHS[m]} />{{ car: 'Car', bike: 'Bike', walk: 'Walk' }[m]}</> }))} />
          </>
        )}

        <div className="scroll">
          {style.data?.warning && <div className="notice warn">{style.data.warning}</div>}
          {graphs.isError && <div className="notice err">No API: {(graphs.error as Error).message}</div>}
          {graphs.data && !graphs.data.graphs.length && <div className="notice err">No rustroute server answers at {graphs.data.servers.join(', ')}. Start one with <code>mise run serve:romania</code>, or point <code>RUSTROUTE_SERVE</code> at yours.</div>}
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
              {!route && !routeQuery.isFetching && (
                <p className="hint">
                  Click the map to place <b>A</b>, then <b>B</b>. Drag the pins to reroute; <kbd>Shift</kbd>-click moves A.
                  Drop a route JSON on the map to show it.
                </p>
              )}
              {routeQuery.isFetching && !route && <div className="hint">Routing…</div>}
              {error && <div className="notice err">{error}</div>}
              {route && !error && <RouteInfo route={route} step={step} onStep={focusStep} />}
              {(a || b) && (
                <p className="hint small">
                  <Button className="link" onPress={() => { setDropped(null); setSearch({ a: undefined, b: undefined, step: undefined }) }}>Clear the route</Button>
                  {routeQuery.isFetching && route && <span> · updating…</span>}
                </p>
              )}
            </>
          )}
        </div>
      </aside>

      <div className="controls">
        <Segmented label="Base map" className="bases" value={base} onChange={(v) => setSearch({ base: v })}
          options={(search.style ? ['custom'] : Object.keys(BASES)).map((b) => ({ id: b, label: b }))} />
        <div className="card options">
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
        </div>
        <div className="zoom" role="group" aria-label="Zoom">
          <Button className="zoom-btn" aria-label="Zoom in" onPress={() => mapRef.current?.zoomIn()}><Icon d={PATHS.plus} /></Button>
          <Button className="zoom-btn" aria-label="Zoom out" onPress={() => mapRef.current?.zoomOut()}><Icon d={PATHS.minus} /></Button>
        </div>
      </div>
    </div>
  )
}

/** A or B as "lon,lat": shows the pin's coordinates, and moves the pin when a new pair is typed. */
function PointField({ label, value, onCommit }: { label: 'A' | 'B'; value?: string; onCommit: (p: LngLat | null) => void }) {
  const [text, setText] = useState(value ?? '')
  useEffect(() => setText(value ?? ''), [value])
  const commit = () => {
    const t = text.trim()
    if (t === (value ?? '')) return
    if (!t) return onCommit(null)
    const p = point(t.replace(/\s+/g, ''))
    if (p) onCommit(p)
    else setText(value ?? '')
  }
  return (
    <TextField className="point" value={text} onChange={setText} aria-label={`Point ${label}, longitude,latitude`}>
      <span className="pin-mark" aria-hidden="true">{label}</span>
      <Input className="point-input" placeholder="Click the map, or type lon,lat"
        onBlur={commit} onKeyDown={(e) => { if (e.key === 'Enter') commit() }} />
    </TextField>
  )
}
