import { Disclosure, DisclosurePanel, Heading, ListBox, ListBoxItem } from 'react-aria-components'

import { allSteps, duration, meters } from '../lib/geometry'
import type { Intersection, Route } from '../lib/types'
import { Icon, laneArrows, maneuverPath, PATHS } from './icons'
import { Button } from './ui'

function Lanes({ at }: { at?: Intersection | null }) {
  if (!at?.lanes) return null
  const n = at.lanes.length
  const rec = at.lanes.flatMap((l, i) => (l.recommended ? [n - i] : []))
  // Lane 1 is the rightmost (the list runs left to right).
  const label = rec.length ? `Use lane ${rec.join(' or ')} of ${n}, counted from the right` : `${n} lanes`
  return (
    <span className="lanes" role="img" aria-label={label}>
      {at.lanes.map((l, i) => (
        <span key={i} className={`lane${l.valid ? ' valid' : ''}${l.recommended ? ' rec' : ''}`} title={l.indications.join(';')}>
          <Icon d={laneArrows(l.indications)} size={14} width={2.4} />
        </span>
      ))}
      {at.lane_conflict && <span className="note">arrows disagree with the legal turn</span>}
    </span>
  )
}

const clock = (iso: string) => iso.slice(11, 16)

export function RouteInfo({ route, step, onStep }: { route: Route; step: number | null; onStep: (i: number) => void }) {
  const kmh = route.duration_ms ? ((route.distance_mm / route.duration_ms) * 3.6).toFixed(1) : '–'
  const diagnostics = Object.entries(route.diagnostics ?? {}).filter(([, v]) => v).map(([k, v]) => `${k.replaceAll('_', ' ')}: ${Number(v).toLocaleString()}`)
  // Consecutive arcs on the same way collapse into one entry.
  const ways: { way: number; mm: number; ms: number }[] = []
  for (const t of route.trace) {
    const last = ways.at(-1)
    const mm = Math.abs(t.end_mm - t.start_mm)
    if (last?.way === t.span.way) { last.mm += mm; last.ms += t.duration_ms } else ways.push({ way: t.span.way, mm, ms: t.duration_ms })
  }
  const steps = allSteps(route)
  // Every leg but the last ends with an `arrive` at a via point: number them in order.
  const vias = new Map<number, number>()
  steps.forEach((s, i) => { if (s.maneuver.type === 'arrive' && i < steps.length - 1) vias.set(i, vias.size + 1) })
  return (
    <>
      <section className="summary">
        <div className="headline">
          <span className="time">{duration(route.duration_ms)}</span>
          <span className="km">{(route.distance_mm / 1e6).toFixed(2)} km</span>
        </div>
        <div className="chips">
          {route.live && <span className="chip live" title={`effective ${route.live.effective_time}`}><span className="dot" />Live · revision {route.live.revision}</span>}
          {route.prediction && (
            <span className="chip">departs {clock(route.prediction.depart_at)} → arrives {route.arrive_at ? clock(route.arrive_at) : '?'} UTC</span>
          )}
          <span className="chip">avg {kmh} km/h</span>
          {route.lanes && <span className="chip">{route.lanes.changes} lane change{route.lanes.changes === 1 ? '' : 's'}</span>}
          {route.lanes?.conflicts ? <span className="chip warn">{route.lanes.conflicts} arrow conflicts</span> : null}
        </div>
      </section>

      {steps.length > 0 && (
        <Disclosure className="engine guidance" defaultExpanded>
          <Heading>
            <Button slot="trigger" className="engine-trigger">
              <Icon d="M9 6l6 6-6 6" size={14} width={2.5} />
              Directions
              <span className="count muted">{steps.length} steps{vias.size ? ` · ${vias.size} via point${vias.size === 1 ? '' : 's'}` : ''}</span>
            </Button>
          </Heading>
          <DisclosurePanel>
            <ListBox
              aria-label="Steps" className="steps" selectionMode="single"
              selectedKeys={step === null ? [] : [step]}
              onSelectionChange={(keys) => { const [k] = [...keys]; if (k !== undefined) onStep(Number(k)) }}
            >
              {steps.map((s, i) => {
                const at = s.intersections.find((x) => x.lanes && x.geometry_index === s.geometry_range[0]) ?? (s.maneuver.type === 'depart' ? null : s.intersections[0])
                const via = vias.get(i)
                const text = via ? `Via point ${via} reached` : s.instruction
                return (
                  <ListBoxItem key={i} id={i} className={`step${via ? ' via' : ''}`} textValue={text}>
                    <span className="glyph"><Icon d={via ? PATHS.via : maneuverPath(s.maneuver)} size={16} width={2.2} /></span>
                    <span className="body">
                      <span>{text}</span>
                      <Lanes at={at} />
                    </span>
                    <span className="dist">{s.distance_mm ? meters(s.distance_mm) : ''}</span>
                  </ListBoxItem>
                )
              })}
            </ListBox>
          </DisclosurePanel>
        </Disclosure>
      )}

      <Disclosure className="engine">
        <Heading>
          <Button slot="trigger" className="engine-trigger">
            <Icon d="M9 6l6 6-6 6" size={14} width={2.5} />
            Engine details
            {diagnostics.length > 0 && <span className="count">{diagnostics.length} diagnostics</span>}
          </Button>
        </Heading>
        <DisclosurePanel>
          <dl className="facts">
            <div><dt>weight</dt><dd>{route.weight.toLocaleString()}</dd></div>
            <div><dt>settled states</dt><dd>{route.settled.toLocaleString()}</dd></div>
            <div><dt>snap A</dt><dd>{route.snaps[0].distance_m.toFixed(1)} m</dd></div>
            <div><dt>snap B</dt><dd>{route.snaps[route.snaps.length - 1].distance_m.toFixed(1)} m</dd></div>
            <div><dt>arcs</dt><dd>{route.trace.length.toLocaleString()}</dd></div>
            <div><dt>ways</dt><dd>{ways.length.toLocaleString()}</dd></div>
          </dl>
          {diagnostics.length > 0 && <p className="notice warn">Graph diagnostics: {diagnostics.join(', ')}.</p>}
          <ol className="ways">
            {ways.map((w, i) => (
              <li key={i}>
                <a href={`https://www.openstreetmap.org/way/${w.way}`} target="_blank" rel="noopener">{w.way}</a>
                <span>{(w.mm / 1000).toFixed(0)} m · {(w.ms / 1000).toFixed(0)} s</span>
              </li>
            ))}
          </ol>
        </DisclosurePanel>
      </Disclosure>
    </>
  )
}
