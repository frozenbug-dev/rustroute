import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  // MapLibre 6 loads its worker from a sibling file that dependency pre-bundling does not copy.
  optimizeDeps: { exclude: ['maplibre-gl'] },
  plugins: [tanstackStart(), viteReact()],
})
