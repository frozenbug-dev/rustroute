import { execFileSync } from 'node:child_process'
import { copyFileSync, writeFileSync } from 'node:fs'

const spec = execFileSync('cargo', ['run', '--quiet', '--locked', '--bin', 'rustroute', '--', 'openapi'])
writeFileSync('public/openapi.json', spec)
copyFileSync('node_modules/@scalar/api-reference/dist/browser/standalone.js', 'public/scalar.js')
