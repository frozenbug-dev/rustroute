// The parts of rustroute's schema 1 route JSON the viewer reads.
export type Mode = 'car' | 'bike' | 'walk'
export type LngLat = [number, number]

export interface RouteParams {
  graph: string
  mode: Mode
  from: string
  /** Via points in order, each "lon,lat". */
  via: string[]
  to: string
  connected: boolean
  radius_m?: number
  depart?: string | null
}

export interface LineString {
  type: 'LineString'
  coordinates: LngLat[]
}

export interface TraceArc {
  arc: number
  duration_ms: number
  start_mm: number
  end_mm: number
  reverse: boolean
  span: { first: number; last: number; way: number }
  weight: number
}

export interface LaneChoice {
  kind: { kind: string; direction?: string } | null
  lane: number
  lanes: number
  offset_m: number
  strip?: number
  tagged: boolean
}

export interface LaneHint {
  indications: string[]
  valid: boolean
  recommended: boolean
}

export interface Intersection {
  geometry_index: number
  location: LngLat
  lanes?: LaneHint[]
  lane_conflict?: boolean
}

export interface Step {
  distance_mm: number
  duration_ms: number
  geometry_range: [number, number]
  instruction: string
  name: string
  ref?: string
  maneuver: { type: string; modifier?: string; location: LngLat }
  intersections: Intersection[]
}

export interface Snap {
  location: LngLat
  distance_m: number
}

export interface Route {
  schema: number
  mode: Mode
  distance_mm: number
  duration_ms: number
  weight: number
  settled: number
  geometry: LineString
  snaps: Snap[]
  trace: TraceArc[]
  legs?: { steps: Step[] }[]
  lanes?: { changes: number; conflicts: number; geometry: LineString; traversals: LaneChoice[] }
  diagnostics?: Record<string, number>
  prediction?: { depart_at: string; live_revision?: number }
  arrive_at?: string
  live?: { revision: number; effective_time: string }
}

export interface LiveReport {
  revision: number
  closed_arcs: number
  speed_arcs: number
  wet_segments?: number
  quarantined: unknown[]
}

export interface LiveLayer {
  type: 'FeatureCollection'
  features: unknown[]
  live?: LiveReport
}
