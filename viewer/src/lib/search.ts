import type { LngLat, Mode } from './types'

/** Everything that defines a view lives in the URL, so a route can be shared or reloaded. */
export interface Search {
  graph?: string
  mode?: Mode
  a?: string
  b?: string
  /** Via points between A and B in order, "lon,lat;lon,lat". */
  via?: string
  base?: string
  source?: string
  streets?: string
  indoor?: string
  buildings?: boolean
  radius?: number
  connected?: boolean
  /** Draw the server's live closures and slowdowns. Routes always use its live snapshot. */
  live?: boolean
  depart?: string
  /** zoom/lat/lon pins the camera, e.g. for screenshots. */
  view?: string
  step?: number
  review?: boolean
  /** A FeatureCollection in data/out/ to draw, e.g. ortools-vrp.geojson. */
  overlay?: string
  /** A custom MapLibre style URL (absolute source URLs). */
  style?: string
  /** Martin base URL for local maps (default: RUSTROUTE_TILES, else this host on :3001). */
  martin?: string
}

const str = (v: unknown) => (typeof v === 'string' && v ? v : typeof v === 'number' ? String(v) : undefined)
const bool = (v: unknown) => (v === true || v === 'true' || v === '1' || v === 1 ? true : v === false || v === 'false' || v === '0' || v === 0 ? false : undefined)
const num = (v: unknown) => (v === undefined || v === '' ? undefined : Number.isFinite(Number(v)) ? Number(v) : undefined)

export function validateSearch(s: Record<string, unknown>): Search {
  const mode = str(s.mode)
  return {
    source: str(s.source), streets: str(s.streets), indoor: str(s.indoor), buildings: bool(s.buildings),
    graph: str(s.graph), mode: mode === 'car' || mode === 'bike' || mode === 'walk' ? mode : undefined,
    a: str(s.a), b: str(s.b), via: str(s.via), base: str(s.base), radius: num(s.radius), connected: bool(s.connected),
    live: bool(s.live), depart: str(s.depart), view: str(s.view), step: num(s.step),
    review: bool(s.review), overlay: str(s.overlay), style: str(s.style), martin: str(s.martin),
  }
}

export function point(s?: string): LngLat | null {
  const p = s?.split(',').map(Number)
  return p?.length === 2 && p.every(Number.isFinite) ? [p[0], p[1]] : null
}

export const fmtPoint = (p: LngLat) => p.map((v) => v.toFixed(6)).join(',')

/** Most via points a route may have: the server takes 25 locations, A and B included. */
export const MAX_VIA = 23

export function points(s?: string): LngLat[] {
  return (s ?? '').split(';').map((p) => point(p)).filter((p): p is LngLat => p !== null).slice(0, MAX_VIA)
}

export const fmtPoints = (ps: LngLat[]) => (ps.length ? ps.map(fmtPoint).join(';') : undefined)

export function parseView(s?: string): { zoom: number; center: LngLat } | null {
  const v = s?.split('/').map(Number)
  return v?.length === 3 && v.every(Number.isFinite) ? { zoom: v[0], center: [v[2], v[1]] } : null
}

/** The old viewer kept its state in the hash (#graph=…&a=…); turn it into search params. */
export function legacyHash(hash: string): Search | null {
  const h = new URLSearchParams(hash.replace(/^#/, ''))
  if (!h.has('a') && !h.has('graph') && !h.has('view')) return null
  return validateSearch(Object.fromEntries(h))
}
