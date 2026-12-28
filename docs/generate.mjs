import { execFileSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'

const spec = execFileSync('cargo', ['run', '--quiet', '--locked', '--bin', 'rustroute', '--', 'openapi'])
writeFileSync('public/openapi.json', spec)
