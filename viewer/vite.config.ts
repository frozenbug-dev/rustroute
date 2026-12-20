import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig(({ command }) => ({
  // MapLibre 6 loads its worker from a sibling file that dependency pre-bundling does not copy.
  optimizeDeps: { exclude: ['maplibre-gl'] },
  // The production server bundles its dependencies, so it runs from dist/ alone (see Dockerfile).
  ssr: command === 'build' ? { noExternal: true } : undefined,
  plugins: [tanstackStart(), viteReact()],
}))
