# rustroute documentation

The [documentation site](https://frozenbug-dev.github.io/rustroute/) uses Fumapress on Fumadocs. With Node.js 24 or newer and Rust installed, run these commands from the repository root.

```sh
cd docs
npm ci
npm run dev
```

Open [the guides](http://localhost:4321/) or [the Scalar API reference](http://localhost:4321/reference.html). Both work without a running router. To try the example requests against Romania, run `mise run serve:romania` from the repository root. Scalar sends requests to `http://127.0.0.1:8091`.

## Edit and verify

Edit the site pages in [content/](content/) and the sidebar in [content/meta.json](content/meta.json). Follow [Diátaxis](https://diataxis.fr/) when choosing a section. Tutorials guide a first experience, how-to guides solve a specific task, reference pages define the interface and explanations describe why the router behaves as it does. Keep benchmark histories and regression details in the engineering notes alongside this README.

The dev and build commands run [generate.mjs](generate.mjs) to generate Scalar's reference with `rustroute openapi`. Restart the dev server after changing the sidebar or the API. Page edits reload automatically.

```sh
npm run check
npm run build
npm start
```

## Publish to GitHub Pages

Set the repository's Pages source to **GitHub Actions**. The [Documentation workflow](../.github/workflows/docs.yml) builds pull requests and publishes `dist/public/` from `main`. To test the project path locally, run `DOCS_BASE_URL=https://frozenbug-dev.github.io/rustroute npm run build` from this directory. Leave the variable unset for development at the site root.
