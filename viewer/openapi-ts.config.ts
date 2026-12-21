// The geocoder's SDK, generated from its OpenAPI document with `npm run gen:search` and
// committed, so builds need no network. Its base URL is set at runtime from RUSTROUTE_SEARCH
// (see lib/geocode.ts); the document's own server entry is a localhost default.
import { defineConfig } from '@hey-api/openapi-ts'

export default defineConfig({
  input: 'https://search.frozenbug.dev/openapi.json',
  output: { path: 'src/client/search' },
  plugins: ['@hey-api/client-fetch', '@hey-api/typescript', '@hey-api/sdk', '@tanstack/react-query'],
})
