// Server-only side of the viewer. Routes, live layers and the API document come from running
// `reroute serve` instances over HTTP; the viewer never runs the binary. Only result files and
// review reports are read and written here, under RUSTROUTE_OUT.
//
// Everything is configured with environment variables read when the server starts, so one
// build (and one Docker image) works anywhere:
//   RUSTROUTE_SERVE       servers to ask, comma separated: URL or NAME=URL (default http://127.0.0.1:8091)
//   RUSTROUTE_PUBLIC_API  the same servers as the browser reaches them, in the same order, for
//                         the API docs' requests (default: RUSTROUTE_SERVE)
//   RUSTROUTE_TILES       Martin's URL as the browser reaches it (default: this host on :3001)
//   RUSTROUTE_BASE        reroute-light (default), reroute-dark, rustile, positron or liberty
//   RUSTROUTE_OUT         where review reports are written and overlays read (default ../data/out)
//   RUSTROUTE_SEARCH      open-geocode URL (defaults to https://search.frozenbug.dev, empty disables search)
import { existsSync } from 'node:fs'
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'

import type { RouteParams } from '../lib/types'

const GRAPHS = resolve((process.env.REROUTE_OUT ?? process.env.RUSTROUTE_OUT) || join(process.cwd(), '../data/out'))
const REPORTS = join(GRAPHS, 'reports')
const list = (value: string | undefined) => (value ?? '').split(',').map((entry) => entry.trim()).filter(Boolean)
const PUBLIC = list((process.env.REROUTE_PUBLIC_API ?? process.env.RUSTROUTE_PUBLIC_API))
const SERVE = list((process.env.REROUTE_SERVE ?? process.env.RUSTROUTE_SERVE) ?? 'http://127.0.0.1:8091').map((entry, i) => {
  const named = entry.match(/^([\w.-]+)=(.+)$/)
  const url = (named?.[2] ?? entry).replace(/\/$/, '')
  return { name: named?.[1] ?? null, url, public: (PUBLIC[i] ?? url).replace(/\/$/, '') }
})

const SEARCH = ((process.env.REROUTE_SEARCH ?? process.env.RUSTROUTE_SEARCH) ?? 'https://search.frozenbug.dev').trim().replace(/\/$/, '')

/** What the page needs to know at runtime: where the browser finds the tiles and the geocoder, and the default base. */
export function config() {
  return { tiles: (process.env.REROUTE_TILES ?? process.env.RUSTROUTE_TILES)?.replace(/\/$/, '') || null, base: (process.env.REROUTE_BASE ?? process.env.RUSTROUTE_BASE) || null, search: SEARCH || null }
}
const COORD = /^-?\d+(\.\d+)?,-?\d+(\.\d+)?$/
const INSTANT = /^\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d)?Z$/
const MODES = new Set(['car', 'bike', 'walk'])

export class RouteError extends Error {}

interface Health {
  graph: string
  live: { revision: number } | null
}

interface Backend {
  name: string
  url: string
  /** The URL as the browser reaches it. */
  public: string
  live: boolean
}

/** Ask every server which graph it serves; the answer is kept briefly so a route costs one call. */
async function discover(): Promise<{ backends: Backend[]; down: string[] }> {
  const answers = await Promise.all(
    SERVE.map(async ({ name, url, public: publicUrl }) => {
      try {
        const res = await fetch(`${url}/health`, { signal: AbortSignal.timeout(2000) })
        const health = (await res.json()) as Health
        return { name: name ?? (health.graph || url), url, public: publicUrl, live: health.live != null }
      } catch {
        return url
      }
    }),
  )
  const backends = answers.filter((a): a is Backend => typeof a !== 'string')
  const down = answers.filter((a): a is string => typeof a === 'string')
  return { backends, down }
}

let cached: { at: number; value: ReturnType<typeof discover> } | null = null
function backends() {
  if (!cached || Date.now() - cached.at > 5000) cached = { at: Date.now(), value: discover() }
  return cached.value
}

