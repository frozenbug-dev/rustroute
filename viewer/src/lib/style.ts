import type { StyleSpecification } from 'maplibre-gl'

// Local bases use their Martin name. Remote bases point to a complete style URL.
export const BASES: Record<string, string> = {
  archives: 'archives',
  rustile: 'rustile', // positron plus rustile's z15 street detail, built below
  'reroute-light': 'reroute-light',
  'reroute-dark': 'reroute-dark',
  positron: 'https://tiles.openfreemap.org/styles/positron',
  liberty: 'https://tiles.openfreemap.org/styles/liberty',
}

type Layer = StyleSpecification['layers'][number] & { layout?: Record<string, unknown>; paint?: Record<string, unknown> }

// Prefix image names so rustile's sprite can sit beside the base style's sprite.
function prefixImages(value: unknown, names: Set<string>): unknown {
  if (typeof value === 'string') return names.has(value) ? `rustile:${value}` : value
  return Array.isArray(value) ? value.map((v) => prefixImages(v, names)) : value
}

async function martinStyle(martin: string, name: string): Promise<StyleSpecification> {
  const response = await fetch(`${martin}/style/${name}`)
  if (!response.ok) throw new Error(`Martin answered ${response.status}`)
  return response.json()
}

/** Positron with rustile's street layers (from the reroute-styles Martin) under its labels. */
async function rustileStyle(martin: string): Promise<StyleSpecification> {
  const [base, streets] = await Promise.all([
    fetch(BASES.positron).then((r) => r.json() as Promise<StyleSpecification>),
    martinStyle(martin, 'streets'),
  ])
  const catalog = await fetch(`${martin}/catalog`).then((r) => r.json())
  const names = new Set<string>(Object.values(catalog.sprites ?? {}).flatMap((s) => (s as { images: string[] }).images))
  const layers = (streets.layers as Layer[])
    .filter((l) => l.type !== 'background' && !l.id.startsWith('label-'))
    .map((l) => {
      const out = { ...l, id: `rustile-${l.id}`, source: 'rustile-streets' } as Layer
      if (l.layout?.['icon-image']) out.layout = { ...l.layout, 'icon-image': prefixImages(l.layout['icon-image'], names) }
      if (l.paint?.['fill-pattern']) out.paint = { ...l.paint, 'fill-pattern': prefixImages(l.paint['fill-pattern'], names) }
      return out
    })
  const firstSymbol = base.layers.findIndex((l) => l.type === 'symbol')
  base.layers.splice(firstSymbol < 0 ? base.layers.length : firstSymbol, 0, ...(layers as StyleSpecification['layers']))
  base.sources['rustile-streets'] = streets.sources.streets
  base.sprite = [
    { id: 'default', url: base.sprite as string },
    { id: 'rustile', url: streets.sprite as string },
  ]
  return base
}

export async function loadStyle(name: string, martin: string): Promise<{ style: string | StyleSpecification; warning?: string }> {
  if (BASES[name] !== name) return { style: BASES[name] ?? name }
  try {
    return { style: await (name === 'rustile' ? rustileStyle(martin) : martinStyle(martin, name)) }
  } catch (err) {
    // A failed local request must not send the map position to a hosted tile service.
    const style: StyleSpecification = { version: 8, sources: {}, layers: [] }
    return { style: name === 'rustile' ? BASES.positron : style, warning: `${name} base: ${(err as Error).message}. Build and serve the street tiles from the reroute-styles repository.` }
  }
}
