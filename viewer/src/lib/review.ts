import type { Arc } from './geometry'
import { allSteps } from './geometry'
import type { LngLat, Route } from './types'

export const KINDS = [
  'wrong path', 'should use another way', 'wrong lane', 'bad instruction', 'drawing glitch', 'snapping',
  'too slow / too fast', 'other',
] as const
export const ISSUE_COLORS = ['#e03131', '#f08c00', '#7048e8', '#1098ad', '#c2255c', '#5c940d', '#1c7ed6', '#862e9c']

export interface Issue {
  n: number
  kind: string
  note: string
  arcs: number[]
  points: LngLat[]
}

export interface Review {
  issues: Issue[]
  active: number | null
  anchor: number | null
  note: string
}

export const emptyReview: Review = { issues: [], active: null, anchor: null, note: '' }
export const colorOf = (n: number) => ISSUE_COLORS[(n - 1) % ISSUE_COLORS.length]
export const issueOf = (r: Review, arc: number) => r.issues.find((i) => i.arcs.includes(arc))

export type ReviewAction =
  | { type: 'new' }
  | { type: 'select'; n: number }
  | { type: 'delete'; n: number }
  | { type: 'edit'; n: number; kind?: string; note?: string }
  | { type: 'arc'; index: number; range: boolean }
  | { type: 'point'; at: LngLat }
  | { type: 'unpoint'; n: number; k: number }
  | { type: 'note'; note: string }
  | { type: 'clearArcs' }
  | { type: 'load'; review: Review }
  | { type: 'reset' }

const nextN = (r: Review) => Math.max(0, ...r.issues.map((i) => i.n)) + 1

/** Make sure there is an active issue to put things in. */
function withActive(r: Review): [Review, number] {
  if (r.active !== null && r.issues.some((i) => i.n === r.active)) return [r, r.active]
  const n = nextN(r)
  return [{ ...r, issues: [...r.issues, { n, kind: KINDS[0], note: '', arcs: [], points: [] }], active: n }, n]
}

const update = (r: Review, n: number, f: (i: Issue) => Issue): Review => ({ ...r, issues: r.issues.map((i) => (i.n === n ? f(i) : i)) })

export function reduce(r: Review, a: ReviewAction): Review {
  switch (a.type) {
    case 'new': {
      const n = nextN(r)
      return { ...r, issues: [...r.issues, { n, kind: KINDS[0], note: '', arcs: [], points: [] }], active: n }
    }
    case 'select':
      return { ...r, active: a.n }
    case 'delete': {
      const issues = r.issues.filter((i) => i.n !== a.n)
      return { ...r, issues, active: r.active === a.n ? (issues.at(-1)?.n ?? null) : r.active }
    }
    case 'edit':
      return update(r, a.n, (i) => ({ ...i, ...(a.kind !== undefined ? { kind: a.kind } : {}), ...(a.note !== undefined ? { note: a.note } : {}) }))
    case 'arc': {
      const [s, n] = withActive(r)
      const mine = s.issues.find((i) => i.n === n)!
      let pick: number[]
      let drop: boolean
      if (a.range && s.anchor !== null) {
        const [lo, hi] = [Math.min(s.anchor, a.index), Math.max(s.anchor, a.index)]
        pick = Array.from({ length: hi - lo + 1 }, (_, k) => lo + k)
        drop = false
      } else {
        pick = [a.index]
        drop = mine.arcs.includes(a.index)
      }
      const issues = s.issues.map((i) => {
        const rest = i.arcs.filter((x) => !pick.includes(x))
        return { ...i, arcs: i.n === n && !drop ? [...rest, ...pick].sort((x, y) => x - y) : rest }
      })
      return { ...s, issues, anchor: a.index }
    }
    case 'point': {
      const [s, n] = withActive(r)
      return update(s, n, (i) => ({ ...i, points: [...i.points, a.at] }))
    }
    case 'unpoint':
      return update(r, a.n, (i) => ({ ...i, points: i.points.filter((_, k) => k !== a.k) }))
    case 'note':
      return { ...r, note: a.note }
    case 'clearArcs':
      return { ...r, anchor: null, issues: r.issues.map((i) => ({ ...i, arcs: [] })) }
    case 'load':
      return a.review
    case 'reset':
      return emptyReview
  }
}

interface ReportInput {
  review: Review
  route: Route | null
  arcs: Arc[]
  search: Record<string, unknown>
  view: { zoom: number; center: LngLat }
}

/** The report handed over for debugging: what was asked, what came back and what is wrong. */
export function buildReport({ review, route, arcs, search, view }: ReportInput) {
  const arcJson = (arc: Arc) => ({
    index: arc.index, way: arc.a.span.way, osm: `https://www.openstreetmap.org/way/${arc.a.span.way}`, name: arc.name,
    reverse: arc.a.reverse, span: arc.a.span, arc: arc.a.arc, start_mm: arc.a.start_mm, end_mm: arc.a.end_mm,
    distance_m: +(arc.mm / 1000).toFixed(1), duration_ms: arc.a.duration_ms, weight: arc.a.weight, kmh: +arc.kmh.toFixed(1),
    lane: arc.lane, steps: arc.steps, from: arc.centre[0], to: arc.centre.at(-1),
  })
  return {
    schema: 'rustroute-review/1',
    created: new Date().toISOString(),
    url: typeof location === 'undefined' ? null : location.href,
    search,
    view,
    note: review.note,
    issues: review.issues.map((i) => ({
      n: i.n, kind: i.kind, note: i.note, points: i.points,
      arcs: i.arcs.map((k) => arcs[k]).filter(Boolean).map(arcJson),
    })),
    summary: route && {
      mode: route.mode, distance_mm: route.distance_mm, duration_ms: route.duration_ms, weight: route.weight,
      settled: route.settled, lane_changes: route.lanes?.changes, snaps: route.snaps,
    },
    arcs: arcs.map((a) => ({
      index: a.index, way: a.a.span.way, name: a.name, distance_m: +(a.mm / 1000).toFixed(1), kmh: +a.kmh.toFixed(1),
      lane: a.lane?.kind ?? null, flagged: issueOf(review, a.index)?.n ?? null,
    })),
    steps: allSteps(route).map((s) => s.instruction),
    route,
  }
}
