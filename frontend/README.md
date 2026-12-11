# NetWeevil web console

This folder contains the source of the NetWeevil web console. The console is a
React map application for the NetWeevil HTTP API. The `netweevil` executable
embeds the built console and serves it at `/`.

The user guide is on the documentation site:
[Web console](https://elqniemi.github.io/netweevil/tools/web-console/)
([source](../docs/tools/web-console.md)).

The console uses Vite, React 19, TanStack Query, MapLibre GL and deck.gl.

## Requirements

- Node.js 22
- pnpm

## Build

1. Install the dependencies:

   ```bash
   pnpm install
   ```

2. Build the static bundle. This writes `frontend/dist/`.

   ```bash
   pnpm build
   ```

3. Build the executable from the repository root. The build embeds
   `frontend/dist` when it exists.

   ```bash
   cargo build --release -p netweevil-cli
   ```

The console and browser app share the navigation, analysis controls, result
summaries and operation browser in `frontend/src/workspace/`. Both read
`docs/api/openapi.yaml` at build time. Keep these paths in the checkout
when building either app.

## Develop

1. Start an API on `127.0.0.1:8080`, for example with
   `netweevil bootstrap --no-open`.
2. Start the development server:

   ```bash
   pnpm dev
   ```

3. Open `http://localhost:5173`. The development server sends `/v1` requests
   to `127.0.0.1:8080`.

Set `NETWEEVIL_API=http://host:port` to use a different API.

In development, `window.__netweevil` gives access to the store and the run
helpers from the browser console.

## Test

Run these checks before you commit a change:

```bash
pnpm typecheck
pnpm test
```

The tests are in `tests/*.test.mjs`. They use the Node.js test runner.

`tests/design-tokens.test.mjs` reads the colour tokens from `src/styles.css`
and fails when a text or control pair is below WCAG AA contrast, when the two
dark blocks differ, or when a map ramp is not ordered by lightness.

## Design system

All styles are in `src/styles.css`. The file has twelve numbered sections:
tokens, base, controls, app frame, tool panel, forms, results, over the map,
setup, tool-specific panels, form editors and widths. Add a rule to the
section it belongs to.

### Tokens

The tokens are custom properties on `:root`. Use a token for every colour,
font size, space, radius, shadow and duration. Do not write a literal value in
a rule or in a `style` attribute.

| Group | Tokens |
| --- | --- |
| Surfaces | `--bg`, `--surface`, `--surface-2`, `--surface-3`, `--scrim` |
| Text | `--text`, `--text-2`, `--text-3` |
| Lines | `--border`, `--border-strong`, `--border-control` |
| Accent | `--accent`, `--accent-hover`, `--accent-active`, `--accent-text`, `--accent-soft`, `--on-accent`, `--focus` |
| Status | `--err`, `--err-soft`, `--ok`, `--ok-soft`, `--warn`, `--warn-soft` |
| Tooltip | `--tooltip-bg`, `--tooltip-text`, `--tooltip-text-2` |
| Data | `--on-data`, `--sign-bg`, `--elevation-low`, `--elevation-high` (the same in both themes) |
| Type | `--font`, `--mono`, `--text-xs` (11 px), `--text-sm` (12), `--text-md` (13), `--text-lg` (15), `--text-xl` (18), `--leading`, `--weight-medium`, `--weight-strong` |
| Space | `--space-1` to `--space-8`: 2, 4, 6, 8, 12, 16, 24, 32 px |
| Size | `--control-h` (34 px), `--control-h-sm` (24), `--row-h` (26), `--header-h`, `--nav-height`, `--sidebar-w` |
| Radius | `--radius-sm`, `--radius`, `--radius-lg`, `--radius-pill` |
| Elevation | `--shadow-1` (things on the map), `--shadow-2` (menus and dialogs) |
| Motion | `--dur-fast` (120 ms), `--dur` (180 ms), `--ease` |
| Layers | `--z-map-ui`, `--z-header`, `--z-dialog`, `--z-menu` |

The fonts are the system fonts. The console is embedded in the executable and
must work without a network connection, so it does not load a web font. Use
`--mono` only for ids, coordinates, paths and code. All text uses tabular
numerals, so numbers line up in tables and do not shift when they change.

The dark theme sets the colour tokens again in two blocks:
`@media (prefers-color-scheme: dark)` with `:root:not([data-theme="light"])`,
and `:root[data-theme="dark"]`. The two blocks must have the same values. When
you add a colour token, add it to the light block and to both dark blocks.
`src/state/theme.ts` sets `data-theme` from the theme choice in the header.

`--text-3` is the weakest text colour that still has AA contrast. Do not use a
border colour for text. `--border-control` is for the edge of an input or a
checkbox, which needs 3:1 contrast.

### Colours on the map

Map colours follow the basemap, not the theme: a dark basemap needs lighter
hues and ramps that go from dark to bright. `src/geo/tone.ts` holds the tone.
Take every map colour from `src/geo/features.ts`:

- `ordinalColor(i)` and `PALETTE` for categories. The order is fixed and was
  checked for colour-vision deficiencies on both basemaps. Do not add a hue;
  when there are more than six categories, the colours repeat and the table or
  the labels must carry the identity.
- `ramp`, `heatRamp`, `greenRamp`, `greyRamp` for magnitude, and
  `divergingRamp` for a signed difference. They take a value from 0 to 1.
- `markerInk()`, `casingColor()` and `labelColors()` for text and outlines.

A component that draws these colours in the panel (a swatch, a legend) must
read `mapTone` from the store so that it renders again when the basemap changes.

### Panel

A tool panel is a column: `.tool-head` (title, one description), the form, the
**Request** group and the run bar. The run bar stays at the bottom of the
panel when the form scrolls. Keep it one row high: put anything that can grow
(an editor, a list) in the form, not in the bar. Use `.section-title` for a group heading and `<details>` for a group
of options that most runs do not change.

Lazy-load a panel that only one tool uses (`React.lazy` in `ToolPanel.tsx`), so
that it is not in the first download.

### Form

- `.picker-row` is a two-column grid. The first field takes the full row.
- `.field` is a label above a control: `<label class="field"><span>Label</span>
  <input /><small>Help</small></label>`. `.field-wide` takes the full row.
- `.field-check` is a checkbox with its label to the right. The box aligns
  with the first line of the label. Put several in a `.check-list`.
- `.segmented` is for two to four exclusive choices that fit in one row,
  `.chip` for a choice that can be on or off, and `Menu` (`src/ui/Menu.tsx`)
  for a list of actions or a longer exclusive choice.
- Buttons: one `.btn-primary` per panel, for the action that runs the tool.
  `.btn` for other actions, `.btn-ghost` for minor ones, `.icon-btn` with an
  `aria-label` and a `title` for an icon alone.
- `.hint-text` is for one sentence of help and `.error-text` for an error.

Every control has hover, focus-visible, pressed and disabled styles from the
base classes. Do not remove the focus ring. A transient element (menu,
popover, dialog) must close on Escape; use `useDismiss` from `Menu.tsx`.

### Form editors

A part of a request that is a document of its own (the cost model, a vehicle
routing problem, a scenario) is edited by a form that a list of field
specifications describes. A field of a tool gets one with
`type: "json", editor: "<id>"` in `src/tools/registry.ts`;
`src/ui/StructuredField.tsx` renders it with its **Form** and **JSON** views.

- `src/editors` and `src/state/mapEdit.ts` are copies. The source is
  `web/src/editors` and `web/src/state/mapEdit.ts` in the browser app. Change
  the files there and run `scripts/sync_editors.sh`
  (`scripts/sync_editors.sh --reverse` copies the other way).
  `tests/editors-drift.test.mjs` fails when the two differ.
- To add a field of the API to a form, add it to the specification of its
  document in `web/src/editors/specs/`. To add a document, add its
  specification and an entry in `defs.ts`.
- The copied code takes three things from this app: `Icon` from
  `src/ui/icons.tsx`, the map edit state in `src/state/mapEdit.ts`, which
  `MapView.tsx` draws and sends clicks to, and the classes of section 11 of
  `src/styles.css` (`.structured`, `.ed-*`, `.placing-banner`).
- `.ed-table` is a table of rows that are added, pasted, loaded or placed on
  the map. The settings of an open row (`.ed-detail`) are as wide as the
  box of the table, also when the table scrolls sideways.
- A form with tables can be widened over the map (`.structured-wide`). It
  steps aside while a table or an area takes map clicks; `PlacingBanner`
  says what a click does and ends it.

### Results and tables

The result header has the title, the Fit and Download actions and one line of
metadata. The tabs below it are Summary, Table and JSON.

- `.kv` is a list of name and value pairs. `.kv-figures` shows the main
  numbers of a result in a grid.
- `DataTable` in `DataTable.tsx` renders every table. It sorts, and above
  120 rows it renders only the rows in view. Numeric columns align right.
  Do not write a table by hand for result rows.
- While a request runs, the results show a `.progress` bar. Use the
  determinate form (a `width` in percent on `.progress-bar`, with
  `role="progressbar"` and `aria-valuenow` on `.progress`) when the job
  reports progress, and `.progress.is-indeterminate` when it does not.

### Empty state and errors

`.empty-state` is one plain sentence that says what to do next, for example
"Click the map to place a start and an end point. The result is shown here."
It has no picture and no heading.

An error says what happened and what to change. Show the message from the API
and, where the console knows the cause, the action that fixes it.

### Copy

- Use the name of the thing: "Run route", "Import network", "Download".
- Sentence case. No exclamation marks, no emoji, no marketing words.
- One short sentence for help text. Do not describe the implementation.
- Units go with the number: "136 ms", "251.6 KB", "10 km".
- A label does not end with a colon or a full stop.

### Icons

`src/ui/icons.tsx` has every icon as a 16 px stroke drawing that takes the
text colour. `IconName` lists the names. Add an icon there, not inline in a
component.

### Motion

Motion shows a change of state: a menu that opens, a bar that fills. Use
`--dur-fast` or `--dur`. All of it is off under `prefers-reduced-motion`.

### Measuring

In development, `window.__netweevilProfile` holds the number of React commits
and the render time since the page loaded (`commits`, `actualMs`, `maxMs`).
Read it before and after an interaction to check that a change does not make
the map or a table render more often.

Two rules keep the panels cheap:

- Do not subscribe a panel to `viewport` or `hoverInfo` unless it shows that
  value. They change on every map move and every pointer move. Read them with
  `getState()` inside an event handler instead.
- Subscribe to the smallest value that the component shows, for example
  `useStore((s) => s.viewport.bbox !== null)` for a button that only needs to
  know whether a view exists.
