import { render } from 'pele'
import { useId } from 'react'

// Render repository-owned Mermaid blocks on the server so static pages need no diagram runtime.
export function Mermaid({ chart }: { chart: string }) {
  const idPrefix = useId().replace(/[^a-zA-Z0-9_-]/g, '')
  const { svg } = render(chart, { idPrefix })
  return <div className="diagram" dangerouslySetInnerHTML={{ __html: svg }} />
}
