# rustroute documentation

The [documentation site](https://frozenbug-dev.github.io/rustroute/) uses Fumapress on Fumadocs. With Node.js 24 or newer and Rust installed, run these commands from the repository root.

```sh
cd docs
npm ci
npm run dev
```

Open [the guides](http://localhost:4321/) or [the Scalar API reference](http://localhost:4321/reference.html). Both work without a running router. To try the example requests against Romania, run `mise run serve:romania` from the repository root. Scalar sends requests to `http://127.0.0.1:8091`.

## Edit and verify

Edit the introduction in [content/index.mdx](content/index.mdx), the sidebar in [meta.json](meta.json), and the guides in the [project README](../README.md) and this directory's Markdown files. The dev and build commands run [generate.mjs](generate.mjs) to turn those sources into pages and run `rustroute openapi` to generate the reference. Restart the dev command after editing the sources or changing the API.

```sh
npm run check
npm run build
npm start
```

## Publish to GitHub Pages

Set the repository's Pages source to **GitHub Actions**. The [Documentation workflow](../.github/workflows/docs.yml) builds pull requests and publishes `dist/public/` from `main`. To test the project path locally, run `DOCS_BASE_URL=https://frozenbug-dev.github.io/rustroute npm run build` from this directory. Leave the variable unset for development at the site root.
