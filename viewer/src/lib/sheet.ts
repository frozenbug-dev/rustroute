// The phone bottom sheet: dragged by its handle or header between three heights. It stays
// non-modal, so the map above it keeps working at every height.
import type { PointerEvent as ReactPointerEvent } from 'react'
import { useRef, useState } from 'react'

export type Detent = 'peek' | 'half' | 'full'
const DETENTS: Detent[] = ['peek', 'half', 'full']

/** Below this width the panel is a bottom sheet, px; matches the media query in styles.css. */
export const PHONE_PX = 640
export const phone = () => typeof window !== 'undefined' && window.innerWidth <= PHONE_PX

/** Sheet height at each detent, px: peek shows the header and the route points, half the route summary and the first steps, full leaves a strip of map at the top. */
export function detentPx(d: Detent) {
  const h = typeof window === 'undefined' ? 844 : window.innerHeight
  return d === 'peek' ? 152 : d === 'half' ? Math.min(h * 0.62, 560) : h - 72
}

/** A drag shorter than this is a tap, px. */
const TAP_PX = 6
/** How far ahead a release's speed carries the sheet before it snaps, ms: a flick goes on to the next detent. */
const FLING_MS = 180

export function useSheet() {
  const [detent, setDetent] = useState<Detent>('half')
  const [dragPx, setDragPx] = useState<number | null>(null)
  const drag = useRef<{ y: number; h: number; t: number; moved: boolean } | null>(null)
  // A drag that ends on the handle must not also count as a press on it.
  const dragged = useRef(false)

  const height = (d: { y: number; h: number }, y: number) => Math.max(detentPx('peek') - 40, Math.min(detentPx('full'), d.h + d.y - y))
  const bind = {
    // Capture phase: React Aria's buttons stop pointer events from bubbling, and the handle is one.
    onPointerDownCapture: (e: ReactPointerEvent<HTMLElement>) => {
      const target = e.target as HTMLElement
      if (!phone() || e.button !== 0 || target.closest('input, textarea, a, [role=combobox], button:not(.sheet-handle)')) return
      drag.current = { y: e.clientY, h: detentPx(detent), t: e.timeStamp, moved: false }
      dragged.current = false
    },
    onPointerMoveCapture: (e: ReactPointerEvent<HTMLElement>) => {
      const d = drag.current
      if (!d) return
      if (!d.moved && Math.abs(e.clientY - d.y) < TAP_PX) return
      // Capture only once it is a drag, so a tap still reaches the handle button.
      if (!d.moved) e.currentTarget.setPointerCapture(e.pointerId)
      d.moved = true
      setDragPx(height(d, e.clientY))
    },
    onPointerUpCapture: (e: ReactPointerEvent<HTMLElement>) => {
      const d = drag.current
      drag.current = null
      if (!d?.moved) return
      dragged.current = true
      const h = height(d, e.clientY)
      const speed = (d.y - e.clientY) / Math.max(1, e.timeStamp - d.t)
      const aim = h + speed * FLING_MS
      setDetent(DETENTS.reduce((best, k) => (Math.abs(detentPx(k) - aim) < Math.abs(detentPx(best) - aim) ? k : best)))
      setDragPx(null)
    },
    onPointerCancelCapture: () => { drag.current = null; setDragPx(null) },
  }
  /** The handle's press: peek opens to half, anything else folds back to peek. */
  const toggle = () => {
    if (dragged.current) { dragged.current = false; return }
    setDetent(detent === 'peek' ? 'half' : 'peek')
  }
  return { detent, setDetent, heightPx: dragPx ?? detentPx(detent), dragging: dragPx !== null, bind, toggle }
}
