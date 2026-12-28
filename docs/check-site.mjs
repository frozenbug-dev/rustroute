import { existsSync, readFileSync, statSync } from 'node:fs'
import { strict as assert } from 'node:assert'

const root = 'dist/public'
const base = new URL(process.env.DOCS_BASE_URL ?? 'http://localhost').pathname.replace(/\/?$/, '/')
const { pages } = JSON.parse(readFileSync('content/meta.json', 'utf8'))
for (const slug of pages.filter(page => /^[a-z-]+$/.test(page))) {
  const file = slug === 'index' ? 'index.html' : `${slug}/index.html`
  const html = readFileSync(`${root}/${file}`, 'utf8')
  assert(html.includes(`href="${base}reference.html"`), `Missing Scalar link on ${slug}`)
  for (const [, href] of html.matchAll(/(?:href|src)="([/#][^"]*)"/g)) {
    const [path, anchor] = href.split('#')
    assert(!path || path.startsWith(base), `${slug}: outside base path: ${href}`)
    let target = `${root}/${path ? path.slice(base.length) : file}`
    assert(existsSync(target), `${slug}: missing ${href}`)
    if (statSync(target).isDirectory()) target += '/index.html'
    if (anchor) {
      assert(readFileSync(target, 'utf8').includes(`id="${anchor}"`), `${slug}: missing ${href}`)
    }
  }
}

assert(existsSync(`${root}/scalar.js`))
const spec = JSON.parse(readFileSync(`${root}/openapi.json`, 'utf8'))
assert(spec.paths['/route'].post, 'Missing route endpoint in Scalar reference')
