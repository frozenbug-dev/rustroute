// Server-only side of the viewer: runs the release `rustroute` binary against graphs in
// data/out/, or forwards to a running `rustroute serve` (RUSTROUTE_SERVE=romania=http://...).
// Every CLI request reopens the graph, so expect about a second per Romania route.
import { execFile } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'

import type { RouteParams } from '../lib/types'

const ROOT = resolve(process.env.RUSTROUTE_ROOT ?? join(process.cwd(), '..'))
const BIN = process.env.RUSTROUTE_BIN ?? join(ROOT, 'target/release/rustroute')
const GRAPHS = process.env.RUSTROUTE_GRAPHS ?? join(ROOT, 'data/out')
const TYPICAL = process.env.RUSTROUTE_TYPICAL ?? join(ROOT, 'examples/predict/bucharest-typical.json')
const REPORTS = join(GRAPHS, 'reports')
// NAME=URL pairs, comma separated: answer that graph from `rustroute serve`.
const BACKENDS = new Map(
  (process.env.RUSTROUTE_SERVE ?? '')
    .split(',')
    .filter(Boolean)
    .map((pair) => pair.split('=', 2) as [string, string]),
)
const COORD = /^-?\d+(\.\d+)?,-?\d+(\.\d+)?$/
const INSTANT = /^\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d)?Z$/
const MODES = new Set(['car', 'bike', 'walk'])

export class RouteError extends Error {}

async function graphFiles(): Promise<Map<string, string>> {
  const names = existsSync(GRAPHS) ? await readdir(GRAPHS) : []
  return new Map(names.filter((n) => n.endsWith('.rr')).map((n) => [n.slice(0, -3), join(GRAPHS, n)]))
}

export async function listGraphs() {
  const graphs = [...(await graphFiles()).keys()].sort()
  // A live store for graph X lives in data/out/X.live/ (see `rustroute live`).
  const live = graphs.filter((g) => existsSync(join(GRAPHS, `${g}.live`)) && statSync(join(GRAPHS, `${g}.live`)).isDirectory())
  return { graphs, live, binary: existsSync(BIN) }
}

function run(args: string[]): Promise<unknown> {
  if (!existsSync(BIN)) throw new RouteError(`missing ${BIN}: run \`cargo build --release\` first`)
  return new Promise((done, fail) => {
    execFile(BIN, args, { env: { RUST_LOG: 'warn', PATH: '/usr/bin:/bin' }, maxBuffer: 256 << 20 }, (err, stdout, stderr) => {
      if (!err) {
        try {
          return done(JSON.parse(stdout))
        } catch {
          return fail(new RouteError('rustroute printed something that is not JSON'))
        }
      }
      try {
        return fail(new RouteError(JSON.parse(stdout).error.message))
      } catch {
        const lines = stderr.trim().split('\n').filter((l) => l.startsWith('Error'))
        const msg = lines.at(-1) ?? stderr.trim().slice(-500)
        return fail(new RouteError(msg.replace(/^Error: /, '')))
      }
    })
  })
}

function liveFlags(graph: string, at?: string | null) {
  const store = join(GRAPHS, `${graph}.live`)
  if (!existsSync(store) || (at && !INSTANT.test(at))) throw new RouteError('no live store or bad instant')
  return ['--live', store, ...(at ? ['--live-at', at] : [])]
}

/** Answer from `rustroute serve`; null to fall back to the CLI. */
async function forward(base: string, p: RouteParams): Promise<unknown | null> {
  let health: { live?: unknown }
  try {
    health = await (await fetch(`${base}/health`, { signal: AbortSignal.timeout(2000) })).json()
  } catch {
    return null
  }
  if ((health.live != null) !== Boolean(p.live)) return null
  const point = (s: string) => s.split(',').map(Number)
  const request = {
    schema: 1, mode: p.mode, locations: [point(p.from), point(p.to)], steps: true, lanes: true,
    connected: p.connected, ...(p.radius_m ? { radius_m: p.radius_m } : {}),
  }
  let res: Response
  try {
    res = await fetch(`${base}/route`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(request),
      signal: AbortSignal.timeout(30000),
    })
  } catch {
    return null
  }
  const body = await res.json().catch(() => null)
  if (!res.ok) throw new RouteError(body?.error?.message ?? `backend answered ${res.status}`)
  return body
}

export async function route(p: RouteParams) {
  const graphs = await graphFiles()
  const file = graphs.get(p.graph)
  if (!file) throw new RouteError(`unknown graph ${JSON.stringify(p.graph)}`)
  if (!MODES.has(p.mode) || !COORD.test(p.from) || !COORD.test(p.to)) throw new RouteError('bad mode or coordinates')
  if (p.depart && !INSTANT.test(p.depart)) throw new RouteError('bad departure instant')
  const backend = BACKENDS.get(p.graph)
  if (backend && !p.at && !p.depart) {
    const answer = await forward(backend, p)
    if (answer) return answer
  }
  const args = ['route', file, '--mode', p.mode, '--from', p.from, '--to', p.to, '--steps', '--lanes']
  if (p.radius_m) args.push('--radius-m', String(Math.max(1, Math.round(p.radius_m))))
  if (p.connected) args.push('--connected')
  if (p.depart) args.push('--depart-at', p.depart, '--typical', TYPICAL)
  if (p.live) args.push(...liveFlags(p.graph, p.depart ? null : p.at))
  return run(args)
}

export async function live(graph: string, at?: string | null) {
  const file = (await graphFiles()).get(graph)
  if (!file) throw new RouteError(`unknown graph ${JSON.stringify(graph)}`)
  return run(['live', 'show', file, ...liveFlags(graph, at)])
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

// The OpenAPI document of `rustroute serve`, with the servers to try requests against. Taken
// from the first running server in RUSTROUTE_SERVE, so it matches that build; otherwise
// generated by the binary (`rustroute openapi`) and pointed at serve's default address.
export async function openapi() {
  const backends = [...BACKENDS].map(([name, url]) => ({ url: url.replace(/\/$/, ''), description: `rustroute serve (${name})` }))
  const servers = backends.length ? backends : [{ url: 'http://127.0.0.1:8091', description: 'rustroute serve (default address)' }]
  for (const { url } of backends) {
    try {
      const res = await fetch(`${url}/openapi.json`, { signal: AbortSignal.timeout(2000) })
      if (res.ok) return { spec: { ...(await res.json()), servers }, source: url }
    } catch {
      // Not running: try the next one, then the binary.
    }
  }
  const spec = (await run(['openapi'])) as Record<string, unknown>
  return { spec: { ...spec, servers }, source: 'rustroute openapi' }
}

