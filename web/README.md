# NetWeevil browser app

A static site that runs the NetWeevil engine in the page as a WebAssembly
module. It is separate from `frontend/`, the console of a running server.

```bash
scripts/build_web.sh --engine   # builds public/engine/netweevil.wasm (from the repository root)
scripts/build_web.sh --engine --wasm64   # also the optional 64-bit engine, public/engine/netweevil64.wasm
pnpm install
pnpm dev                        # http://localhost:5183/
pnpm typecheck
pnpm test                       # unit tests
pnpm e2e --project=chromium     # browser tests with the sample extract (also: firefox, webkit)
xvfb-run -a pnpm e2e            # all three, on a machine without a display (Firefox needs one for WebGL)
pnpm build                      # static site in dist/
```

- `src/engine`: the worker pool, the WASI layer over browser storage, and
  the memory budget. `simulation.ts` advances a simulation in slices, so
  that a worker can take commands while one runs.
- `src/state`: the store, engine calls, running analyses, shared links.
- `src/tools`: the analyses and their forms. `registry.ts` is a copy of the
  console's tool registry; `catalog.ts` selects from it and adds the tools
  only this app has.
- `src/editors`: the forms of request documents. A form is described by a
  list of field specifications (`schema.ts`, `specs/`) over the JSON
  document; `defs.ts` names the documents that have one. The console
  (`frontend/`) uses a copy of this directory and of `src/state/mapEdit.ts`:
  after a change here, run `scripts/sync_editors.sh`.
  `tests/editors-drift.test.ts` fails when the copies differ.
- `src/panels`: panels that are not a request form: traffic sets, indoor
  sites, demand, storage, cell layers and the GTFS editor. The cell layers
  and the GTFS editor do less than the console's panels (no surge view,
  no express variants of existing routes).
- `src/ui`, `src/map`: the interface and the map.
- `src/styles/tokens.css`: every colour, size, radius and duration.
- `public/sample`: the sample extract and its attribution.
- `e2e/fixtures`: the GeoPackage files of the tests (a network with its
  mapping, and points with districts), the script that writes them, and an
  indoor site. The Overture test reads the file named in
  `NETWEEVIL_OVERTURE_FILE` and is skipped without it.

- `e2e/memory64.spec.ts`: the 64-bit engine. Its tests are skipped without
  the module, and `NETWEEVIL_E2E_LARGE=1` adds the one that goes past 4 GB
  (about 10 GB of free memory). `NETWEEVIL_E2E_MEMORY_GB=8` runs the whole
  suite with that limit, and so on the 64-bit engine.
- `bench/memory64.mjs`: compares the speed of the two engine modules.

The engine build needs the WASI SDK (`WASI_SDK_PATH`), because SQLite is
compiled from C for the module.

Hosting, memory limits, measurements and what the browser build leaves out
are in `docs/guides/browser-app.md`.
