// Server functions the viewer calls through TanStack Query.
import { createServerFn } from '@tanstack/react-start'

import type { LiveLayer, Route, RouteParams } from '../lib/types'
import * as rr from './rustroute.server'

export const getGraphs = createServerFn().handler(() => rr.listGraphs())

export const getConfig = createServerFn().handler(() => rr.config())

export const getRoute = createServerFn()
  .validator((p: RouteParams) => p)
  .handler(async ({ data }) => JSON.stringify(await rr.route(data)))

export const getLive = createServerFn()
  .validator((graph: string) => graph)
  .handler(async ({ data }) => JSON.stringify(await rr.live(data)))

export const getOutput = createServerFn()
  .validator((name: string) => name)
  .handler(async ({ data }) => {
    const body = await rr.output(data)
    if (!body) throw new Error(`no ${JSON.stringify(data)} in data/out`)
    return body.toString('utf8')
  })

export const getOpenApi = createServerFn().handler(async () => JSON.stringify(await rr.openapi()))

export const saveReport = createServerFn({ method: 'POST' })
  .validator((p: { report: string; mode: string; png: string | null }) => p)
  .handler(({ data }) => rr.saveReport(data.report, data.mode, data.png))

// The route and live JSON travel as strings: they are plain data, and this skips
// re-serialising large geometry through the RPC layer.
export const parseRoute = (s: string) => JSON.parse(s) as Route
export const parseLive = (s: string) => JSON.parse(s) as LiveLayer
