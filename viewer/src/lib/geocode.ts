// Address search for the point fields, through the open-geocode SDK in client/search (generated
// with `npm run gen:search`). The browser asks the geocoder directly: its answers allow any
// origin, and autocomplete wants every keystroke to be as short a trip as possible. The URL comes
// from RUSTROUTE_SEARCH through getConfig, never from the build, and is passed with every call.
import type { Attribution, Common, Highlight, Point } from '../client/search'
import type { LngLat } from './types'

/** Fewest characters before autocomplete asks the geocoder. */
export const MIN_QUERY = 2
/** How long typing must pause before autocomplete asks, ms. */
export const DEBOUNCE_MS = 200
/** Suggestions shown under a point field. */
export const SUGGESTIONS = 6

/** A geocoder result reduced to what a point field shows and places. */
export interface Place {
  id: string
  /** The full label, e.g. "Piața Unirii, București". */
  label: string
  /** Where the field's text is matched in `label`, as code point offsets. */
  highlights: Highlight[]
  /** The point to route to: the first mapped entrance when there is one, else the result itself. */
  at: LngLat
}

/** Routes go to an entrance rather than a building's centre when OpenStreetMap maps one. */
export function place(f: { geometry: Point; properties: Common & { highlights?: Highlight[] } }): Place {
  const door = f.properties.access?.[0]
  const [lon, lat] = f.geometry.coordinates
  return {
    id: f.properties.id,
    label: f.properties.label,
    highlights: f.properties.highlights ?? [],
    at: door ? [door.lon, door.lat] : [lon, lat],
  }
}

/**
 * A short name for a reverse-geocoded point: reverse labels spell out every enclosing area
 * ("Pasajul Unirii, Macroregiunea Trei, Centrul Civic, București, 030119, România"), which a
 * point field cannot show. The result's name and its town are enough to recognise it.
 */
export function shortLabel(p: Common): string {
  const town = p.context?.locality?.name ?? p.context?.district?.name ?? p.context?.region?.name
  const name = p.address?.housenumber && p.address.street ? `${p.address.street} ${p.address.housenumber}` : p.name
  return town && town !== name ? `${name}, ${town}` : name || p.label
}

/** The credit line the geocoder's licences ask for, e.g. "© OpenStreetMap contributors · OpenAddresses". */
export const credit = (a: Attribution[] | undefined) => (a ?? []).map((x) => x.text).join(' · ')

/** Splits a label into plain and matched runs, by code point so accented letters count once. */
export function runs(label: string, highlights: Highlight[]): { text: string; hit: boolean }[] {
  const chars = Array.from(label)
  const out: { text: string; hit: boolean }[] = []
  let at = 0
  for (const h of [...highlights].sort((x, y) => x.start - y.start)) {
    const start = Math.max(h.start, at)
    const end = Math.min(h.end, chars.length)
    if (end <= start) continue
    if (start > at) out.push({ text: chars.slice(at, start).join(''), hit: false })
    out.push({ text: chars.slice(start, end).join(''), hit: true })
    at = end
  }
  if (at < chars.length) out.push({ text: chars.slice(at).join(''), hit: false })
  return out
}
