// Stroke icons drawn on a 24×24 grid. Lane arrows start at the bottom (where the lane is
// entered) and point where the lane goes; a lane with several arrows draws them all.
import type { Step } from '../lib/types'

const LANE: Record<string, string> = {
  through: 'M12 21V5M8 9l4-4 4 4',
  none: 'M12 21V5M8 9l4-4 4 4',
  left: 'M16 21v-9a4 4 0 0 0-4-4H6M9 5L6 8l3 3',
  right: 'M8 21v-9a4 4 0 0 1 4-4h6M15 5l3 3-3 3',
  slight_left: 'M16 21v-7L8 6M13 6H8v5',
  slight_right: 'M8 21v-7l8-8M11 6h5v5',
  sharp_left: 'M15 21V10l-9 8M6 13v5h5',
  sharp_right: 'M9 21V10l9 8M18 13v5h-5',
  reverse: 'M15 21V9a4 4 0 0 0-8 0v7M4 13l3 3 3-3',
  merge_to_left: 'M16 21v-7L8 6M13 6H8v5',
  merge_to_right: 'M8 21v-7l8-8M11 6h5v5',
}

const TURN: Record<string, string> = {
  straight: 'through', 'slight left': 'slight_left', left: 'left', 'sharp left': 'sharp_left',
  'slight right': 'slight_right', right: 'right', 'sharp right': 'sharp_right', uturn: 'reverse',
}

export const PATHS = {
  car: 'M5 17h14M6 17v2M18 17v2M4 13l2-6h12l2 6v4H4zM7.5 14h.01M16.5 14h.01',
  bike: 'M5.5 17.5a3.5 3.5 0 1 0 0-.01M18.5 17.5a3.5 3.5 0 1 0 0-.01M5.5 17.5L9 9h6l3.5 8.5M9 9l3 8.5M14 6h2',
  walk: 'M13 4.5a1.5 1.5 0 1 0 0-.01M10 21l2-6 3 3v3M9 12l2-4 4 2 2 3M11 8l-2 6',
  depart: 'M12 12m-4 0a4 4 0 1 0 8 0a4 4 0 1 0-8 0',
  arrive: 'M6 21V4M6 4h11l-2 4 2 4H6',
  via: 'M12 3l7 9-7 9-7-9z',
  roundabout: 'M12 21v-7M8 10a4 4 0 1 1 8 0a4 4 0 1 1-8 0M14.8 7.2L19 3M15 3h4v4',
  ferry: 'M3 14h18l-2.5 5h-13zM6 14V9h12v5M10 9V5h4v4M3 21.5c1.5 0 1.5-1 3-1s1.5 1 3 1 1.5-1 3-1 1.5 1 3 1 1.5-1 3-1 1.5 1 3 1',
  swap: 'M7 4v16M3 8l4-4 4 4M17 20V4M13 16l4 4 4-4',
  chevron: 'M6 9l6 6 6-6',
  plus: 'M12 5v14M5 12h14',
  minus: 'M5 12h14',
  close: 'M6 6l12 12M18 6L6 18',
  logo: 'M6 18m-2.5 0a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0M18 6m-2.5 0a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0M8 17c6 0 2-10 8-10',
} as const

export function Icon({ d, size = 18, width = 2 }: { d: string | string[]; size?: number; width?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={width}
      strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {(Array.isArray(d) ? d : [d]).map((p) => <path key={p} d={p} />)}
    </svg>
  )
}

export const laneArrows = (indications: string[]) => indications.map((a) => LANE[a] ?? LANE.through)

export function maneuverPath(m: Step['maneuver']): string {
  if (m.type === 'depart') return PATHS.depart
  if (m.type === 'arrive') return PATHS.arrive
  if (m.type === 'ferry') return PATHS.ferry
  if (m.type === 'roundabout' || m.type === 'rotary') return PATHS.roundabout
  return LANE[TURN[m.modifier ?? ''] ?? 'through']
}
