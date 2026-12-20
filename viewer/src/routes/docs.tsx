import { ApiReferenceReact } from '@scalar/api-reference-react'
import scalarCss from '@scalar/api-reference-react/style.css?url'
import { useSuspenseQuery } from '@tanstack/react-query'
import { ClientOnly, createFileRoute, Link } from '@tanstack/react-router'

import { getOpenApi } from '../server/api.functions'

const openapi = {
  queryKey: ['openapi'],
  queryFn: async () => JSON.parse(await getOpenApi()) as { spec: Record<string, unknown>; source: string },
  staleTime: 60_000,
}

// /docs: the HTTP API of `rustroute serve`, rendered by Scalar. "Try it" sends requests to
// the servers listed in the document (RUSTROUTE_PUBLIC_API, else RUSTROUTE_SERVE).
export const Route = createFileRoute('/docs')({
  head: () => ({ meta: [{ title: 'rustroute API' }], links: [{ rel: 'stylesheet', href: scalarCss }] }),
  loader: ({ context }) => context.queryClient.ensureQueryData(openapi),
  component: Docs,
  errorComponent: ({ error }) => (
    <div className="docs">
      <nav className="docs-bar"><Link to="/">← Viewer</Link></nav>
      <p className="docs-loading err">{(error as Error).message}. Start a server with <code>mise run serve:romania</code>, or point <code>RUSTROUTE_SERVE</code> at yours.</p>
    </div>
  ),
})

function Docs() {
  const { data } = useSuspenseQuery(openapi)
  return (
    <div className="docs">
      <nav className="docs-bar">
        <Link to="/">← Viewer</Link>
        <span>OpenAPI from {data.source}</span>
      </nav>
      {/* Scalar renders in the browser only. */}
      <ClientOnly fallback={<p className="docs-loading">Loading the API reference…</p>}>
        <ApiReferenceReact configuration={{
          content: data.spec,
          hideClientButton: true,
          withDefaultFonts: false,
          showDeveloperTools: 'never',
          telemetry: false,
          agent: { disabled: true },
        }} />
      </ClientOnly>
    </div>
  )
}
