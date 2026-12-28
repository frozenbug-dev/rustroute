import { execFileSync } from 'node:child_process'
import { copyFileSync, readFileSync, writeFileSync } from 'node:fs'

const spec = execFileSync('cargo', ['run', '--quiet', '--locked', '--bin', 'rustroute', '--', 'openapi'])
writeFileSync('public/openapi.json', spec)
copyFileSync('node_modules/@scalar/api-reference/dist/browser/standalone.js', 'public/scalar.js')

const base = new URL(process.env.DOCS_BASE_URL ?? 'http://localhost').pathname.replace(/\/?$/, '/')
const meta = readFileSync('meta.json', 'utf8').replace('(/reference.html)', `(${base}reference.html)`)
writeFileSync('content/meta.json', meta)

// Keep the checkout readable on GitHub and give each guide a searchable site URL.
const repo = 'https://github.com/frozenbug-dev/rustroute'
function page(slug, title, body) {
  const markdown = body
    .replaceAll('](screenshots/', '](../screenshots/')
    .replace(/\]\((?:docs\/)?([\w-]+)\.md(?=[)#])/g, '](/$1')
    .replaceAll('](../README.md#quick-start-with-docker)', '](/quick-start)')
    .replaceAll('](../README.md#route-fields)', '](/reference#route-fields)')
    .replaceAll('](../viewer/)', `](${repo}/tree/main/viewer)`)
    .replaceAll('](viewer/)', `](${repo}/tree/main/viewer)`)
    .replace(/\]\((?:\.\.\/)?(examples|schemas|crates|bench)\//g, `](${repo}/blob/main/$1/`)
  const extension = slug === 'http' ? 'mdx' : 'md'
  writeFileSync(`content/${slug}.${extension}`, `---\ntitle: ${title}\n---\n\n${markdown.trim()}\n`)
}

for (const slug of ['directions', 'lanes', 'live', 'maps', 'optimizer', 'policies', 'prediction', 'scale', 'serve', 'trips']) {
  const [heading, ...lines] = readFileSync(`${slug}.md`, 'utf8').split('\n')
  page(slug, heading.slice(2), lines.join('\n'))
}

const readme = readFileSync('../README.md', 'utf8')
  .replaceAll('](AGENTS.md)', `](${repo}/blob/main/AGENTS.md)`)
  .replaceAll('](#the-viewer-image)', '](/viewer#the-viewer-image)')
  .replaceAll('](#docker-compose)', '](/quick-start#docker-compose)')
const sections = [
  ['quick-start', 'Quick start with Docker'],
  ['http', 'Using the HTTP API'],
  ['cli', 'Command line'],
  ['viewer', 'See routes on a map'],
  ['reference', 'Reference'],
  ['development', 'Development'],
]
for (const [index, [slug, title]] of sections.entries()) {
  const heading = `\n## ${title}\n`
  if (!readme.includes(heading)) throw new Error(`Missing README section: ${title}`)
  const start = readme.indexOf(heading) + heading.length
  const next = sections[index + 1]
  let body = readme.slice(start, next && readme.indexOf(`\n## ${next[1]}\n`))
  for (const [id, name] of sections) {
    body = body.replaceAll(`](#${name.toLowerCase().replaceAll(' ', '-')})`, `](/${id})`)
  }
  if (slug === 'http') {
    body = `import { ApiLinks } from '../src/api-links'

<ApiLinks />

To send test requests, start [a local server](/quick-start) on port 8091. Scalar's route example uses Romania. The walking example below uses Monaco.

${body.replace(/<(http:[^>]+)>/g, '[$1]($1)')}`
  }
  page(slug, title, body.replace(/^### /gm, '## '))
}