async function backend(graph: string): Promise<Backend> {
  const found = (await backends()).backends.find((b) => b.name === graph)
  if (!found) {
    cached = null
    throw new RouteError(`no running reroute serve answers graph ${JSON.stringify(graph)}`)
  }
  return found
}

/** Call a server and return its JSON, turning a schema 1 error body into a RouteError. */
async function call(url: string, init?: RequestInit): Promise<unknown> {
  let res: Response
  try {
    res = await fetch(url, { ...init, signal: AbortSignal.timeout(60000) })
  } catch (e) {
    cached = null
    throw new RouteError(`reroute serve at ${new URL(url).origin} did not answer: ${(e as Error).message}`)
  }
  const body = (await res.json().catch(() => null)) as { error?: { message?: string } } | null
  if (!res.ok) throw new RouteError(body?.error?.message ?? `reroute serve answered ${res.status}`)
  return body
}

export async function listGraphs() {
  const { backends: found, down } = await backends()
  return {
    graphs: found.map((b) => b.name).sort(),
    live: found.filter((b) => b.live).map((b) => b.name),
    servers: SERVE.map((s) => s.url),
    down,
  }
}

export async function route(p: RouteParams) {
  const via = Array.isArray(p.via) ? p.via : []
  if (!MODES.has(p.mode) || ![p.from, ...via, p.to].every((c) => COORD.test(c)) || via.length > 23) throw new RouteError('bad mode or coordinates')
  if (p.depart && !INSTANT.test(p.depart)) throw new RouteError('bad departure instant')
  const { url } = await backend(p.graph)
  const point = (s: string) => s.split(',').map(Number)
  const request = {
    schema: 1, mode: p.mode, locations: [p.from, ...via, p.to].map(point), steps: true, lanes: true,
    connected: p.connected,
    ...(p.radius_m ? { radius_m: Math.max(1, Math.round(p.radius_m)) } : {}),
    ...(p.depart ? { depart_at: p.depart } : {}),
  }
  return call(`${url}/route`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(request),
  })
}

/** The arcs the server's live snapshot closes or slows, as GeoJSON. */
export async function live(graph: string) {
  const { url } = await backend(graph)
  return call(`${url}/live/features`)
}

/** JSON results written directly into the graphs directory, e.g. ortools-vrp.geojson. */
export async function output(name: string) {
  const names = existsSync(GRAPHS) ? await readdir(GRAPHS) : []
  if (!names.includes(name) || !/\.(geo)?json$/.test(name)) return null
  return readFile(join(GRAPHS, name))
}

/** Writes a review report (and its map snapshot) under data/out/reports/. */
export async function saveReport(report: string, mode: string, png: string | null) {
  await mkdir(REPORTS, { recursive: true })
  const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)
  const base = `${stamp}-${mode.replace(/[^a-z]/g, '') || 'route'}`
  const json = join(REPORTS, `${base}.json`)
  JSON.parse(report) // only well-formed reports are written
  await writeFile(json, report)
  let image: string | null = null
  if (png?.startsWith('data:image/png;base64,')) {
    image = join(REPORTS, `${base}.png`)
    await writeFile(image, Buffer.from(png.slice('data:image/png;base64,'.length), 'base64'))
  }
  return { path: json, image }
}

// The OpenAPI document of the first running server, with every running server, as the browser
// reaches it, to try requests against.
export async function openapi() {
  const { backends: found } = await backends()
  const servers = found.map((b) => ({ url: b.public, description: `reroute serve (${b.name})` }))
  for (const { url } of found) {
    try {
      const spec = (await call(`${url}/openapi.json`)) as Record<string, unknown>
      return { spec: { ...spec, servers }, source: url }
    } catch {
      // Gone since discovery: try the next one.
    }
  }
  throw new RouteError(`no reroute serve answers at ${SERVE.map((s) => s.url).join(', ')}`)
}
