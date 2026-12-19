import { createFileRoute } from '@tanstack/react-router'

import { output } from '../server/rustroute.server'

// /out/<file> serves JSON results written into data/out/, e.g. ortools-vrp.geojson.
export const Route = createFileRoute('/out/$name')({
  server: {
    handlers: {
      GET: async ({ params }) => {
        const body = await output(params.name)
        return body
          ? new Response(new Uint8Array(body), { headers: { 'Content-Type': 'application/json' } })
          : Response.json({ error: `no ${JSON.stringify(params.name)} in data/out` }, { status: 404 })
      },
    },
  },
})
