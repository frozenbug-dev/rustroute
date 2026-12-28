import tailwind from '@tailwindcss/vite'
import { remarkMdxMermaid } from 'fumadocs-core/mdx-plugins'
import { fumadocsMdx } from 'fumadocs-mdx/vite'
import press from 'fumapress/vite'
import { defineConfig } from 'vite'

const siteUrl = process.env.DOCS_BASE_URL
const basePath = siteUrl ? new URL(siteUrl).pathname.replace(/\/?$/, '/') : '/'

export default defineConfig({
  plugins: [
    press({ basePath }),
    fumadocsMdx({ globalOptions: { mdxOptions: { remarkPlugins: [remarkMdxMermaid] } } }),
    tailwind(),
  ],
})
