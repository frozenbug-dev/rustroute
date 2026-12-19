import { Disclosure, DisclosurePanel, Heading, ListBox, ListBoxItem } from 'react-aria-components'

import { duration, meters } from '../lib/geometry'
import type { Intersection, Route, Step } from '../lib/types'
import { Button } from './ui'

const TURN: Record<string, string> = {
  straight: '↑', 'slight left': '↖', left: '←', 'sharp left': '↙', 'slight right': '↗', right: '→', 'sharp right': '↘', uturn: '↶',
}
const ARROW: Record<string, string> = {
  through: '↑', none: '↑', left: '←', right: '→', slight_left: '↖', slight_right: '↗', sharp_left: '↙', sharp_right: '↘',
  reverse: '↶', merge_to_left: '⇖', merge_to_right: '⇗',
}

function icon(m: Step['maneuver']) {
  if (m.type === 'depart') return '●'
  if (m.type === 'arrive') return '⚑'
  if (m.type === 'roundabout') return '⟲'
  return TURN[m.modifier ?? ''] ?? '↑'
}

function Lanes({ at }: { at?: Intersection | null }) {
  if (!at?.lanes) return null
  return (
    <div className="lanes">
      {at.lanes.map((l, i) => (
        <span key={i} className={`lane${l.valid ? ' valid' : ''}${l.recommended ? ' rec' : ''}`} title={l.indications.join(';')}>
          {l.indications.map((a) => ARROW[a] ?? '?').join('')}
        </span>
      ))}
      {at.lane_conflict && <span className="note">arrows disagree with the legal turn</span>}
    </div>
  )
}

export function RouteInfo({ route, step, onStep }: { route: Route; step: number | null; onStep: (i: number) => void }) {
  const kmh = route.duration_ms ? ((route.distance_mm / route.duration_ms) * 3.6).toFixed(1) : '–'
  const chips = [
    route.mode, `avg ${kmh} km/h`, `weight ${route.weight.toLocaleString()}`, `${route.settled.toLocaleString()} settled`,
    `snap A ${route.snaps[0].distance_m.toFixed(1)} m`, `snap B ${route.snaps[1].distance_m.toFixed(1)} m`,
  ]
  if (route.lanes) chips.push(`${route.lanes.changes} lane change${route.lanes.changes === 1 ? '' : 's'}`)
  if (route.lanes?.conflicts) chips.push(`${route.lanes.conflicts} arrow conflicts`)
  const diagnostics = Object.entries(route.diagnostics ?? {}).filter(([, v]) => v).map(([k, v]) => `${k.replaceAll('_', ' ')}: ${v}`)
  // Consecutive arcs on the same way collapse into one entry.
  const ways: { way: number; mm: number; ms: number }[] = []
  for (const t of route.trace) {
    const last = ways.at(-1)
    const mm = Math.abs(t.end_mm - t.start_mm)
    if (last?.way === t.span.way) { last.mm += mm; last.ms += t.duration_ms } else ways.push({ way: t.span.way, mm, ms: t.duration_ms })
  }
  const steps = route.legs?.[0]?.steps ?? []
  return (
    <section>
      <div className="big">{(route.distance_mm / 1e6).toFixed(2)} km · {duration(route.duration_ms)}</div>
      <div className="chips">{chips.map((c) => <span key={c} className="chip">{c}</span>)}</div>
      {route.prediction && (
        <div className="muted">departs {route.prediction.depart_at}, arrives {route.arrive_at} (time-dependent
          {route.prediction.live_revision ? `, live revision ${route.prediction.live_revision}` : ''})</div>
      )}
      {route.live && <div className="muted">live revision {route.live.revision} at {route.live.effective_time}</div>}
      {diagnostics.length > 0 && <div className="warn">Graph diagnostics: {diagnostics.join(', ')}</div>}
      {steps.length > 0 && (
        <>
          <h2>Steps</h2>
          <ListBox
            aria-label="Steps" className="steps" selectionMode="single"
            selectedKeys={step === null ? [] : [step]}
            onSelectionChange={(keys) => { const [k] = [...keys]; if (k !== undefined) onStep(Number(k)) }}
          >
            {steps.map((s, i) => {
              const at = s.intersections.find((x) => x.lanes && x.geometry_index === s.geometry_range[0]) ?? (s.maneuver.type === 'depart' ? null : s.intersections[0])
              return (
                <ListBoxItem key={i} id={i} className="step" textValue={s.instruction}>
                  <span className="icon">{icon(s.maneuver)}</span>
                  <span>{s.instruction}</span>
                  <span className="dist">{s.distance_mm ? meters(s.distance_mm) : ''}</span>
                  <Lanes at={at} />
                </ListBoxItem>
              )
            })}
          </ListBox>
        </>
      )}
      <Disclosure className="disclosure">
        <Heading><Button slot="trigger" className="disclosure-trigger">{ways.length} ways, {route.trace.length} arcs</Button></Heading>
        <DisclosurePanel>
          <ol className="ways">
            {ways.map((w, i) => (
              <li key={i}>
                <a href={`https://www.openstreetmap.org/way/${w.way}`} target="_blank" rel="noopener">{w.way}</a>{' '}
                <span className="muted">{(w.mm / 1000).toFixed(0)} m, {(w.ms / 1000).toFixed(0)} s</span>
              </li>
            ))}
          </ol>
        </DisclosurePanel>
      </Disclosure>
    </section>
  )
}
