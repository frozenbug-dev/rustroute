import type { Map, StyleSpecification } from 'maplibre-gl'

export interface Archive {
  id: string
  base: boolean
  indoor: boolean
  streets: boolean
  buildings3d: boolean
  metadata: { center?: [number, number, number] }
}
export function discover(server: string): Promise<Archive[]>
export function render(archives: Archive[], params: URLSearchParams, server: string, buildings: boolean): {
  style: StyleSpecification
  selected: { base: Archive; streets?: Archive; indoor?: Archive }
  floors?: string
}
export function floorPicker(map: Map, source: string, box: HTMLElement): () => void
