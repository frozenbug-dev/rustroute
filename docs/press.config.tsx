import { readFileSync } from 'node:fs'
import { defineDocs } from 'fumadocs-mdx/macro'
import openapiPlugin from 'fumadocs-openapi/press'
import { createOpenAPI } from 'fumadocs-openapi/server'
import { createPress } from 'fumapress'
import { metaSchema, pageSchema } from 'fumapress/schema'

const docs = defineDocs({
  dir: 'content',
  docs: { schema: pageSchema },
  meta: { schema: metaSchema },
})

// Point the playground at the local router without changing the downloadable spec.
const spec = JSON.parse(readFileSync('public/openapi.json', 'utf8'))
spec.servers ??= [{ url: 'http://127.0.0.1:8091', description: 'Local rustroute server' }]
const openapi = createOpenAPI({ input: { rustroute: spec } })

export default createPress({
  docs: docs.toFumadocsSource(),
  openapi: await openapi.staticSource({ baseDir: 'http', groupBy: 'tag' }),
})
  .plugins(openapiPlugin({ server: openapi }), {
    name: 'operation-description',
    transformPage(_, { page }) {
      // The operation body already renders the Markdown description.
      if (page?.type === 'openapi') return { description: undefined }
    },
  })
  .config({
    site: { name: 'Reroute Engine', baseUrl: process.env.DOCS_BASE_URL },
  })
