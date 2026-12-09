# NetWeevil browser app

A static site that runs the NetWeevil engine in the page as a WebAssembly
module. It is separate from `frontend/`, the console of a running server.

```bash
scripts/build_web.sh --engine   # builds public/engine/netweevil.wasm (from the repository root)
pnpm install
pnpm dev                        # http://localhost:5183/
pnpm typecheck
pnpm test                       # unit tests
pnpm e2e --project=chromium     # browser tests with the sample extract (also: firefox, webkit)
pnpm build                      # static site in dist/
```

- `src/engine`: the worker pool, the WASI layer over browser storage, and
  the memory budget.
- `src/state`: the store, engine calls, running analyses, shared links.
- `src/tools`: the analyses and their forms. `registry.ts` is a copy of the
  console's tool registry; `catalog.ts` selects from it and adds the tools
  only this app has.
- `src/ui`, `src/map`: the interface and the map.
- `src/styles/tokens.css`: every colour, size, radius and duration.
- `public/sample`: the sample extract and its attribution.
- `e2e/fixtures`: the GeoPackage network of the import test, its mapping
  and the script that writes it.

The engine build needs the WASI SDK (`WASI_SDK_PATH`), because SQLite is
compiled from C for the module.

Hosting, memory limits, measurements and what the browser build leaves out
are in `docs/guides/browser-app.md`.
