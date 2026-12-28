// These static files need a full navigation outside the Fumapress router.
export function ApiLinks() {
  const base = import.meta.env.BASE_URL
  return (
    <p>
      <a href={base + 'reference.html'}>Open the HTTP API Reference</a>
      {' · '}
      <a href={base + 'openapi.json'} download>Download OpenAPI JSON</a>
    </p>
  )
}
