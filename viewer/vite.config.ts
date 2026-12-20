import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import { nitro } from 'nitro/vite'
import { defineConfig } from 'vite'

export default defineConfig({
  // MapLibre 6 loads its worker from a sibling file that dependency pre-bundling does not copy.
  optimizeDeps: { exclude: ['maplibre-gl'] },
  // Nitro builds the production server into .output/, with its dependencies, so it runs on Node
  // without node_modules (`npm start`, see Dockerfile).
  plugins: [tanstackStart(), nitro(), viteReact()],
})
