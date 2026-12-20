import type { Dispatch } from 'react'
import { ToggleButton, ToggleButtonGroup, Toolbar } from 'react-aria-components'

import type { Arc } from '../lib/geometry'
import { arcLabel } from '../lib/geometry'
import type { Review, ReviewAction } from '../lib/review'
import { colorOf, KINDS } from '../lib/review'
import { Button, Text } from './ui'

interface Props {
  review: Review
  arcs: Arc[]
  /** One line describing the route under review, e.g. "Car · 3.50 km · 4 min 14 s". */
  summary: string
  dispatch: Dispatch<ReviewAction>
  onZoom: (n: number) => void
  onExport: () => void
  onDownload: () => void
  onCopy: () => void
  exporting: boolean
  message: { kind: 'ok' | 'warn'; text: string; path?: string } | null
}

export function ReviewPanel({ review, arcs, summary, dispatch, onZoom, onExport, onDownload, onCopy, exporting, message }: Props) {
  return (
    <section className="review">
      <div className="review-head">
        <h2 className="review-title">Review this route</h2>
        <p className="sub">{summary}</p>
      </div>
      <p className="hint">
        Click the route to flag a piece, <kbd>Shift</kbd>-click to flag everything up to it, click again to unflag.
        Click next to the route to drop a point ("should go here"). Both go into the selected issue.
      </p>
      <h3 className="eyebrow">Issues · {review.issues.length}</h3>
      {review.issues.length === 0 && <p className="muted">No issues yet: click the route to start one.</p>}
      {review.issues.map((issue) => {
        const mine = issue.arcs.map((k) => arcs[k]).filter(Boolean)
        const m = Math.round(mine.reduce((t, a) => t + a.mm, 0) / 1000)
        const active = issue.n === review.active
        return (
          <div key={issue.n} className={`issue${active ? ' active' : ''}`} style={{ '--c': colorOf(issue.n) } as React.CSSProperties}
            onFocusCapture={() => !active && dispatch({ type: 'select', n: issue.n })}>
            <div className="issue-head">
              <Button className="issue-title" onPress={() => dispatch({ type: 'select', n: issue.n })}>
                <span className="badge">{issue.n}</span>
                <span className="issue-name">
                  <span>Issue {issue.n}</span>
                  <span className="meta">{mine.length} piece{mine.length === 1 ? '' : 's'} · {m} m · {issue.points.length} point{issue.points.length === 1 ? '' : 's'}</span>
                </span>
              </Button>
              <Button className="btn small" onPress={() => onZoom(issue.n)}>Zoom</Button>
              <Button className="btn small danger" aria-label={`Delete issue ${issue.n}`} onPress={() => dispatch({ type: 'delete', n: issue.n })}>Delete</Button>
            </div>
            {active && (
              <>
                <ToggleButtonGroup className="kinds" aria-label="What is wrong" selectionMode="single" disallowEmptySelection
                  selectedKeys={[issue.kind]}
                  onSelectionChange={(keys) => { const [k] = [...keys]; if (k !== undefined) dispatch({ type: 'edit', n: issue.n, kind: String(k) as typeof issue.kind }) }}>
                  {KINDS.map((k) => <ToggleButton key={k} id={k} className="kind">{k}</ToggleButton>)}
                </ToggleButtonGroup>
                <Text label={`Issue ${issue.n} note`} hideLabel multiline value={issue.note} placeholder="Why is this wrong? What should happen?"
                  onChange={(note) => dispatch({ type: 'edit', n: issue.n, note })} />
                {mine.length > 0 && <ul className="arcs">{mine.map((a) => <li key={a.index}>{arcLabel(a)}</li>)}</ul>}
              </>
            )}
          </div>
        )
      })}
      <Button className="btn" onPress={() => dispatch({ type: 'new' })}>+ New issue <kbd>N</kbd></Button>
      <Text label="What should the route do instead?" multiline value={review.note} placeholder="What did you expect instead?"
        onChange={(note) => dispatch({ type: 'note', note })} />
      <Toolbar className="actions" aria-label="Export">
        <Button className="btn dark wide" onPress={onExport} isDisabled={exporting}>{exporting ? 'Saving…' : 'Export review report'}</Button>
        <Button className="btn" onPress={onDownload}>Download</Button>
        <Button className="btn" onPress={onCopy}>Copy JSON</Button>
        <Button className="btn danger" onPress={() => confirm('Drop all issues and the note?') && dispatch({ type: 'reset' })}>Reset</Button>
      </Toolbar>
      {message && (
        <div className={`notice ${message.kind}`}>
          {message.text}
          {message.path && (
            <>
              <code>{message.path}</code>
              <Button className="link" onPress={() => navigator.clipboard.writeText(message.path!)}>copy path</Button>
            </>
          )}
        </div>
      )}
    </section>
  )
}
