import type { LaneChoice, LngLat, Route, Step, TraceArc } from './types'

export function haversine(p: LngLat, q: LngLat) {
  const r = Math.PI / 180
  const dLat = (q[1] - p[1]) * r
  const dLon = (q[0] - p[0]) * r
  const h = Math.sin(dLat / 2) ** 2 + Math.cos(p[1] * r) * Math.cos(q[1] * r) * Math.sin(dLon / 2) ** 2
  return 12742000 * Math.asin(Math.sqrt(h))
}

function cumulative(coords: LngLat[]) {
  const out = [0]
  for (let i = 1; i < coords.length; i++) out.push(out[i - 1] + haversine(coords[i - 1], coords[i]))
  return out
}

/** Pieces of `coords` between consecutive fractions of its length in `cuts` (0 … 1). */
function split(coords: LngLat[], cuts: number[]) {
  const cum = cumulative(coords)
  const total = cum.at(-1) || 1
  const at = (d: number) => {
    let i = 1
    while (i < cum.length - 1 && cum[i] < d) i++
    const t = cum[i] === cum[i - 1] ? 0 : Math.min(1, Math.max(0, (d - cum[i - 1]) / (cum[i] - cum[i - 1])))
    const [p, q] = [coords[i - 1], coords[i]]
    return { i, p: [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t] as LngLat }
  }
  const pieces: LngLat[][] = []
  for (let k = 0; k + 1 < cuts.length; k++) {
    const s = at(cuts[k] * total)
    const e = at(cuts[k + 1] * total)
    pieces.push([s.p, ...coords.slice(s.i, e.i), e.p])
  }
  return { pieces, cum }
}

/** One traversed arc of the route with its piece of the drawn line. */
export interface Arc {
  index: number
  a: TraceArc
  mm: number
  kmh: number
  name: string
  steps: string[]
  lane: LaneChoice | null
  centre: LngLat[]
  laneLine: LngLat[]
}

/** The steps of every leg in order. A via point ends one leg with `arrive` and starts the next with `depart`. */
export const allSteps = (r: Route | null | undefined): Step[] => r?.legs?.flatMap((l) => l.steps) ?? []

/** Splits the centreline and the lane line at the trace's arc boundaries (by length). */
export function buildArcs(r: Route): Arc[] {
  const total = r.trace.reduce((t, a) => t + Math.abs(a.end_mm - a.start_mm), 0) || 1
  const cuts = [0]
  for (const a of r.trace) cuts.push(cuts[cuts.length - 1] + Math.abs(a.end_mm - a.start_mm) / total)
  const centre = split(r.geometry.coordinates, cuts)
  const lane = r.lanes?.geometry ? split(r.lanes.geometry.coordinates, cuts) : centre
  const len = centre.cum.at(-1) || 1
  const steps = allSteps(r)
  return r.trace.map((a, i) => {
    const mm = Math.abs(a.end_mm - a.start_mm)
    const [s, e] = [cuts[i] * len, cuts[i + 1] * len]
    const over = steps.filter((st) => {
      const [g0, g1] = st.geometry_range
      return centre.cum[g0] <= e && centre.cum[g1] >= s && g1 > g0
    })
    return {
      index: i, a, mm, kmh: a.duration_ms ? (mm / a.duration_ms) * 3.6 : 0,
      name: over.map((st) => st.name).find(Boolean) ?? '',
      steps: over.map((st) => st.instruction),
      lane: r.lanes?.traversals?.[i] ?? null,
      centre: centre.pieces[i], laneLine: lane.pieces[i],
    }
  })
}

export function bounds(coords: LngLat[]): [LngLat, LngLat] | null {
  if (!coords.length) return null
  let [w, s] = coords[0]
  let [e, n] = coords[0]
  for (const [x, y] of coords) {
    w = Math.min(w, x); e = Math.max(e, x); s = Math.min(s, y); n = Math.max(n, y)
  }
  return [[w, s], [e, n]]
}

export const meters = (mm: number) => (mm >= 1e6 ? `${(mm / 1e6).toFixed(1)} km` : `${Math.round(mm / 1000)} m`)

export function duration(ms: number) {
  const s = Math.round(ms / 1000)
  return s >= 3600 ? `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min` : `${Math.floor(s / 60)} min ${s % 60} s`
}

export function arcLabel(arc: Arc) {
  const kind = arc.lane?.kind?.kind ? `, ${arc.lane.kind.kind.replaceAll('_', ' ')}` : ''
  return `#${arc.index} ${arc.name || `way ${arc.a.span.way}`} · ${Math.round(arc.mm / 1000)} m · ${arc.kmh.toFixed(1)} km/h${kind}`
}
