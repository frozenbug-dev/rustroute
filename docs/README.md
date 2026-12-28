# rustroute documentation

The [documentation site](https://frozenbug-dev.github.io/rustroute/) uses Fumapress on Fumadocs. With Node.js 24 or newer and Rust installed, run these commands from the repository root.

```sh
cd docs
npm ci
npm run dev
```

You can browse [the guides](http://localhost:4321/) and [the HTTP API Reference](http://localhost:4321/http) without a running router. To send a request from the [route playground](http://localhost:4321/http/routing/route), start `mise run serve:romania` from the repository root in another terminal.

## Writing for the site

Edit pages in [content/](content/) and navigation in [content/meta.json](content/meta.json). The site follows [Diátaxis](https://diataxis.fr/) for developers familiar with JSON, HTTP, GeoJSON and command-line tools.

| Section | Editorial focus |
| --- | --- |
| Get started | One reproducible route from download to response, with numbered steps only where order matters |
| Concepts | The routing decision and its consequences, illustrated with a concrete constraint |
| How-to guides | A runnable request, an observable result and a diagnostic for an unexpected result |
| Reference | Field names, units, defaults, limits and recovery actions, with full schemas on the generated operation pages |

Lead with behaviour and combine related facts around a condition or consequence. Cut repeated introductions, analogies and step-by-step narration from explanations. Use British spelling in prose while preserving exact API identifiers such as `maneuver`. Link to the page that owns each rule and keep benchmark histories and regression details in the engineering notes alongside this README.

## Diagrams

For relationships such as [turn history across a via point](content/concepts.mdx), import `{ Mermaid }` from `../src/mermaid` in an MDX page and write a fenced `mermaid` block with `accTitle` and `accDescr`. [Pele](https://pele.run/) renders the diagram to inline SVG during the build. Include the conclusion in the surrounding prose for search and accessibility. Prefer tables for field comparisons and map images for street geometry.

## HTTP API Reference

The dev and build commands run [generate.mjs](generate.mjs) to write the output of `rustroute openapi` to `public/openapi.json`. The [Fumapress OpenAPI plugin](https://press.fumadocs.dev/docs/plugins/api-docs) generates one searchable page per operation at `/http/{tag}/{operationId}`. The playground uses `http://127.0.0.1:8091` when the specification omits `servers`, leaving the downloadable JSON unchanged.

Edit schemas and examples in [the Rust API](../crates/rustroute-cli/src/serve/api.rs). Link new operations from [the overview](content/http/index.mdx) and add new tag groups to [the sidebar](content/http/meta.json). Restart the dev server after changing the API or sidebar.

## Verify changes

Replay changed requests against the corresponding graph and check diagrams at mobile width in both themes. The build checks local links, anchors, diagram markup and the playground on each operation page.

```sh
npm run check
npm run build
npm start
```

## Publish to GitHub Pages

Set the repository's Pages source to **GitHub Actions**. The [Documentation workflow](../.github/workflows/docs.yml) builds pull requests and publishes `dist/public/` from `main`. To test the project path locally, run `DOCS_BASE_URL=https://frozenbug-dev.github.io/rustroute npm run build` from this directory. Leave the variable unset for development at the site root.
