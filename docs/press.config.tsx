import { defineDocs } from 'fumadocs-mdx/macro'
import { createPress } from 'fumapress'
import { metaSchema, pageSchema } from 'fumapress/schema'

// External sidebar links bypass the router, so include the deployment path here.
const base = new URL(process.env.DOCS_BASE_URL ?? 'http://localhost').pathname.replace(/\/?$/, '/')
const sidebar = metaSchema.transform(meta => ({
  ...meta,
  pages: meta.pages?.map(page => page.replace('(/reference.html)', `(${base}reference.html)`)),
}))

const docs = defineDocs({
  dir: 'content',
  docs: { schema: pageSchema },
  meta: { schema: sidebar },
})

export default createPress(docs.toFumadocsSource()).config({
  site: { name: 'rustroute', baseUrl: process.env.DOCS_BASE_URL },
})
