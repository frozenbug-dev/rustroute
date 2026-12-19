import type { Dispatch } from 'react'
import { Toolbar } from 'react-aria-components'

import type { Arc } from '../lib/geometry'
import { arcLabel } from '../lib/geometry'
import type { Review, ReviewAction } from '../lib/review'
import { colorOf, KINDS } from '../lib/review'
import { Button, Picker, Text } from './ui'

interface Props {
  review: Review
  arcs: Arc[]
  dispatch: Dispatch<ReviewAction>
  onZoom: (n: number) => void
  onExport: () => void
  onDownload: () => void
  onCopy: () => void
  exporting: boolean
  message: { kind: 'ok' | 'warn'; text: string; path?: string } | null
}

export function ReviewPanel({ review, arcs, dispatch, onZoom, onExport, onDownload, onCopy, exporting, message }: Props) {
  return (
    <section className="review">
      <p className="hint">
        Click the route to flag a piece, <kbd>Shift</kbd>-click to flag everything up to it, click again to unflag.
        Click the map next to the route to drop a point (e.g. "should go here"). Both go into the selected issue.
      </p>
      {review.issues.length === 0 && <p className="muted">No issues yet: click the route to start one.</p>}
      {review.issues.map((issue) => {
        const mine = issue.arcs.map((k) => arcs[k]).filter(Boolean)
        const m = Math.round(mine.reduce((t, a) => t + a.mm, 0) / 1000)
        const active = issue.n === review.active
        return (
          <div key={issue.n} className={`issue${active ? ' active' : ''}`} style={{ '--c': colorOf(issue.n) } as React.CSSProperties}
            onFocusCapture={() => !active && dispatch({ type: 'select', n: issue.n })}>
            <header>
              <Button className="issue-title" onPress={() => dispatch({ type: 'select', n: issue.n })}>Issue {issue.n}</Button>
              <span className="grow">
                {mine.length} piece{mine.length === 1 ? '' : 's'}, {m} m · {issue.points.length} point{issue.points.length === 1 ? '' : 's'}
              </span>
              <Button className="link" onPress={() => onZoom(issue.n)}>zoom</Button>
              <Button className="link danger" onPress={() => dispatch({ type: 'delete', n: issue.n })}>delete</Button>
            </header>
            <Picker label="Kind" compact value={issue.kind} options={[...KINDS]} onChange={(kind) => dispatch({ type: 'edit', n: issue.n, kind })} />
            <Text label={`Issue ${issue.n} note`} hideLabel multiline value={issue.note} placeholder="Why is this wrong? What should happen?"
              onChange={(note) => dispatch({ type: 'edit', n: issue.n, note })} />
            {mine.length > 0 && <ul className="arcs">{mine.map((a) => <li key={a.index}>{arcLabel(a)}</li>)}</ul>}
          </div>
        )
      })}
      <Button className="btn" onPress={() => dispatch({ type: 'new' })}>+ New issue <kbd>N</kbd></Button>
      <h2>Overall note</h2>
      <Text label="Overall note" hideLabel multiline value={review.note} placeholder="What did you expect instead?"
        onChange={(note) => dispatch({ type: 'note', note })} />
      <Toolbar className="actions" aria-label="Export">
        <Button className="btn primary" onPress={onExport} isDisabled={exporting}>{exporting ? 'Saving…' : 'Export report'}</Button>
        <Button className="btn" onPress={onDownload}>Download</Button>
        <Button className="btn" onPress={onCopy}>Copy JSON</Button>
        <Button className="btn danger" onPress={() => confirm('Drop all issues and the note?') && dispatch({ type: 'reset' })}>Reset</Button>
      </Toolbar>
      {message && (
        <div className={`message ${message.kind}`}>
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
