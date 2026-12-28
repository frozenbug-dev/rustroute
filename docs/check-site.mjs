import { strict as assert } from 'node:assert'
import { existsSync, globSync, readFileSync, statSync } from 'node:fs'

const root = 'dist/public'
const base = new URL(process.env.DOCS_BASE_URL ?? 'http://localhost').pathname.replace(/\/?$/, '/')

function checkPage(slug) {
  const file = slug ? `${slug}/index.html` : 'index.html'
  const html = readFileSync(`${root}/${file}`, 'utf8')
  for (const [, href] of html.matchAll(/(?:href|src)="([/#][^"]*)"/g)) {
    const [path, anchor] = href.split('#')
    assert(!path || path.startsWith(base), `${file}: outside base path: ${href}`)
    let target = `${root}/${path ? path.slice(base.length) : file}`
    assert(existsSync(target), `${file}: missing ${href}`)
    if (statSync(target).isDirectory()) target += '/index.html'
    if (anchor) {
      assert(readFileSync(target, 'utf8').includes(`id="${anchor}"`), `${file}: missing ${href}`)
    }
  }
  return html
}

for (const path of globSync('**/*.md{,x}', { cwd: 'content' })) {
  const slug = path.replace(/\.mdx?$/, '').replace(/(^|\/)index$/, '')
  const html = checkPage(slug)
  assert(html.includes(`href="${base}http"`), `Missing HTTP API Reference link on ${path}`)

  // Check the static HTML, where diagrams must work without client-side rendering.
  const source = readFileSync(`content/${path}`, 'utf8')
  const diagrams = html.match(/<svg [^>]*class="pele [^"]*".*?<\/svg>/gs) ?? []
  assert.equal(diagrams.length, source.match(/^```mermaid$/gm)?.length ?? 0, `Diagram count on ${path}`)
  for (const diagram of diagrams) {
    assert.match(diagram, /<title[^>]*>[^<]+<\/title>/, `Missing accTitle on ${path}`)
    assert.match(diagram, /<desc[^>]*>[^<]+<\/desc>/, `Missing accDescr on ${path}`)
  }
}

const spec = JSON.parse(readFileSync(`${root}/openapi.json`, 'utf8'))
assert(spec.paths['/route'].post, 'Missing route endpoint in OpenAPI document')
// Check the overview table independently of links in the generated sidebar.
const overview = readFileSync(`${root}/http/index.html`, 'utf8').match(/<article\b.*?<\/article>/s)?.[0]
assert(overview, 'Missing HTTP API Reference overview')
assert(overview.includes(`href="${base}openapi.json"`), 'Missing OpenAPI download')
for (const methods of Object.values(spec.paths)) {
  for (const operation of Object.values(methods)) {
    if (!operation.operationId) continue
    const slug = `http/${operation.tags[0]}/${operation.operationId}`
    assert(overview.includes(`href="${base}${slug}"`), `Missing link to ${slug}`)
    const html = checkPage(slug)
    assert(html.includes('Try in Playground'), `Missing playground on ${slug}`)
  }
}
