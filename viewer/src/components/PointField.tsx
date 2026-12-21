import { useQuery } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'
import { ComboBox, Input, ListBox, ListBoxItem, Popover } from 'react-aria-components'
import type { Key } from 'react-aria-components'

import { autocompleteOptions, reverseOptions } from '../client/search/@tanstack/react-query.gen'
import { credit, DEBOUNCE_MS, MIN_QUERY, place, runs, shortLabel, SUGGESTIONS } from '../lib/geocode'
import type { Place } from '../lib/geocode'
import { fmtPoint, point } from '../lib/search'
import type { LngLat } from '../lib/types'
import { Icon, PATHS } from './icons'
import { Button } from './ui'

/** The value as typed: a point when it reads as "lon,lat", spaces allowed. */
const typedPoint = (t: string) => point(t.replace(/\s+/g, ''))

function useDebounced<T>(value: T, ms: number): T {
  const [settled, setSettled] = useState(value)
  useEffect(() => {
    const t = setTimeout(() => setSettled(value), ms)
    return () => clearTimeout(t)
  }, [value, ms])
  return settled
}

/**
 * One route point: A, B or a via point. Type an address and pick a suggestion, type "lon,lat",
 * or focus the field and click the map. A set point shows the geocoder's name for it; the URL
 * keeps only coordinates, so a link never depends on the geocoder.
 */
export function PointField({ label, value, via = false, picking, search, near, onPick, onCommit, onRemove }: {
  label: string
  /** The point as "lon,lat", as the URL holds it. */
  value?: string
  via?: boolean
  picking: boolean
  /** The geocoder's base URL, or null when address search is off. */
  search: string | null
  /** Where the map is looking, to prefer nearby results among equally good ones. */
  near: () => LngLat | null
  onPick: () => void
  onCommit: (p: LngLat | null) => void
  onRemove?: () => void
}) {
  const name = via ? `via point ${label}` : label
  const at = point(value)
  // A suggestion picked here already names its point; asking the geocoder again would only
  // swap the name the user chose for whatever lies nearest.
  const chosen = useRef<{ value: string; label: string } | null>(null)
  const named = useQuery({
    ...reverseOptions({ baseUrl: search ?? '', query: { lon: at?.[0] ?? 0, lat: at?.[1] ?? 0, limit: 1 } }),
    enabled: !!search && !!at && chosen.current?.value !== value,
    staleTime: Infinity,
    retry: false,
    select: (r) => (r.features[0] ? shortLabel(r.features[0].properties) : null),
  })
  const shown = (chosen.current?.value === value ? chosen.current?.label : named.data) ?? value ?? ''

  // `editing` holds what the user typed until it is committed or abandoned; otherwise the field
  // shows the point's name.
  const [editing, setEditing] = useState<string | null>(null)
  const text = editing ?? shown
  const q = useDebounced(editing?.trim() ?? '', DEBOUNCE_MS)
  const focus = near()
  const suggest = useQuery({
    ...autocompleteOptions({
      baseUrl: search ?? '',
      query: { q, limit: SUGGESTIONS, ...(focus ? { focus: focus.map((v) => v.toFixed(3)).join(',') } : {}) },
    }),
    enabled: !!search && editing !== null && q.length >= MIN_QUERY && !typedPoint(q),
    staleTime: 60_000,
    retry: false,
    placeholderData: (prev) => prev,
  })
  const places: Place[] = editing !== null && q.length >= MIN_QUERY ? (suggest.data?.features.map(place) ?? []) : []

  const input = useRef<HTMLInputElement>(null)
  const field = useRef<HTMLDivElement>(null)
  const picked = useRef(false)
  const choose = (key: Key | null) => {
    const p = places.find((x) => x.id === key)
    if (!p) return
    chosen.current = { value: fmtPoint(p.at), label: p.label }
    setEditing(null)
    onCommit(p.at)
    // React Aria then focuses the input again and writes the pick's label into it, which would
    // restart map picking and reopen the menu; leaving the field closes it and frees the next
    // map click.
    picked.current = true
    setTimeout(() => { input.current?.blur(); picked.current = false }, 0)
  }
  /** Enter or leaving the field: a typed point is placed, anything else falls back to the point's name. */
  const commit = () => {
    if (editing === null) return
    const t = editing.trim()
    setEditing(null)
    if (!t) return onCommit(null)
    const p = typedPoint(t)
    if (p && fmtPoint(p) !== value) onCommit(p)
  }

  return (
    <ComboBox ref={field} className={`point${picking ? ' picking' : ''}`} aria-label={`Point ${name}: an address, or longitude,latitude`}
      items={places} inputValue={text} selectedKey={null} allowsCustomValue allowsEmptyCollection menuTrigger="input" defaultFilter={() => true}
      onInputChange={setEditing} onSelectionChange={choose}>
      <span className={`pin-mark${via ? ' via' : ''}`} aria-hidden="true">{label}</span>
      <Input ref={input} className="point-input" data-coords={typedPoint(text) ? true : undefined}
        placeholder={picking ? `Click the map to set ${name}` : search ? 'Search, or click here and then the map' : 'Click here, then the map, or type lon,lat'}
        onFocus={(e) => { if (picked.current) return; onPick(); e.currentTarget.select() }} onBlur={commit} onKeyDown={(e) => {
          if (e.key === 'Enter' && typedPoint(text)) commit()
          if (e.key === 'Escape' && !places.length) { setEditing(null); e.currentTarget.blur() }
        }} />
      {onRemove && <Button className="point-remove" aria-label={`Remove ${name}`} onPress={onRemove}><Icon d={PATHS.close} size={12} width={2.4} /></Button>}
      <Popover className="popover suggest" triggerRef={field} placement="bottom start" offset={6}
        style={{ width: field.current?.offsetWidth }}>
        <ListBox className="menu" renderEmptyState={() => null}>
          {(p: Place) => (
            <ListBoxItem id={p.id} textValue={p.label} className="menu-item">
              {runs(p.label, p.highlights).map((r, i) => (r.hit ? <mark key={i}>{r.text}</mark> : <span key={i}>{r.text}</span>))}
            </ListBoxItem>
          )}
        </ListBox>
        {suggest.data && <div className="suggest-credit">{credit(suggest.data.geocoding.attribution)}</div>}
      </Popover>
    </ComboBox>
  )
}
