# CLI reference

This page contains the `--help` output of each `netweevil` command.

!!! note "Generated page"
    Do not edit this page. The script `scripts/gen_cli_reference.sh` writes
    it from the built binary. To regenerate the page, run the script from the
    repository root:

    ```bash
    scripts/gen_cli_reference.sh
    ```

## `netweevil` { #netweevil }

```text
Analyze OSM road networks, GTFS transit and traffic on your computer

Usage: netweevil [OPTIONS] <COMMAND>

Commands:
  dataset     Import, update, audit and list road network datasets
  transit     Import GTFS feeds and prepare them for transit routing
  traffic     Import historical speeds and route with traffic
  indoor      Import, list, show and remove indoor sites
  h3          Build and convert H3 cell layers: population, POIs, network density
  demand      Build demand, candidate-site and environment layers from OSM, Overture and custom data
  profile     Validate routing profiles and compile them for a dataset
  analyze     Run routing analyses and save each result as a run
  scenario    Store, check, share and convert scenarios, parts and plans
  plan        Compare the scenarios of a plan over its analyses
  edits       Change the street network, with undo, history and change files
  experiment  Run reproducible study files
  simulate    Validate and run agent-based traffic simulations
  report      Render reports from run manifests
  cache       List and prune compiled profiles and bundle files
  bench       Measure routing speed and quality
  api         Run the HTTP API server
  mcp         Run the Model Context Protocol (MCP) server for AI agents
  bootstrap   Start the API and web console in setup mode for a new workspace
  help        Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
  -V, --version              Print version

With `--output json`, a command prints one JSON document on stdout when it ends: `ok`, `command`, `messages`, the `files` that it wrote, the `result` when that is a JSON file of at most 1 MB, and `error` with `causes` on failure. Log lines go to stderr. Exit codes: 0 success, 1 failure, 2 wrong arguments.
```

### `netweevil dataset` { #netweevil-dataset }

```text
Import, update, audit and list road network datasets

Usage: netweevil dataset [OPTIONS] <COMMAND>

Commands:
  import   Import a road network from OSM, Overture or GeoPackage sources
  fetch    Download an OSM extract from Geofabrik or a URL, and optionally import it
  update   Apply OSM change files or a newer extract to an imported OSM dataset
  compact  Rebuild an imported OSM dataset with shape nodes removed within a tolerance, or with every source node restored
  audit    Compare a GeoPackage dataset with its source files
  list     List the imported datasets
  states   List the states that a dataset had before edits were applied to it
  restore  Make an earlier state of a dataset the present one
  help     Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil dataset import` { #netweevil-dataset-import }

```text
Import a road network from OSM, Overture or GeoPackage sources

Usage: netweevil dataset import [OPTIONS] --name <NAME> <SOURCES>...

Arguments:
  <SOURCES>...
          OSM `.osm.pbf` extracts, an Overture transportation GeoParquet file, a directory of Overture parquet files, or GeoPackages. Several OSM extracts become one dataset

Options:
      --name <NAME>
          Id of the new dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --format <FORMAT>
          Source format; detected from the path when omitted
          
          [possible values: osm-pbf, overture, gpkg]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --mapping <MAPPING>
          GeoPackage field/semantic mapping (YAML or JSON)

      --admin-boundaries <ADMIN_BOUNDARIES>
          Country (admin_level 2) and state (admin_level 4) boundaries as GeoJSON or OSM PBF, used instead of the boundary relations in an OSM extract (for extracts that cut them)

      --dem <DEM>
          DEM (ESRI ASCII grid `.asc` or GeoTIFF) sampled for node heights and edge grades of OSM and Overture sources

      --dem-crs <DEM_CRS>
          DEM CRS as `EPSG:<code>` or a `+proj=` definition; GeoTIFFs normally carry their own, ASCII grids default to longitude/latitude

      --dem-vertical-datum <DEM_VERTICAL_DATUM>
          Vertical datum label recorded with DEM heights (for example `HKPD`)

      --compact[=<MODE>]
          Make the dataset smaller in memory and on disk. `--compact` removes the shape nodes whose removal moves the geometry by at most `--tolerance-m`. `--compact=junction` removes every node that is not a junction: an edge then runs from junction to junction and keeps its shape as a polyline within `--tolerance-m`. Junctions, turn restrictions and edge lengths are kept in both modes

          Possible values:
          - tolerance: Remove shape nodes within the tolerance; edges are straight
          - junction:  Keep only junctions as nodes; edges keep a polyline within the tolerance

      --tolerance-m <TOLERANCE_M>
          Largest distance in metres that `--compact` may move the geometry between two kept nodes
          
          [default: 1]

      --skip-memory-check
          Import an OSM extract even when it is estimated to need more memory than this machine has. Without this flag such an import stops before it starts and reports both numbers

      --road-classes <CLASSES>
          Keep only these road classes of an OSM extract, separated by commas: `motorway`, `trunk`, `primary`, `secondary`, `tertiary`, `residential`, `service`, `track`, `path`, `ferry`. A class includes its link roads. Without this flag the import keeps every class
          
          [possible values: motorway, trunk, primary, secondary, tertiary, residential, service, track, path, ferry]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil dataset fetch` { #netweevil-dataset-fetch }

```text
Download an OSM extract from Geofabrik or a URL, and optionally import it

Usage: netweevil dataset fetch [OPTIONS] <REGION|--url <URL>|--list [<FILTER>]>

Arguments:
  [REGION]  Geofabrik region: a path such as `europe/netherlands` or `europe/germany/berlin`, or a region id or name such as `netherlands` looked up in the Geofabrik index

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --url <URL>            Direct `.osm.pbf` URL to download instead of a Geofabrik region
      --list [<FILTER>]      Print the Geofabrik region ids (id, name, parent), optionally filtered by a substring of the id or name
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --out <OUT>            Directory for the downloaded file [default: datasets]
      --import               Import the downloaded file as a dataset
      --name <NAME>          Id of the imported dataset; derived from the region or file name when omitted
      --force                Download again even when the local file is current
  -h, --help                 Print help
```

#### `netweevil dataset update` { #netweevil-dataset-update }

```text
Apply OSM change files or a newer extract to an imported OSM dataset.

The update reuses the CCH elimination order of the dataset.

Usage: netweevil dataset update [OPTIONS] --dataset <DATASET> <--diff <DIFF>...|--source <SOURCE>>

Options:
      --dataset <DATASET>
          Id of an imported OSM dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --diff <DIFF>...
          osmChange file (`.osc` or `.osc.gz`); repeat to apply several in order

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --source <SOURCE>
          A newer `.osm.pbf` extract of the same area, used instead of change files

      --reorder <REORDER>
          `auto` patches the previous CCH order and runs a full nested dissection when the shortcut fill grows past `--max-fill-growth`; `always` reorders from scratch; `never` always patches
          
          [default: auto]
          [possible values: auto, always, never]

      --max-fill-growth <MAX_FILL_GROWTH>
          Shortcuts per edge state relative to the last full ordering above which `--reorder auto` reorders
          
          [default: 1.1]

      --migrate-scenarios
          Store new versions of the scenarios, parts and plans that name edges by id. Without it the command only reports changes that differ

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil dataset compact` { #netweevil-dataset-compact }

```text
Rebuild an imported OSM dataset with shape nodes removed within a tolerance, or with every source node restored.

The rebuild reads the source snapshot of the dataset, not the extract, and orders the CCH again.

Usage: netweevil dataset compact [OPTIONS] --dataset <DATASET>

Options:
      --dataset <DATASET>
          Id of an imported OSM dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --tolerance-m <TOLERANCE_M>
          Largest distance in metres that the geometry between two kept nodes may move
          
          [default: 1]

      --mode <MODE>
          `tolerance` removes shape nodes within the tolerance. `junction` keeps only junctions as nodes and gives each edge a polyline

          Possible values:
          - tolerance: Remove shape nodes within the tolerance; edges are straight
          - junction:  Keep only junctions as nodes; edges keep a polyline within the tolerance
          
          [default: tolerance]

      --restore
          Rebuild with every source node instead of compacting

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil dataset audit` { #netweevil-dataset-audit }

```text
Compare a GeoPackage dataset with its source files

Usage: netweevil dataset audit [OPTIONS] --dataset <DATASET> --against <AGAINST>... --mapping <MAPPING>

Options:
      --dataset <DATASET>     Id of an imported GeoPackage dataset
      --output <OUTPUT>       Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --against <AGAINST>...  Original GeoPackage source(s) to compare against the retained bundle
      --progress <PROGRESS>   Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --mapping <MAPPING>     GeoPackage field/semantic mapping (YAML or JSON) used at import
      --json                  Emit the full machine-readable audit report
  -h, --help                  Print help
```

#### `netweevil dataset list` { #netweevil-dataset-list }

```text
List the imported datasets

Usage: netweevil dataset list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil dataset states` { #netweevil-dataset-states }

```text
List the states that a dataset had before edits were applied to it

Usage: netweevil dataset states [OPTIONS] <DATASET>

Arguments:
  <DATASET>  Id of the dataset

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil dataset restore` { #netweevil-dataset-restore }

```text
Make an earlier state of a dataset the present one.

The present state is kept as a state too. A running API shows the change after a reload.

Usage: netweevil dataset restore [OPTIONS] --state <STATE> <DATASET>

Arguments:
  <DATASET>
          Id of the dataset

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --state <STATE>
          Number of the state, as `dataset states` lists it

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil transit` { #netweevil-transit }

```text
Import GTFS feeds and prepare them for transit routing

Usage: netweevil transit [OPTIONS] <COMMAND>

Commands:
  catalog    Find public transit feeds in the feed catalogue
  fetch      Download feeds of the catalogue, and import them
  import     Import a GTFS feed for a window of service days
  clip       Write a part of a GTFS feed to a new GTFS zip file
  bindings   Bind transit stops to exact network nodes or edges
  transfers  Build stop-to-stop transfer tables over the street network
  list       List the imported transit feeds
  feed-set   Name sets of feeds, to use in place of a list of feed ids
  edit       Change timetables with small documents, without a new import
  links      Inspect, route and correct the transfers between stops of different feeds
  realtime   Set the GTFS Realtime addresses of the feeds
  help       Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil transit catalog` { #netweevil-transit-catalog }

```text
Find public transit feeds in the feed catalogue

Usage: netweevil transit catalog [OPTIONS] <COMMAND>

Commands:
  list    List the feeds of the catalogue. Works without a network
  show    Show the address, licence, options and live data of one feed
  update  Download the current sources of the catalogue and rebuild it
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit catalog list` { #netweevil-transit-catalog-list }

```text
List the feeds of the catalogue. Works without a network

Usage: netweevil transit catalog list [OPTIONS] [FILTER]

Arguments:
  [FILTER]  Part of the feed id, the publisher, an operator or the region name

Options:
      --country <CODE>       Only feeds of this country (ISO 3166-1 code, such as `FI`)
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --bbox <W,S,E,N>       Only feeds whose known extent meets this box: `west,south,east,north`
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --realtime             Only feeds with live data sources
      --kind <KIND>          Only feeds of this kind: `gtfs`, `gtfs-flex`, `gbfs`, `siri`, `netex`
      --usable               Only timetables that can be downloaded and imported
      --json                 Print JSON
  -h, --help                 Print help
```

##### `netweevil transit catalog show` { #netweevil-transit-catalog-show }

```text
Show the address, licence, options and live data of one feed

Usage: netweevil transit catalog show [OPTIONS] <FEED>

Arguments:
  <FEED>  Feed id, such as `fi/hsl`

Options:
      --json                 Print JSON
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit catalog update` { #netweevil-transit-catalog-update }

```text
Download the current sources of the catalogue and rebuild it.

The old catalogue stays in use until the new one is complete.

Usage: netweevil transit catalog update [OPTIONS]

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil transit fetch` { #netweevil-transit-fetch }

```text
Download feeds of the catalogue, and import them.

The zip files stay in `datasets/`. The command shows the licence of each feed first. Keys come from environment variables or from a credentials file; `transit catalog show` names the variable.

Usage: netweevil transit fetch [OPTIONS] [FEEDS]...

Arguments:
  [FEEDS]...
          Catalogue ids such as `fi/hsl`, or a region such as `fi`

Options:
      --country <CODE>
          Every usable timetable of this country (ISO 3166-1 code)

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --dry-run
          Show the feeds, their licences and sizes, and download nothing

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --out <OUT>
          Directory for the zip files
          
          [default: datasets]

      --update
          Ask for newer files of the fetched feeds, and import the changed ones again with their saved options. Without ids: all fetched feeds

      --mirror
          Use the copy of the Transitous project when the publisher does not give the file. Read its terms first; commercial use is not allowed

      --force
          Download again even when the local file is current

      --yes
          Download several feeds without a question

      --sizes
          Ask every server for the size of its file, also for more than 50 feeds

      --import
          Import the downloaded feeds

      --name <NAME>
          Id of the imported feed [default: made from the catalogue id]

      --service-start <SERVICE_START>
          First service date to import (YYYY-MM-DD) [default: today, or the start of the calendar with `--timetable patterns`]. With `--update` it moves the window of the imported feeds

      --service-days <SERVICE_DAYS>
          Number of service days to import [default: 7]

      --timetable <LAYOUT>
          How to store the timetable. `patterns` is for very large feeds

          Possible values:
          - connections: One record per ride and service date, held in memory. Supports every feature
          - patterns:    Trip patterns with each time stored once for the whole calendar, read from the file. Without fares, alternatives and the GTFS editor
          
          [default: connections]

      --extend-calendar
          Continue the weekly calendar after its last date. The added service days are not from the publisher

      --realtime
          Keep the trip and stop details that live data needs [default: when the catalogue has live data for the feed]

      --no-realtime
          Leave out the details that live data needs, for a smaller feed

  -h, --help
          Print help (see a summary with '-h')

Region and filters:
      --clip-dataset <DATASET>
          Keep the trips that call in the area of this imported street dataset

      --clip-admin-area <AREA>
          With `--clip-dataset`: use only the part of the dataset in this country or state. An ISO code (`NL`, `NL-GR`) or a name

      --bbox <W,S,E,N>
          Keep the trips that call in this box: `west,south,east,north`

      --polygon <FILE>
          Keep the trips that call in the polygons of this GeoJSON file

      --buffer-m <METRES>
          Margin around the region in metres [default: 2000]

      --trips <POLICY>
          Which stop times of a trip in the region stay [default: touching]

          Possible values:
          - touching: From the first call in the region to the last, with the calls outside the region between them and `--outside-stops` calls on each side
          - inside:   Only the calls in the region
          - whole:    All calls of a trip that calls in the region

      --outside-stops <COUNT>
          With `--trips touching`: calls kept outside the region on each side of a trip [default: 1]

      --agency <AGENCY_ID>
          Keep only this `agency_id`. Repeat the flag for more agencies

      --route-type <TYPE>
          Keep only this GTFS `route_type` (0 tram, 1 metro, 2 rail, 3 bus, 4 ferry). Repeat the flag for more types

      --route <ROUTE_ID>
          Keep only this `route_id`. Repeat the flag for more routes
```

#### `netweevil transit import` { #netweevil-transit-import }

```text
Import a GTFS feed for a window of service days.

The region and filter options keep a part of the feed: a national feed for a street dataset of one province, for example.

Usage: netweevil transit import [OPTIONS] --name <NAME> <SOURCE>

Arguments:
  <SOURCE>
          GTFS zip archive or directory of GTFS text files

Options:
      --name <NAME>
          Id of the new transit feed

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --timetable <LAYOUT>
          How to store the timetable. `patterns` is for very large feeds

          Possible values:
          - connections: One record per ride and service date, held in memory. Supports every feature
          - patterns:    Trip patterns with each time stored once for the whole calendar, read from the file. Without fares, alternatives and the GTFS editor
          
          [default: connections]

      --service-start <SERVICE_START>
          First service date to import (YYYY-MM-DD). Optional with `--timetable patterns` [default: the first date of the calendar]

      --service-days <SERVICE_DAYS>
          Number of service days to import from the first date [default: 7, or the rest of the calendar with `--timetable patterns`]

      --stop-bindings <STOP_BINDINGS>
          Optional JSON/CSV stop binding table applied before the bundle is written. The same operation is available later through `transit bindings apply`

      --realtime
          Keep the trip and stop details that live data needs, and that improve the links to the stops of other feeds

  -h, --help
          Print help (see a summary with '-h')

Region and filters:
      --clip-dataset <DATASET>
          Keep the trips that call in the area of this imported street dataset

      --clip-admin-area <AREA>
          With `--clip-dataset`: use only the part of the dataset in this country or state. An ISO code (`NL`, `NL-GR`) or a name

      --bbox <W,S,E,N>
          Keep the trips that call in this box: `west,south,east,north`

      --polygon <FILE>
          Keep the trips that call in the polygons of this GeoJSON file

      --buffer-m <METRES>
          Margin around the region in metres [default: 2000]

      --trips <POLICY>
          Which stop times of a trip in the region stay [default: touching]

          Possible values:
          - touching: From the first call in the region to the last, with the calls outside the region between them and `--outside-stops` calls on each side
          - inside:   Only the calls in the region
          - whole:    All calls of a trip that calls in the region

      --outside-stops <COUNT>
          With `--trips touching`: calls kept outside the region on each side of a trip [default: 1]

      --agency <AGENCY_ID>
          Keep only this `agency_id`. Repeat the flag for more agencies

      --route-type <TYPE>
          Keep only this GTFS `route_type` (0 tram, 1 metro, 2 rail, 3 bus, 4 ferry). Repeat the flag for more types

      --route <ROUTE_ID>
          Keep only this `route_id`. Repeat the flag for more routes
```

#### `netweevil transit clip` { #netweevil-transit-clip }

```text
Write a part of a GTFS feed to a new GTFS zip file.

The region, the service window and the agency, route type and route filters work together. The output is a GTFS feed whose tables refer only to rows that it has.

Usage: netweevil transit clip [OPTIONS] --out <FILE> <SOURCE>

Arguments:
  <SOURCE>
          GTFS zip archive or directory of GTFS text files

Options:
      --out <FILE>
          GTFS zip file to write

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --service-start <SERVICE_START>
          First service date to keep (YYYY-MM-DD). Without it, all dates stay

      --service-days <SERVICE_DAYS>
          Number of service days to keep from the first date [default: 7]

      --json
          Print the report as JSON

  -h, --help
          Print help (see a summary with '-h')

Region and filters:
      --clip-dataset <DATASET>
          Keep the trips that call in the area of this imported street dataset

      --clip-admin-area <AREA>
          With `--clip-dataset`: use only the part of the dataset in this country or state. An ISO code (`NL`, `NL-GR`) or a name

      --bbox <W,S,E,N>
          Keep the trips that call in this box: `west,south,east,north`

      --polygon <FILE>
          Keep the trips that call in the polygons of this GeoJSON file

      --buffer-m <METRES>
          Margin around the region in metres [default: 2000]

      --trips <POLICY>
          Which stop times of a trip in the region stay [default: touching]

          Possible values:
          - touching: From the first call in the region to the last, with the calls outside the region between them and `--outside-stops` calls on each side
          - inside:   Only the calls in the region
          - whole:    All calls of a trip that calls in the region

      --outside-stops <COUNT>
          With `--trips touching`: calls kept outside the region on each side of a trip [default: 1]

      --agency <AGENCY_ID>
          Keep only this `agency_id`. Repeat the flag for more agencies

      --route-type <TYPE>
          Keep only this GTFS `route_type` (0 tram, 1 metro, 2 rail, 3 bus, 4 ferry). Repeat the flag for more types

      --route <ROUTE_ID>
          Keep only this `route_id`. Repeat the flag for more routes
```

#### `netweevil transit bindings` { #netweevil-transit-bindings }

```text
Bind transit stops to exact network nodes or edges

Usage: netweevil transit bindings [OPTIONS] <COMMAND>

Commands:
  apply  Apply a stop binding table to an imported feed
  help   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit bindings apply` { #netweevil-transit-bindings-apply }

```text
Apply a stop binding table to an imported feed.

The table replaces all current bindings of the feed.

Usage: netweevil transit bindings apply [OPTIONS] --feed <FEED> <BINDINGS>

Arguments:
  <BINDINGS>
          JSON or CSV binding table

Options:
      --feed <FEED>
          Imported transit feed identifier, or `catalog:<region>/<name>`

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil transit transfers` { #netweevil-transit-transfers }

```text
Build stop-to-stop transfer tables over the street network

Usage: netweevil transit transfers [OPTIONS] <COMMAND>

Commands:
  build  Route transfers between nearby stops with a foot profile
  help   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit transfers build` { #netweevil-transit-transfers-build }

```text
Route transfers between nearby stops with a foot profile.

The command registers the transfer table on the feed.

Usage: netweevil transit transfers build [OPTIONS] --feed <FEED> --dataset <DATASET> --profile <PROFILE>

Options:
      --feed <FEED>
          Imported transit feed identifier, or `catalog:<region>/<name>`

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --dataset <DATASET>
          Street/indoor dataset containing the bound stops

      --profile <PROFILE>
          Compiled foot profile used to route station transfers

      --max-transfer-distance-m <MAX_TRANSFER_DISTANCE_M>
          Maximum straight-line stop separation considered for transfer routing
          
          [default: 500]

      --max-candidates-per-stop <MAX_CANDIDATES_PER_STOP>
          Maximum nearest candidate stops routed from each stop
          
          [default: 32]

      --out <OUT>
          Optional output path. `.json` produces readable JSON; other extensions use the packed binary layout. The generated table is registered on the feed

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil transit list` { #netweevil-transit-list }

```text
List the imported transit feeds

Usage: netweevil transit list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil transit feed-set` { #netweevil-transit-feed-set }

```text
Name sets of feeds, to use in place of a list of feed ids

Usage: netweevil transit feed-set [OPTIONS] <COMMAND>

Commands:
  save    Save a feed set. It replaces one with the same name
  remove  Remove a feed set. The feeds stay
  list    List the feed sets
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit feed-set save` { #netweevil-transit-feed-set-save }

```text
Save a feed set. It replaces one with the same name

Usage: netweevil transit feed-set save [OPTIONS] --feed <FEED> <SET>

Arguments:
  <SET>  Name of the set

Options:
      --feed <FEED>          Id of an imported transit feed, or `catalog:<region>/<name>` or `catalog:<region>`, which are fetched when the set is used; repeatable
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --label <LABEL>        Text that describes the set [default: ""]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit feed-set remove` { #netweevil-transit-feed-set-remove }

```text
Remove a feed set. The feeds stay

Usage: netweevil transit feed-set remove [OPTIONS] <SET>

Arguments:
  <SET>  Name of the set

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit feed-set list` { #netweevil-transit-feed-set-list }

```text
List the feed sets

Usage: netweevil transit feed-set list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil transit edit` { #netweevil-transit-edit }

```text
Change timetables with small documents, without a new import

Usage: netweevil transit edit [OPTIONS] <COMMAND>

Commands:
  save           Store an edit document as the next version of the edit
  list           List the stored edits
  show           Print the document of a stored edit
  remove         Remove a stored edit with all its versions
  check          Apply edits and show what each change does, conflicts between the edits, and what the feeds no longer have
  fleet          Compare vehicles, vehicle kilometres and vehicle hours before and after the edits
  export         Write a feed with its edits as a GTFS zip file, or the changes only
  build          Store a feed with its edits as a feed of its own
  fill           Find the ways of new lines that follow streets or rail, and write them into the document
  compare        Make an edit from two imported feeds: the base and a changed one
  from-scenario  Turn a GTFS scenario of the console into an edit
  tracks         Read the rail tracks of a dataset, for lines that follow rail
  help           Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit edit save` { #netweevil-transit-edit-save }

```text
Store an edit document as the next version of the edit

Usage: netweevil transit edit save [OPTIONS] <FILE>

Arguments:
  <FILE>  Edit document (JSON)

Options:
      --id <ID>                     Id of the edit, in place of the one in the document
      --output <OUTPUT>             Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --expected-version <VERSION>  Version that must be the stored one; 0 for a new edit
      --progress <PROGRESS>         Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                        Print help
```

##### `netweevil transit edit list` { #netweevil-transit-edit-list }

```text
List the stored edits

Usage: netweevil transit edit list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit edit show` { #netweevil-transit-edit-show }

```text
Print the document of a stored edit

Usage: netweevil transit edit show [OPTIONS] <EDIT>

Arguments:
  <EDIT>  Edit, as `<edit>[@<version>]`

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit edit remove` { #netweevil-transit-edit-remove }

```text
Remove a stored edit with all its versions

Usage: netweevil transit edit remove [OPTIONS] <EDIT>

Arguments:
  <EDIT>  Id of the edit

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit edit check` { #netweevil-transit-edit-check }

```text
Apply edits and show what each change does, conflicts between the edits, and what the feeds no longer have

Usage: netweevil transit edit check [OPTIONS] <EDIT>...

Arguments:
  <EDIT>...  Edits from the lowest to the highest, as `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`

Options:
      --feed <FEED>             Feed to edit, as in the analyses; repeatable [default: the feeds that the edit was made for]
      --output <OUTPUT>         Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --feed-set <SET>          Name of a feed set in place of `--feed`
      --progress <PROGRESS>     Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --edit-dataset <DATASET>  Dataset whose streets and rail tracks the new lines of an edit follow
      --edit-profile <FILE>     Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable
      --offline                 Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already
      --json <FILE>             Write the report here (JSON)
      --map <FILE>              Write the changed lines and stops here (GeoJSON)
  -h, --help                    Print help
```

##### `netweevil transit edit fleet` { #netweevil-transit-edit-fleet }

```text
Compare vehicles, vehicle kilometres and vehicle hours before and after the edits

Usage: netweevil transit edit fleet [OPTIONS] <EDIT>...

Arguments:
  <EDIT>...  Edits from the lowest to the highest, as `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`

Options:
      --feed <FEED>             Feed to edit, as in the analyses; repeatable [default: the feeds that the edit was made for]
      --output <OUTPUT>         Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --feed-set <SET>          Name of a feed set in place of `--feed`
      --progress <PROGRESS>     Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --edit-dataset <DATASET>  Dataset whose streets and rail tracks the new lines of an edit follow
      --edit-profile <FILE>     Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable
      --offline                 Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already
      --date <YYYY-MM-DD>       Day to show [default: the one that needs the most vehicles]
      --layover-s <SECONDS>     Seconds between the arrival of a vehicle and its next trip [default: 300]
      --all-routes              Count the routes that the edits do not change too
      --json <FILE>             Write the report here (JSON), with the figures of every day
  -h, --help                    Print help
```

##### `netweevil transit edit export` { #netweevil-transit-edit-export }

```text
Write a feed with its edits as a GTFS zip file, or the changes only

Usage: netweevil transit edit export [OPTIONS] --out <OUT> <EDIT>...

Arguments:
  <EDIT>...
          Edits from the lowest to the highest, as `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`

Options:
      --feed <FEED>
          Feed to edit, as in the analyses; repeatable [default: the feeds that the edit was made for]

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --edit-dataset <DATASET>
          Dataset whose streets and rail tracks the new lines of an edit follow

      --edit-profile <FILE>
          Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --out <OUT>
          GTFS zip file to write

      --content <CONTENT>
          What to write

          Possible values:
          - full:    The whole feed with the edits
          - changes: New and changed trips, the list of removed trips and the documents
          
          [default: full]

      --output-of <FEED>
          Feed to write, when the edits are on several

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil transit edit build` { #netweevil-transit-edit-build }

```text
Store a feed with its edits as a feed of its own.

Analyses do not need this step: `--edit` uses an edit as it is.

Usage: netweevil transit edit build [OPTIONS] --output-feed <FEED> <EDIT>...

Arguments:
  <EDIT>...
          Edits from the lowest to the highest, as `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`

Options:
      --feed <FEED>
          Feed to edit, as in the analyses; repeatable [default: the feeds that the edit was made for]

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --edit-dataset <DATASET>
          Dataset whose streets and rail tracks the new lines of an edit follow

      --edit-profile <FILE>
          Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --output-feed <FEED>
          Id of the new feed

      --output-of <FEED>
          Feed to build from, when the edits are on several

      --label <LABEL>
          Text that describes the new feed

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil transit edit fill` { #netweevil-transit-edit-fill }

```text
Find the ways of new lines that follow streets or rail, and write them into the document

Usage: netweevil transit edit fill [OPTIONS] <FILE>

Arguments:
  <FILE>  Edit document (JSON)

Options:
      --below <EDIT>            Edit below this one, as in the analyses; repeatable
      --output <OUTPUT>         Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --feed <FEED>             Feed to edit [default: the feeds that the edit was made for]
      --progress <PROGRESS>     Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --edit-dataset <DATASET>  Dataset whose streets and rail tracks the new lines of an edit follow
      --edit-profile <FILE>     Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable
      --offline                 Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already
      --out <OUT>               File to write [default: the same file]
  -h, --help                    Print help
```

##### `netweevil transit edit compare` { #netweevil-transit-edit-compare }

```text
Make an edit from two imported feeds: the base and a changed one

Usage: netweevil transit edit compare [OPTIONS] --out <OUT> <BASE> <CHANGED>

Arguments:
  <BASE>     Id of the base feed
  <CHANGED>  Id of the changed feed

Options:
      --out <OUT>            Edit file to write
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --id <ID>              Id of the edit [default: ""]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --route <ROUTE>        Compare only this route; repeatable
      --keep-missing-routes  Keep the routes that the changed feed does not have, for a feed with the changed lines only
      --without-paths        Leave out the geometry of changed trips
  -h, --help                 Print help
```

##### `netweevil transit edit from-scenario` { #netweevil-transit-edit-from-scenario }

```text
Turn a GTFS scenario of the console into an edit

Usage: netweevil transit edit from-scenario [OPTIONS] --out <OUT> <SCENARIO>

Arguments:
  <SCENARIO>  Scenario document (JSON)

Options:
      --out <OUT>            Edit file to write
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit edit tracks` { #netweevil-transit-edit-tracks }

```text
Read the rail tracks of a dataset, for lines that follow rail

Usage: netweevil transit edit tracks [OPTIONS] <DATASET>

Arguments:
  <DATASET>  Id of an imported dataset

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil transit links` { #netweevil-transit-links }

```text
Inspect, route and correct the transfers between stops of different feeds

Usage: netweevil transit links [OPTIONS] <COMMAND>

Commands:
  list     List the transfers between stops of different feeds and why each is there
  build    Route the transfers between the feeds with a foot profile
  correct  Replace the corrections: transfers to add, to time or to forbid
  help     Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit links list` { #netweevil-transit-links-list }

```text
List the transfers between stops of different feeds and why each is there

Usage: netweevil transit links list [OPTIONS]

Options:
      --feed <FEED>
          Id of an imported transit feed, or `catalog:<region>/<name>` or `catalog:<region>`; repeatable
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --feed-set <SET>
          Name of a feed set in place of `--feed`
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already
      --max-transfer-distance-m <METRES>
          Longest transfer in metres [default: the one of transit requests]
      --transfer-profile <PROFILE>
          Show the routed links of this transfer profile
      --out <FILE>
          Write all links to this CSV file instead of printing them
  -h, --help
          Print help
```

##### `netweevil transit links build` { #netweevil-transit-links-build }

```text
Route the transfers between the feeds with a foot profile.

Each pair of feeds has a table of its own. A table that is still current is not built again, so a new version of one feed costs only the pairs of that feed.

Usage: netweevil transit links build [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --feed <FEED>
          Id of an imported transit feed, or `catalog:<region>/<name>` or `catalog:<region>`; repeatable

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --dataset <DATASET>
          Street or indoor dataset with the stops

      --profile <PROFILE>
          Compiled foot profile that routes the transfers

      --max-transfer-distance-m <MAX_TRANSFER_DISTANCE_M>
          Longest straight line between two stops that get a transfer
          
          [default: 500]

      --max-candidates-per-stop <MAX_CANDIDATES_PER_STOP>
          Most stops of the other feed that are tried from each stop
          
          [default: 32]

      --rebuild
          Build the tables that are still current too

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil transit links correct` { #netweevil-transit-links-correct }

```text
Replace the corrections: transfers to add, to time or to forbid

Usage: netweevil transit links correct [OPTIONS] <CORRECTIONS>

Arguments:
  <CORRECTIONS>  Correction file (JSON)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil transit realtime` { #netweevil-transit-realtime }

```text
Set the GTFS Realtime addresses of the feeds

Usage: netweevil transit realtime [OPTIONS] <COMMAND>

Commands:
  add     Add a GTFS Realtime address to a feed, for trip updates or alerts
  remove  Remove the addresses of a feed
  list    List the addresses, without keys
  check   Get the sources of a feed once and print how they fit the timetable
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit realtime add` { #netweevil-transit-realtime-add }

```text
Add a GTFS Realtime address to a feed, for trip updates or alerts.

The addresses are kept in `.netweevil/transit-networks/`, in a file that other users of the machine cannot read.

Usage: netweevil transit realtime add [OPTIONS] <FEED> <URL>

Arguments:
  <FEED>
          Id of an imported transit feed

  <URL>
          HTTP or HTTPS address of a GTFS Realtime message

Options:
      --header <HEADER>
          Header to send, as `Name: value`; repeatable. For an API key

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil transit realtime remove` { #netweevil-transit-realtime-remove }

```text
Remove the addresses of a feed

Usage: netweevil transit realtime remove [OPTIONS] <FEED> [URL]

Arguments:
  <FEED>  Id of the transit feed
  [URL]   Remove only this address

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit realtime list` { #netweevil-transit-realtime-list }

```text
List the addresses, without keys

Usage: netweevil transit realtime list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil transit realtime check` { #netweevil-transit-realtime-check }

```text
Get the sources of a feed once and print how they fit the timetable

Usage: netweevil transit realtime check [OPTIONS] <FEED>

Arguments:
  <FEED>  Id of an imported transit feed

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

### `netweevil traffic` { #netweevil-traffic }

```text
Import historical speeds and route with traffic

Usage: netweevil traffic [OPTIONS] <COMMAND>

Commands:
  import      Import a historical speed source for a dataset
  list        List the imported traffic sets
  synthesize  Write a deterministic synthetic speed source for a dataset's roads
  route       Route with historical and live traffic
  help        Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil traffic import` { #netweevil-traffic-import }

```text
Import a historical speed source for a dataset.

The source is a YAML or JSON document with optional CSV files.

Usage: netweevil traffic import [OPTIONS] --dataset <DATASET> <SOURCE>

Arguments:
  <SOURCE>
          Traffic source document (YAML or JSON)

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --name <NAME>
          Traffic set id; defaults to the source's `traffic_id`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil traffic list` { #netweevil-traffic-list }

```text
List the imported traffic sets

Usage: netweevil traffic list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil traffic synthesize` { #netweevil-traffic-synthesize }

```text
Write a deterministic synthetic speed source for a dataset's roads

Usage: netweevil traffic synthesize [OPTIONS] --dataset <DATASET> --name <NAME> --out <OUT>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --name <NAME>
          Traffic set id written into the source
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --out <OUT>
          Output document (`.yml`); assignments go to `<stem>_assignments.csv`
      --timezone <TIMEZONE>
          IANA time zone of the weekly speed patterns [default: Europe/Amsterdam]
      --bucket-minutes <BUCKET_MINUTES>
          Length of one speed bucket in minutes [default: 15]
      --classes <CLASSES>
          Road classes that get speed patterns, separated by commas [default: motorway trunk primary secondary] [possible values: motorway, trunk, primary, secondary, tertiary, residential, service]
      --variants <VARIANTS>
          Speed-scale variants per road class [default: 4]
  -h, --help
          Print help
```

#### `netweevil traffic route` { #netweevil-traffic-route }

```text
Route with historical and live traffic

Usage: netweevil traffic route [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML) of a motorized mode
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --traffic <TRAFFIC>
          Imported historical traffic set; omit for live updates only
      --request <REQUEST>
          Route request (JSON or YAML)
      --departure-time <DEPARTURE_TIME>
          RFC 3339 departure; replaces the request's departure_time/arrive_by
      --mode <MODE>
          Traffic mode; replaces the `traffic` field of the request [possible values: auto, historical, time-dependent, off]
      --live <LIVE>
          JSON list of live updates applied before routing
      --live-at <LIVE_AT>
          Receipt time of the live updates (RFC 3339); defaults to now
      --out <OUT>
          Result file (JSON). Omit it to write to the runs directory
  -h, --help
          Print help
```

### `netweevil indoor` { #netweevil-indoor }

```text
Import, list, show and remove indoor sites

Usage: netweevil indoor [OPTIONS] <COMMAND>

Commands:
  import  Import an indoor site from an engine input document or OSM data
  list    List the imported indoor sites
  show    Print a site's manifest: anchor, levels, entrances and counts
  remove  Remove a site and its bundle
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil indoor import` { #netweevil-indoor-import }

```text
Import an indoor site from an engine input document or OSM data.

The source is an engine input JSON in local metres (needs --anchor), in WGS84 (`"crs": "EPSG:4326"`) or in a projected CRS (--crs), or an `.osm.pbf`/`.osm` file with Simple Indoor Tagging.

Usage: netweevil indoor import [OPTIONS] --name <NAME> <SOURCE>

Arguments:
  <SOURCE>
          Engine input JSON, `.osm.pbf` or `.osm` file

Options:
      --name <NAME>
          Site id (letters, digits, `-`, `_`, `.`)

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --label <LABEL>
          Display name; defaults to the id

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --anchor <ANCHOR>
          Site origin `lon,lat` for local metre coordinates. For other sources it replaces the centroid as the origin

      --rotation <ROTATION>
          Angle from east to the site's x axis, counter-clockwise, degrees
          
          [default: 0]

      --elevation <ELEVATION>
          Height of the site's z = 0 in metres, added to output z
          
          [default: 0]

      --crs <CRS>
          Projected CRS of the input coordinates (`EPSG:<code>` or `+proj=...`)

      --bbox <BBOX>
          OSM only: `min_lon,min_lat,max_lon,max_lat` filter

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil indoor list` { #netweevil-indoor-list }

```text
List the imported indoor sites

Usage: netweevil indoor list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil indoor show` { #netweevil-indoor-show }

```text
Print a site's manifest: anchor, levels, entrances and counts

Usage: netweevil indoor show [OPTIONS] <SITE_ID>

Arguments:
  <SITE_ID>  Site id

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil indoor remove` { #netweevil-indoor-remove }

```text
Remove a site and its bundle

Usage: netweevil indoor remove [OPTIONS] <SITE_ID>

Arguments:
  <SITE_ID>  Site id

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

### `netweevil h3` { #netweevil-h3 }

```text
Build and convert H3 cell layers: population, POIs, network density

Usage: netweevil h3 [OPTIONS] <COMMAND>

Commands:
  aggregate  Count points per H3 cell on one or more resolutions
  pois       Count tagged OSM nodes and ways per H3 cell
  network    Summarize the nodes and edges of a dataset per H3 cell
  cover      List the H3 cells whose centre is in a bounding box or polygon
  points     Write the centres of H3 cells as a point set
  resample   Move a weighted cell table to another resolution
  layer      Store, edit and export cell layers with named values per cell
  surge      Compute surge multipliers from demand and supply per cell
  dispatch   Match ride requests to vehicles by network travel time
  help       Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil h3 aggregate` { #netweevil-h3-aggregate }

```text
Count points per H3 cell on one or more resolutions.

The points are a CSV with longitude and latitude columns, such as population points, POIs or addresses.

Usage: netweevil h3 aggregate [OPTIONS] --resolutions <RESOLUTIONS> --out <OUT> <POINTS>

Arguments:
  <POINTS>
          Point CSV with a header row

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --resolutions <RESOLUTIONS>
          H3 resolutions (0 to 15), separated by commas

      --lon-column <LON_COLUMN>
          Longitude column
          
          [default: lon]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --lat-column <LAT_COLUMN>
          Latitude column
          
          [default: lat]

      --weight-column <WEIGHT_COLUMN>
          Column summed into `weight`; every point weighs 1 without it

      --out <OUT>
          Output file: `.csv`, `.geojson` or `.json`

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil h3 pois` { #netweevil-h3-pois }

```text
Count tagged OSM nodes and ways per H3 cell.

Reads an OSM PBF file and keeps the objects with a tag key such as `amenity` or `shop`.

Usage: netweevil h3 pois [OPTIONS] --resolutions <RESOLUTIONS> --out <OUT> <PBF>

Arguments:
  <PBF>
          OSM extract (`.osm.pbf`)

Options:
      --key <KEY>
          Tag key that marks a point of interest
          
          [default: amenity]

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --values <VALUES>
          Tag values to keep, separated by commas; every value without it

      --resolutions <RESOLUTIONS>
          H3 resolutions (0 to 15), separated by commas

      --out <OUT>
          Output file with the counts: `.csv`, `.geojson` or `.json`

      --points-out <POINTS_OUT>
          Also write the points as a point-set CSV (`id,lon,lat,value,name`)

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil h3 network` { #netweevil-h3-network }

```text
Summarize the nodes and edges of a dataset per H3 cell

Usage: netweevil h3 network [OPTIONS] --dataset <DATASET> --resolution <RESOLUTION> --out <OUT>

Options:
      --dataset <DATASET>        Id of an imported dataset
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --resolution <RESOLUTION>  H3 resolution (0 to 15)
      --out <OUT>                Output file: `.csv`, `.geojson` or `.json`
  -h, --help                     Print help
```

#### `netweevil h3 cover` { #netweevil-h3-cover }

```text
List the H3 cells whose centre is in a bounding box or polygon

Usage: netweevil h3 cover [OPTIONS] --resolution <RESOLUTION> --out <OUT>

Options:
      --bbox <BBOX>              Bounding box: `min_lon,min_lat,max_lon,max_lat`
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --polygon <POLYGON>        GeoJSON file with a polygon; its outer ring is covered
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --resolution <RESOLUTION>  H3 resolution (0 to 15)
      --compact                  Replace complete groups of sibling cells by their parent
      --out <OUT>                Output file: `.csv`, `.geojson` or `.json`
  -h, --help                     Print help
```

#### `netweevil h3 points` { #netweevil-h3-points }

```text
Write the centres of H3 cells as a point set.

The point ids are the cell ids, so the results of an analysis join back to the cells.

Usage: netweevil h3 points [OPTIONS] --out <OUT> <CELLS>

Arguments:
  <CELLS>
          Cell table: CSV with a `cell` column, or JSON list of `{cell, weight}`

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --weight-column <WEIGHT_COLUMN>
          Weight column of a CSV table; `weight` when present without it

      --out <OUT>
          Output point-set CSV (`id,lon,lat,weight`)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil h3 resample` { #netweevil-h3-resample }

```text
Move a weighted cell table to another resolution.

Finer cells add up in their parent. Coarser cells spread their weight evenly over their children.

Usage: netweevil h3 resample [OPTIONS] --resolution <RESOLUTION> --out <OUT> <CELLS>

Arguments:
  <CELLS>
          Cell table: CSV with a `cell` column, or JSON list of `{cell, weight}`

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --resolution <RESOLUTION>
          Target H3 resolution (0 to 15)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --weight-column <WEIGHT_COLUMN>
          Weight column of a CSV table; `weight` when present without it

      --out <OUT>
          Output file: `.csv`, `.geojson` or `.json`

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil h3 layer` { #netweevil-h3-layer }

```text
Store, edit and export cell layers with named values per cell

Usage: netweevil h3 layer [OPTIONS] <COMMAND>

Commands:
  import  Import a cell table or a point table into a layer
  list    List the stored cell layers
  show    Print the columns and statistics of a layer
  export  Write a layer as CSV, GeoJSON or JSON
  paint   Set, add to, scale or clear one column on cells or on an area
  remove  Delete a stored layer
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil h3 layer import` { #netweevil-h3-layer-import }

```text
Import a cell table or a point table into a layer.

A table with a `cell` column sets values per cell. With `--resolution`, the rows are points and aggregate into cells.

Usage: netweevil h3 layer import [OPTIONS] --name <NAME> <TABLE>

Arguments:
  <TABLE>
          CSV with a header row

Options:
      --name <NAME>
          Layer id. An existing layer keeps its other cells and columns

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --resolution <RESOLUTION>
          Aggregate the rows as points into cells of this resolution

      --value <VALUES>
          Column to import: `column`, `column:aggregation` or `column:aggregation=name`. Aggregations: sum, mean, min, max, count, last. `:count=name` counts rows. Repeat the flag for more columns. Without it, every numeric column is summed

      --lon-column <LON_COLUMN>
          Longitude column of a point table
          
          [default: lon]

      --lat-column <LAT_COLUMN>
          Latitude column of a point table
          
          [default: lat]

      --label <LABEL>
          Label of the layer

      --replace
          Start from an empty layer instead of merging into the stored one

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil h3 layer list` { #netweevil-h3-layer-list }

```text
List the stored cell layers

Usage: netweevil h3 layer list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil h3 layer show` { #netweevil-h3-layer-show }

```text
Print the columns and statistics of a layer

Usage: netweevil h3 layer show [OPTIONS] <LAYER>

Arguments:
  <LAYER>  Layer id

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil h3 layer export` { #netweevil-h3-layer-export }

```text
Write a layer as CSV, GeoJSON or JSON

Usage: netweevil h3 layer export [OPTIONS] --out <OUT> <LAYER>

Arguments:
  <LAYER>  Layer id

Options:
      --out <OUT>            Output file: `.csv`, `.geojson` or `.json`
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil h3 layer paint` { #netweevil-h3-layer-paint }

```text
Set, add to, scale or clear one column on cells or on an area

Usage: netweevil h3 layer paint [OPTIONS] --column <COLUMN> <LAYER>

Arguments:
  <LAYER>  Layer id; a new layer is created when there is none

Options:
      --column <COLUMN>          Column to change
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --op <OP>                  How the value changes the cells [default: set] [possible values: set, add, multiply, clear]
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --value <VALUE>            Value to paint [default: 0]
      --cells <CELLS>            Cell ids, separated by commas
      --bbox <BBOX>              Paint the cells with their centre in `min_lon,min_lat,max_lon,max_lat`
      --polygon <POLYGON>        Paint the cells with their centre in the polygon of a GeoJSON file
      --resolution <RESOLUTION>  Resolution of the cells of `--bbox` and `--polygon`
  -h, --help                     Print help
```

##### `netweevil h3 layer remove` { #netweevil-h3-layer-remove }

```text
Delete a stored layer

Usage: netweevil h3 layer remove [OPTIONS] <LAYER>

Arguments:
  <LAYER>  Layer id

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil h3 surge` { #netweevil-h3-surge }

```text
Compute surge multipliers from demand and supply per cell.

A cell with more demand than supply gets a multiplier above one.

Usage: netweevil h3 surge [OPTIONS] --demand <DEMAND> --supply <SUPPLY> --out <OUT>

Options:
      --demand <DEMAND>
          Demand: `layer:column`, or a cell table (`.csv` or `.json`)

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --supply <SUPPLY>
          Supply: `layer:column`, or a cell table (`.csv` or `.json`)

      --config <CONFIG>
          Surge settings (JSON); the defaults apply without it

      --resolution <RESOLUTION>
          Resolution of the surge cells; replaces the one of `--config`

      --rebalance-rings <REBALANCE_RINGS>
          Also plan moves of surplus supply from at most this many rings away

      --out <OUT>
          Output file: `.csv`, `.geojson` or `.json`

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil h3 dispatch` { #netweevil-h3-dispatch }

```text
Match ride requests to vehicles by network travel time.

The request file lists vehicles and requests, with optional surge and pricing settings.

Usage: netweevil h3 dispatch [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --request <REQUEST>
          Dispatch request (JSON) with `vehicles` and `requests`

      --fleet <FLEET>
          Fleet file as `analyze vrp --fleet` reads it. Its `vehicles` replace those of the request

      --surge-demand <SURGE_DEMAND>
          Surge demand: `layer:column`, or a cell table

      --surge-supply <SURGE_SUPPLY>
          Surge supply: `layer:column`, or a cell table

      --cost-model <COST_MODEL>
          Price and route trips under a cost model file (JSON/YAML). Replaces the `cost_model` of the request

      --out <OUT>
          Result file (JSON). Omit it to write to the runs directory

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil demand` { #netweevil-demand }

```text
Build demand, candidate-site and environment layers from OSM, Overture and custom data

Usage: netweevil demand [OPTIONS] <COMMAND>

Commands:
  presets     List the presets of `demand extract`
  extract     Extract demand, candidate sites and environment layers from an OSM PBF or Overture GeoParquet in one read
  distribute  Distribute the values of custom points or polygons onto H3 cells or onto points, keeping the total
  zones       Turn polygons into cost-model or simulation zones
  help        Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil demand presets` { #netweevil-demand-presets }

```text
List the presets of `demand extract`

Usage: netweevil demand presets [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil demand extract` { #netweevil-demand-extract }

```text
Extract demand, candidate sites and environment layers from an OSM PBF or Overture GeoParquet in one read

Usage: netweevil demand extract [OPTIONS] <SOURCE>

Arguments:
  <SOURCE>  OSM `.osm.pbf` extract, or an Overture GeoParquet file or directory (buildings, places, base land use or water)

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --preset <PRESET>
          A preset layer; repeat it for several layers. See `demand presets`
      --filter <TAG>
          Tag filter `key` or `key=value1,value2` of a custom layer; repeat it. A feature that matches any filter belongs to the layer
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --name <NAME>
          Name of the custom layer [default: custom]
      --weight <WEIGHT>
          Weight of the custom layer: `count`, `area`, `floor-area` or `tag:KEY` [default: count]
      --areas-only
          Only areas in the custom layer, for zones and environment layers
      --out <OUT>
          Weighted points (`.csv`, `.geojson` or `.json`): one per feature, at the centroid of areas, with `layer`, `class` and `name`. A path with `{layer}` writes one file per layer
      --polygons-out <POLYGONS_OUT>
          The area features as GeoJSON polygons, for `demand zones` or QGIS
      --resolution <RESOLUTION>
          H3 resolution of `--cells-out` and `--layer`
      --cells-out <CELLS_OUT>
          Cell table (`.csv`, `.geojson` or `.json`) with one column per layer. Areas split their weight over cells by area share
      --layer <LAYER>
          Store the cells as columns of this cell layer, named after the layers
      --split-resolution <SPLIT_RESOLUTION>
          Areas of weighted layers larger than two cells of this resolution become points at the cells they cover in `--out`. 0 keeps one point per area [default: 10]
      --per <LAYER=M2>
          Divides the weights of a layer by a floor area per unit, such as `residential=45` for 45 m2 per resident. Repeat it per layer
      --total <LAYER=TOTAL>
          Scales the weights of a layer to a known total, such as `residential=590000` residents. Repeat it per layer
      --default-levels <DEFAULT_LEVELS>
          Levels of a building without `building:levels` or `height` [default: 1]
      --min-building-area <MIN_BUILDING_AREA>
          Buildings with a smaller footprint (m2) are left out [default: 20]
      --unknown-building-share <UNKNOWN_BUILDING_SHARE>
          Residential share of a `building=yes` without a non-residential tag [default: 0.5]
      --poi-floor-area <POI_FLOOR_AREA>
          Floor area (m2) of one POI outside an activity building [default: 100]
      --landuse-floor-ratio <LANDUSE_FLOOR_RATIO>
          Floor area per m2 of residential land without buildings [default: 0.3]
  -h, --help
          Print help
```

#### `netweevil demand distribute` { #netweevil-demand-distribute }

```text
Distribute the values of custom points or polygons onto H3 cells or onto points, keeping the total

Usage: netweevil demand distribute [OPTIONS] <INPUT>

Arguments:
  <INPUT>  Points or polygons: `.geojson`, `.csv` (lon/lat or WKT), `.gpkg` or `.parquet`

Options:
      --crs <CRS>                      CRS of the data, `EPSG:<code>` or a `+proj=` definition. GeoPackage layers default to their own CRS, other files to WGS84
      --output <OUTPUT>                Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>            Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --table <TABLE>                  GeoPackage table, when the file has more than one
      --id-column <ID_COLUMN>          Column used as the feature id
      --lon-column <LON_COLUMN>        CSV longitude column (detected: lon, lng, longitude, x)
      --lat-column <LAT_COLUMN>        CSV latitude column (detected: lat, latitude, y)
      --wkt-column <WKT_COLUMN>        CSV column with WKT geometry (detected: wkt, geometry, geom)
      --value <VALUE>                  Column with the value, such as a population; 1 per feature without it. Empty and negative values are skipped
      --targets <TARGETS>              Points that receive the polygon values in proportion to `--target-weight`, such as buildings from `demand extract` (dasymetric distribution). Read like the input, in WGS84
      --target-weight <TARGET_WEIGHT>  Weight column of the targets; equal shares without it
      --out <OUT>                      Weighted points (`.csv`, `.geojson` or `.json`). Polygons without targets become their centroid
      --resolution <RESOLUTION>        H3 resolution of `--cells-out` and `--layer`
      --measure <MEASURE>              What a polygon adds to a cell: `value` (by area share), `area` (m2 of overlap) or `share` (covered share of the cell, at most 1) [default: value]
      --cells-out <CELLS_OUT>          Cell table (`.csv`, `.geojson` or `.json`)
      --layer <LAYER>                  Store the cells in this cell layer
      --column <COLUMN>                Layer column; the value column, or `weight`, by default
  -h, --help                           Print help
```

#### `netweevil demand zones` { #netweevil-demand-zones }

```text
Turn polygons into cost-model or simulation zones

Usage: netweevil demand zones [OPTIONS] --fields <FIELDS> --out <OUT> <INPUT>

Arguments:
  <INPUT>
          Polygons: `.geojson`, `.csv` with WKT, `.gpkg` or `.parquet`

Options:
      --crs <CRS>
          CRS of the data, `EPSG:<code>` or a `+proj=` definition. GeoPackage layers default to their own CRS, other files to WGS84

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --table <TABLE>
          GeoPackage table, when the file has more than one

      --id-column <ID_COLUMN>
          Column used as the feature id

      --lon-column <LON_COLUMN>
          CSV longitude column (detected: lon, lng, longitude, x)

      --lat-column <LAT_COLUMN>
          CSV latitude column (detected: lat, latitude, y)

      --wkt-column <WKT_COLUMN>
          CSV column with WKT geometry (detected: wkt, geometry, geom)

      --for <TARGET>
          The document the zones are for

          Possible values:
          - cost-model: `zones` of a cost model (`--cost-model`)
          - simulation: `zones` of a simulation scenario
          
          [default: cost-model]

      --fields <FIELDS>
          JSON object merged into each cost-model zone, such as `{"cost_factor": 1.5}`, or the `effect` of each simulation zone, such as `{"kind": "speed_factor", "factor": 0.5}`

      --resolution <RESOLUTION>
          One zone of the cells of this resolution that the polygons cover, instead of one zone per polygon

      --min-share <MIN_SHARE>
          Smallest covered share of a cell that puts it in the zone
          
          [default: 0.5]

      --id <ID>
          Id of the cell zone, and the prefix of polygon zone ids (`<ID>_<feature id>`)
          
          [default: zone]

      --into <INTO>
          Cost model or scenario (JSON or YAML) to add the zones to

      --out <OUT>
          Output document (`.json`, `.yml` or `.yaml`)

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil profile` { #netweevil-profile }

```text
Validate routing profiles and compile them for a dataset

Usage: netweevil profile [OPTIONS] <COMMAND>

Commands:
  validate  Check a routing profile file for errors
  compile   Compile a routing profile into edge costs for a dataset
  help      Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil profile validate` { #netweevil-profile-validate }

```text
Check a routing profile file for errors

Usage: netweevil profile validate [OPTIONS] <PROFILE>

Arguments:
  <PROFILE>  Routing profile file (YAML or TOML)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil profile compile` { #netweevil-profile-compile }

```text
Compile a routing profile into edge costs for a dataset

Usage: netweevil profile compile [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>    Id of an imported dataset
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>    Routing profile file (YAML or TOML)
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --skip-memory-check    Compile even when the compile is estimated to need more memory than this machine has. Without this flag such a compile stops before it starts and reports both numbers
  -h, --help                 Print help
```

### `netweevil analyze` { #netweevil-analyze }

```text
Run routing analyses and save each result as a run

Usage: netweevil analyze [OPTIONS] <COMMAND>

Commands:
  route                  Route between an origin and a destination, with optional vias
  directions             Route a request and give turn-by-turn instructions, like `POST /v1/directions`
  route-batch            Route each request in a batch file
  od                     Route each origin-destination pair in a pairs file
  matrix                 Calculate travel times and distances from all origins to all destinations
  accessibility          Count the destinations of each category that origins reach within time thresholds
  service-area           Find the network that origins reach within a time or distance limit
  service-area-sequence  Calculate one service area for each departure time in a series
  betweenness            Count how many shortest paths use each edge
  scenario-batch         Route one request under each scenario and compare the results
  resilient-route        Route with closed roads and certainty scores, and find clearly different alternatives
  bottlenecks            Close each bridge and tunnel of a route in turn and report the extra travel time, for one pair or for many
  structures             List the bridges and tunnels of a network as map features with a status
  transit-route          Find a public transit journey in an imported GTFS feed
  transit-batch          Find a public transit journey for each request in a batch file
  trip                   Put stops in the best visiting order and route the legs
  location-allocation    Choose facility sites for a demand surface over one or more travel modes (p-median, coverage, p-center and related problems)
  vrp                    Plan routes for a fleet of vehicles that serve jobs and shipments (capacities, time windows, pickup and delivery, reloads)
  indoor-route           Route inside an imported indoor site
  door-to-door           Route from a street point or an indoor point to another, through the best pair of site entrances
  help                   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil analyze route` { #netweevil-analyze-route }

```text
Route between an origin and a destination, with optional vias

Usage: netweevil analyze route [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>
          Request file (JSON or YAML)
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --barebones
          Write only the status, travel time, distance and generalized cost, like `POST /v1/route/barebones`. A request geometry other than `none` adds a 6-digit encoded polyline. Static requests only; `--out` must be a .json file
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
  -h, --help
          Print help
```

#### `netweevil analyze directions` { #netweevil-analyze-directions }

```text
Route a request and give turn-by-turn instructions, like `POST /v1/directions`

Usage: netweevil analyze directions [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>
          Route request (.json, .yml or .yaml): a bare route request, or a `/v1/directions` body with `request` and `directions_options`
      --language <LANGUAGE>
          Instruction language as a BCP 47 tag (`nl`, `de-CH`, `zh-HK`). Tags without a phrase table fall back to English with a warning
      --units <UNITS>
          Distance units of the instructions [possible values: metric, imperial]
      --driving-side <DRIVING_SIDE>
          Side of the road traffic keeps to; defaults to the dataset's side at the origin, or right-hand traffic [possible values: left, right]
      --facility-attribute <FACILITY_ATTRIBUTE>
          Feature attribute that classifies stairs, escalators, lifts and moving walkways; defaults to the profile's `facilities.attribute`
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Directions result (.json); defaults to the runs directory
  -h, --help
          Print help
```

#### `netweevil analyze route-batch` { #netweevil-analyze-route-batch }

```text
Route each request in a batch file

Usage: netweevil analyze route-batch [OPTIONS] --dataset <DATASET> --profile <PROFILE> --requests <REQUESTS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --requests <REQUESTS>
          Route batch file (JSON or YAML)
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
  -h, --help
          Print help
```

#### `netweevil analyze od` { #netweevil-analyze-od }

```text
Route each origin-destination pair in a pairs file

Usage: netweevil analyze od [OPTIONS] --dataset <DATASET> --profile <PROFILE> --pairs <PAIRS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --pairs <PAIRS>
          Origin-destination pairs: a request document (JSON, YAML), a CSV table, or a GIS file with one line for each pair (GeoPackage, GeoJSON, GeoParquet)
      --pairs-layer <LAYER>
          Layer of the pairs file, for a GeoPackage with more than one
      --id-column <COLUMN>
          Attribute with the ids of the points of a GIS point file. Without it the ids are the feature ids, the `fid` or `id` attribute, or the row numbers
      --crs <CRS>
          CRS of a GIS point file that does not declare one, such as `EPSG:28992`. A GeoPackage declares its own
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
      --memory-budget <SIZE>
          Memory the analysis may use for its searches, such as `2GB`. Selects the low-memory mode, which works through the request in blocks and gives the same result
  -h, --help
          Print help
```

#### `netweevil analyze matrix` { #netweevil-analyze-matrix }

```text
Calculate travel times and distances from all origins to all destinations

Usage: netweevil analyze matrix [OPTIONS] --dataset <DATASET> --profile <PROFILE> --origins <ORIGINS> --destinations <DESTINATIONS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --origins <ORIGINS>
          Origin point set: a request document (JSON, YAML), a CSV table, or a GIS point file (GeoPackage, GeoJSON, GeoParquet)
      --destinations <DESTINATIONS>
          Destination point set, in the same formats
      --origins-layer <LAYER>
          Layer of the origins file, for a GeoPackage with more than one
      --destinations-layer <LAYER>
          Layer of the destinations file, for a GeoPackage with more than one
      --id-column <COLUMN>
          Attribute with the ids of the points of a GIS point file. Without it the ids are the feature ids, the `fid` or `id` attribute, or the row numbers
      --crs <CRS>
          CRS of a GIS point file that does not declare one, such as `EPSG:28992`. A GeoPackage declares its own
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
      --memory-budget <SIZE>
          Memory the analysis may use for its searches, such as `2GB`. Selects the low-memory mode, which works through the request in blocks and gives the same result
  -h, --help
          Print help
```

#### `netweevil analyze accessibility` { #netweevil-analyze-accessibility }

```text
Count the destinations of each category that origins reach within time thresholds

Usage: netweevil analyze accessibility [OPTIONS] --dataset <DATASET> --profile <PROFILE> --origins <ORIGINS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --origins <ORIGINS>
          Origin point set: a request document (JSON, YAML), a CSV table, or a GIS point file (GeoPackage, GeoJSON, GeoParquet)
      --destination <DESTINATIONS>
          Destination category as `category=path` to a point set, in the same formats. Repeat it for each category
      --origins-layer <LAYER>
          Layer of the origins file, for a GeoPackage with more than one
      --destinations-layer <LAYER>
          Layer of the destination files, for GeoPackages with more than one
      --id-column <COLUMN>
          Attribute with the ids of the points of a GIS point file. Without it the ids are the feature ids, the `fid` or `id` attribute, or the row numbers
      --crs <CRS>
          CRS of a GIS point file that does not declare one, such as `EPSG:28992`. A GeoPackage declares its own
      --thresholds-s <THRESHOLDS_S>
          Travel time thresholds in seconds, separated by commas [default: 300 600 900 1200]
      --max-travel-time-s <MAX_TRAVEL_TIME_S>
          Longest travel time in seconds to search from each origin [default: 1200]
      --impedance <IMPEDANCE>
          What the thresholds bound. With `money` or `generalized-cost` the thresholds and the longest travel time are in that unit [default: travel-time] [possible values: travel-time, money, generalized-cost]
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
      --memory-budget <SIZE>
          Memory the analysis may use for its searches, such as `2GB`. Selects the low-memory mode, which works through the request in blocks and gives the same result
  -h, --help
          Print help
```

#### `netweevil analyze service-area` { #netweevil-analyze-service-area }

```text
Find the network that origins reach within a time or distance limit

Usage: netweevil analyze service-area [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>
          Request file (JSON or YAML)
      --origins <ORIGINS>
          Point file with the origins (GeoPackage, GeoJSON, GeoParquet, CSV, or a point-set document). They replace the origins of the request
      --origins-layer <LAYER>
          Layer of the origins file, for a GeoPackage with more than one
      --id-column <COLUMN>
          Attribute with the ids of the points of a GIS point file. Without it the ids are the feature ids, the `fid` or `id` attribute, or the row numbers
      --crs <CRS>
          CRS of a GIS point file that does not declare one, such as `EPSG:28992`. A GeoPackage declares its own
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
      --memory-budget <SIZE>
          Memory the analysis may use for its searches, such as `2GB`. Selects the low-memory mode, which works through the request in blocks and gives the same result
  -h, --help
          Print help
```

#### `netweevil analyze service-area-sequence` { #netweevil-analyze-service-area-sequence }

```text
Calculate one service area for each departure time in a series

Usage: netweevil analyze service-area-sequence [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>
          Request file (JSON or YAML)
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
  -h, --help
          Print help
```

#### `netweevil analyze betweenness` { #netweevil-analyze-betweenness }

```text
Count how many shortest paths use each edge

Usage: netweevil analyze betweenness [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>
          Request file (JSON or YAML)
      --departure-time <DEPARTURE_TIME>
          Override the request departure time (RFC 3339)
      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --holiday-calendar <HOLIDAY_CALENDAR>
          Replace the request holidays with a local holiday calendar (JSON/YAML)
      --overlay <OVERLAYS>
          Append a local temporal overlay file (CSV/Parquet); repeatable
      --approximation-epsilon <EPSILON>
          Let time-dependent route searches return a route that costs at most (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the exact search. Applies to routes, OD pairs and matrix cells with a departure time; all other results stay exact
      --cost-model <COST_MODEL>
          Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>
          Result file. The extension selects the format. Omit it to write JSON to the runs directory
  -h, --help
          Print help
```

#### `netweevil analyze scenario-batch` { #netweevil-analyze-scenario-batch }

```text
Route one request under each scenario and compare the results

Usage: netweevil analyze scenario-batch [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>    Id of an imported dataset
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>    Routing profile file (YAML or TOML)
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>    Scenario batch request (JSON or YAML)
      --out <OUT>            Result file (JSON). Omit it to write to the runs directory
  -h, --help                 Print help
```

#### `netweevil analyze resilient-route` { #netweevil-analyze-resilient-route }

```text
Route with closed roads and certainty scores, and find clearly different alternatives

Usage: netweevil analyze resilient-route [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>           Id of an imported dataset
      --output <OUTPUT>             Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>           Routing profile file (YAML or TOML)
      --progress <PROGRESS>         Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>           Request file (JSON or YAML)
      --close <SPEC>                Close a road: `structure:<id>`, `way:<OSM way id>`, `name:<road name or number>` or `point:<lon>,<lat>[,<radius m>]`. Repeat it for more
      --closures <FILE>             File with a closure set (JSON or YAML), as the `closures` field of a request
      --scores <FILE>               File with certainty scores: JSON (a list of entries) or CSV with a `score` column and `way_id`, `structure_id`, `name` or `lon` and `lat`
      --time-per-halving <SECONDS>  Cost (seconds for a fastest profile) that a route accepts to avoid halving its certainty
      --min-score <SCORE>           Do not use ways with a score below this value
      --default-score <SCORE>       Score of a way without an entry
      --routes <N>                  Number of routes, the best one included. Replaces `alternatives.max_routes` of the request
      --out <OUT>                   Result file: `.json` or `.geojson`. Repeat it for both. Without it the JSON result goes to stdout
  -h, --help                        Print help
```

#### `netweevil analyze bottlenecks` { #netweevil-analyze-bottlenecks }

```text
Close each bridge and tunnel of a route in turn and report the extra travel time, for one pair or for many

Usage: netweevil analyze bottlenecks [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>           Id of an imported dataset
      --output <OUTPUT>             Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>           Routing profile file (YAML or TOML)
      --progress <PROGRESS>         Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>           Request file (JSON or YAML)
      --close <SPEC>                Close a road: `structure:<id>`, `way:<OSM way id>`, `name:<road name or number>` or `point:<lon>,<lat>[,<radius m>]`. Repeat it for more
      --closures <FILE>             File with a closure set (JSON or YAML), as the `closures` field of a request
      --scores <FILE>               File with certainty scores: JSON (a list of entries) or CSV with a `score` column and `way_id`, `structure_id`, `name` or `lon` and `lat`
      --time-per-halving <SECONDS>  Cost (seconds for a fastest profile) that a route accepts to avoid halving its certainty
      --min-score <SCORE>           Do not use ways with a score below this value
      --default-score <SCORE>       Score of a way without an entry
      --out <OUT>                   Result file: `.json`, `.csv` or `.geojson`. Repeat it for more than one. Without it the JSON result goes to stdout
  -h, --help                        Print help
```

#### `netweevil analyze structures` { #netweevil-analyze-structures }

```text
List the bridges and tunnels of a network as map features with a status

Usage: netweevil analyze structures [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>           Id of an imported dataset
      --output <OUTPUT>             Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>           Routing profile file (YAML or TOML)
      --progress <PROGRESS>         Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>           Request file (JSON or YAML). Without it: every structure of the network
      --close <SPEC>                Close a road: `structure:<id>`, `way:<OSM way id>`, `name:<road name or number>` or `point:<lon>,<lat>[,<radius m>]`. Repeat it for more
      --closures <FILE>             File with a closure set (JSON or YAML), as the `closures` field of a request
      --scores <FILE>               File with certainty scores: JSON (a list of entries) or CSV with a `score` column and `way_id`, `structure_id`, `name` or `lon` and `lat`
      --time-per-halving <SECONDS>  Cost (seconds for a fastest profile) that a route accepts to avoid halving its certainty
      --min-score <SCORE>           Do not use ways with a score below this value
      --default-score <SCORE>       Score of a way without an entry
      --out <OUT>                   Result file: `.geojson` or `.json`. Repeat it for both. Without it the GeoJSON goes to stdout
  -h, --help                        Print help
```

#### `netweevil analyze transit-route` { #netweevil-analyze-transit-route }

```text
Find a public transit journey in an imported GTFS feed

Usage: netweevil analyze transit-route [OPTIONS] --request <REQUEST>

Options:
      --feed <FEED>
          Id of an imported transit feed, or `catalog:<region>/<name>` for a feed of the catalogue, which is fetched on first use. Repeat it to search several feeds as one network. `catalog:<region>` gives all usable feeds of a region

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set (`transit feed-set save`) in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --realtime <MODE>
          Use live data: the sources of the feed catalogue and of `transit realtime add` are read once [default: off]

          Possible values:
          - off:      The schedule only
          - auto:     Live data where it is in time, else the schedule
          - required: Fail when a feed of the journey has no live data in time

      --keep-duplicates
          Keep every copy of a run that several feeds have. Without it, one copy counts

      --edit <EDIT>
          Timetable edit on top of the feeds, as `<edit>[@<version>][:<variant>]` for a stored one or as `<file>.json[:<variant>]`. Repeat it to stack edits; the first is the lowest. Without a feed the analysis uses the feeds that the edit was made for

      --edit-dataset <DATASET>
          Dataset whose streets and rail tracks the new lines of an edit follow

      --edit-profile <FILE>
          Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --request <REQUEST>
          Transit route request (JSON)

      --street-dataset <STREET_DATASET>
          Street dataset used when the request selects network access/egress

      --street-profile <STREET_PROFILE>
          Foot profile used when the request selects network access/egress

      --indoor-profile <INDOOR_PROFILE>
          Indoor profile for an origin or destination inside an indoor site: a built-in name (`walk`, `wheelchair`, ...) or a JSON object
          
          [default: walk]

      --fares <SOURCE>
          Report the fare of every journey, from this source

          Possible values:
          - auto:    The fare model when given, else GTFS Fares V2, else Fares V1
          - gtfs-v1: `fare_attributes.txt` and `fare_rules.txt`
          - gtfs-v2: `fare_products.txt`, `fare_leg_rules.txt` and `fare_transfer_rules.txt`
          - custom:  The fare model of `--fare-model` or of the request

      --fare-model <FILE>
          Fare model (JSON) to price journeys with instead of the feed's fares

      --fare-objective <OBJECTIVE>
          Search for journeys by cost as well as arrival time

          Possible values:
          - pareto:           Every journey no other beats on arrival, cost and transfers
          - fastest:          Earliest arrival, then lowest cost; inside `--max-cost` when given
          - cheapest:         Lowest cost, then earliest arrival
          - generalized-cost: Lowest cost plus `--value-of-time` times the travel time

      --value-of-time <AMOUNT>
          Money per hour of travel time, for `generalized-cost` and for the balanced journey of a Pareto set

      --max-cost <AMOUNT>
          Highest cost a journey may have (fare plus street costs)

      --out <OUT>
          Result file (JSON). Omit it to write to the runs directory

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil analyze transit-batch` { #netweevil-analyze-transit-batch }

```text
Find a public transit journey for each request in a batch file

Usage: netweevil analyze transit-batch [OPTIONS] --requests <REQUESTS>

Options:
      --feed <FEED>
          Id of an imported transit feed, or `catalog:<region>/<name>` for a feed of the catalogue, which is fetched on first use. Repeat it to search several feeds as one network. `catalog:<region>` gives all usable feeds of a region

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set (`transit feed-set save`) in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --realtime <MODE>
          Use live data: the sources of the feed catalogue and of `transit realtime add` are read once [default: off]

          Possible values:
          - off:      The schedule only
          - auto:     Live data where it is in time, else the schedule
          - required: Fail when a feed of the journey has no live data in time

      --keep-duplicates
          Keep every copy of a run that several feeds have. Without it, one copy counts

      --edit <EDIT>
          Timetable edit on top of the feeds, as `<edit>[@<version>][:<variant>]` for a stored one or as `<file>.json[:<variant>]`. Repeat it to stack edits; the first is the lowest. Without a feed the analysis uses the feeds that the edit was made for

      --edit-dataset <DATASET>
          Dataset whose streets and rail tracks the new lines of an edit follow

      --edit-profile <FILE>
          Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --requests <REQUESTS>
          Transit batch file (JSON) with a `requests` list

      --street-dataset <STREET_DATASET>
          Street dataset used by network access/egress requests in the batch

      --street-profile <STREET_PROFILE>
          Foot profile used by network access/egress requests in the batch

      --fares <SOURCE>
          Report the fare of every journey, from this source

          Possible values:
          - auto:    The fare model when given, else GTFS Fares V2, else Fares V1
          - gtfs-v1: `fare_attributes.txt` and `fare_rules.txt`
          - gtfs-v2: `fare_products.txt`, `fare_leg_rules.txt` and `fare_transfer_rules.txt`
          - custom:  The fare model of `--fare-model` or of the request

      --fare-model <FILE>
          Fare model (JSON) to price journeys with instead of the feed's fares

      --fare-objective <OBJECTIVE>
          Search for journeys by cost as well as arrival time

          Possible values:
          - pareto:           Every journey no other beats on arrival, cost and transfers
          - fastest:          Earliest arrival, then lowest cost; inside `--max-cost` when given
          - cheapest:         Lowest cost, then earliest arrival
          - generalized-cost: Lowest cost plus `--value-of-time` times the travel time

      --value-of-time <AMOUNT>
          Money per hour of travel time, for `generalized-cost` and for the balanced journey of a Pareto set

      --max-cost <AMOUNT>
          Highest cost a journey may have (fare plus street costs)

      --out <OUT>
          Result file (JSON). Omit it to write to the runs directory

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil analyze trip` { #netweevil-analyze-trip }

```text
Put stops in the best visiting order and route the legs

Usage: netweevil analyze trip [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>        Id of an imported dataset
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>        Routing profile file (YAML or TOML)
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>        Trip request (.json, .yml or .yaml)
      --scenario <ID_OR_FILE>    Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)
      --plan <ID_OR_FILE>        Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON
      --cost-model <COST_MODEL>  Route under a cost model file (JSON/YAML): rates, tolls, cost zones and the objective. Replaces the `cost_model` of the request
      --out <OUT>                `.json` writes the full result; `.geojson` writes legs and stops
  -h, --help                     Print help
```

#### `netweevil analyze location-allocation` { #netweevil-analyze-location-allocation }

```text
Choose facility sites for a demand surface over one or more travel modes (p-median, coverage, p-center and related problems)

Usage: netweevil analyze location-allocation [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for every street mode; a mode names a profile by its id and the first is the default

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --feed <FEED>
          Id of an imported transit feed. Repeat it for every feed a transit mode uses. `catalog:<region>/<name>` fetches a feed of the catalogue on first use, and `catalog:<region>` all feeds of a region; a mode then names the feed as `fi_hsl` for `fi/hsl`

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --request <REQUEST>
          Location-allocation request (.json, .yml or .yaml), as the `request` of `POST /v1/location-allocation` or the whole payload. The flags below replace parts of it

      --demand <DEMAND>
          Demand points: CSV with `lon` and `lat` columns (or a `wkt` column of points) and optional `id`, `weight` and `segment` columns, GeoJSON points with those properties, or a GeoPackage point layer as `FILE.gpkg[:LAYER]`. Other numeric columns become weight fields for scenarios

      --demand-layer <DEMAND_LAYER>
          Demand from a stored cell layer

      --demand-column <DEMAND_COLUMN>
          Weight column of `--demand-layer`, or of the `--demand` file in place of `weight`

      --candidates <CANDIDATES>
          Candidate sites: CSV, GeoJSON points or a GeoPackage point layer (`FILE.gpkg[:LAYER]`) with optional `id`, `role`, `capacity`, `fixed_cost` and `attractiveness` columns

      --candidates-layer <CANDIDATES_LAYER>
          Candidate sites from the cells of a stored layer

      --candidates-from-demand
          Every demand location is a candidate site

      --candidates-grid <METRES>
          Candidate sites on a grid of this spacing (metres) over the demand

      --candidates-h3 <RESOLUTION>
          Candidate sites at the centres of H3 cells of this resolution over the demand

      --mode <NAME[:CUTOFF_S]>
          Travel mode as `NAME[:CUTOFF_S]`, where NAME is the id of a `--profile` (a street mode) or of a `--feed` (a transit mode, which needs `--datetime`). `FEED+FEED` is one transit mode over several feeds. Repeat it; replaces the modes of the request

      --realtime <MODE>
          Live data in the transit modes given by `--mode` [default: off]

          Possible values:
          - off:      The schedule only
          - auto:     Live data where it is in time, else the schedule
          - required: Fail when a feed of the journey has no live data in time

      --edit <EDIT>
          Timetable edit of the transit modes given by `--mode`, as `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`; repeatable, the lowest first

      --datetime <DATETIME>
          Deadline (demand travels to the facility) or departure of transit modes given by `--mode`, as local `YYYY-MM-DDTHH:MM:SS`

      --problem <PROBLEM>
          Problem to solve; replaces the objective of the request

          Possible values:
          - p-median:     Minimize the weighted impedance to the nearest facility
          - max-coverage: Maximize the demand within `--coverage`
          - p-center:     Minimize the largest impedance to the nearest facility
          - set-cover:    The fewest facilities that put all demand within `--coverage`

      --coverage <IMPEDANCE>
          Coverage threshold on the impedance (seconds for time) of `max-coverage` and `set-cover`

      --facilities <FACILITIES>
          Facilities to choose, required ones included

      --direction <DIRECTION>
          Who travels

          Possible values:
          - to-facility:   Demand travels to the facility
          - from-facility: The facility serves the demand

      --scenario <SCENARIO>
          Scenario written to a `.geojson` or `.csv` result and to `--store-layer`; the base problem when absent

      --network-scenario <ID_OR_FILE>
          Run on the street network of a planner scenario: the id of a stored one, or a scenario file (JSON/YAML). (`--scenario` names a scenario of the demand.)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --store-layer <STORE_LAYER>
          Store the allocation as this cell layer. Needs demand from cells

      --out <OUT>
          Result file. `.json` writes the full result, `.geojson` the chosen sites and allocation lines, `.csv` one allocation row per demand point, `.gpkg` the sites, allocation, demand and candidates layers. Omit it to write JSON to the runs directory

      --table <TABLE>
          The one table a `.geojson`, `.csv` or `.gpkg` `--out` holds

          Possible values:
          - sites:      Chosen sites with their load and catchment
          - allocation: One line per demand point, to the site that serves it
          - demand:     Demand points with their weight and service
          - candidates: Every candidate site and whether it was chosen

      --write <TABLE=FILE>
          Another result file as `TABLE=FILE`, where TABLE is `sites`, `allocation`, `demand` or `candidates` and FILE ends in `.geojson`, `.csv` or `.gpkg`. Repeat it

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil analyze vrp` { #netweevil-analyze-vrp }

```text
Plan routes for a fleet of vehicles that serve jobs and shipments (capacities, time windows, pickup and delivery, reloads)

Usage: netweevil analyze vrp [OPTIONS]

Options:
      --dataset <DATASET>
          Id of an imported dataset. Not needed for a benchmark instance, nor for a VROOM problem that has its own matrices

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for every profile a vehicle type uses; a type names a profile by its id and the first is the default

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --request <REQUEST>
          The problem: a vehicle routing request (.json, .yml or .yaml), as the `request` of `POST /v1/vrp` or the whole payload; a VROOM problem (.json); a VRPLIB instance (.vrp); or a Solomon instance (.txt). The flags below replace parts of a request

      --input-format <INPUT_FORMAT>
          Format of `--request`. `auto` tells by the file name and content

          Possible values:
          - auto:      By extension and content
          - netweevil: A NetWeevil vehicle routing request
          - vroom:     A VROOM problem
          - vrplib:    A VRPLIB/TSPLIB instance
          - solomon:   A Solomon instance
          
          [default: auto]

      --fleet <FLEET>
          Fleet file (.json, .yml or .yaml) with `depots`, `vehicle_types` and `vehicles`; replaces the fleet of the request. `h3 dispatch --fleet` reads the same file

      --jobs <JOBS>
          Jobs: CSV with `lon`, `lat` and optional `id`, `delivery`, `pickup`, `service_s`, `earliest_s`, `latest_s`, `prize` and `group` columns, or GeoJSON points with those properties. Replaces the jobs of the request

      --jobs-layer <JOBS_LAYER>
          Jobs from the cells of a stored layer; replaces the job layers of the request

      --jobs-column <JOBS_COLUMN>
          Column of `--jobs-layer` with the amount to deliver

      --minimize <MINIMIZE>
          What a leg costs; replaces the objective of the request
          
          [possible values: time, distance, money, generalized, cost]

      --departure-time <DEPARTURE_TIME>
          Instant that is second 0 of the plan (RFC 3339). Travel times are those of this instant where the API has traffic; the CLI loads no traffic and uses the travel times of the profile

      --time-limit <SECONDS>
          Wall-clock limit of the search in seconds

      --max-iterations <MAX_ITERATIONS>
          Iteration limit of the search, per thread

      --seed <SEED>
          Seed of the search

      --threads <THREADS>
          Search threads. Default: the processors of the machine, at most 16

      --geometry
          Route every leg again and store the path of each route

      --round <ROUND>
          How a benchmark instance turns coordinates into distances

          Possible values:
          - exact:   Full precision
          - nearest: Nearest integer, as CVRPLIB does for the X instances
          - dimacs:  Truncated to one decimal, as DIMACS does for Solomon and Gehring-Homberger instances
          
          [default: exact]

      --initial-solution <INITIAL_SOLUTION>
          Routes to start from, for a benchmark instance: a CVRPLIB solution (.sol), a CSV of stops (.csv) or a VROOM solution (.json)

      --store-layer <STORE_LAYER>
          Store the plan as this cell layer. Needs jobs from a cell layer

      --export-problem <FILE>
          Also write the problem that was solved, with its matrices: a VRPLIB instance (.vrp) or a Solomon instance (.txt)

      --output-format <OUTPUT_FORMAT>
          Format of the result. Default: by the extension of `--out` (.json, .geojson, .csv, .sol), else `json`

          Possible values:
          - json:    The full result
          - vroom:   A VROOM solution
          - geojson: Routes, stops and unassigned jobs as features
          - csv:     One row per stop
          - sol:     A CVRPLIB solution

      --out <OUT>
          Result file. Omit it to write to the runs directory

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil analyze indoor-route` { #netweevil-analyze-indoor-route }

```text
Route inside an imported indoor site

Usage: netweevil analyze indoor-route [OPTIONS] --request <REQUEST>

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --request <REQUEST>    Indoor route request (JSON or YAML)
      --out <OUT>            Result file: `.json` writes the result, `.geojson` one feature per segment. Omit it to write JSON to the runs directory
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil analyze door-to-door` { #netweevil-analyze-door-to-door }

```text
Route from a street point or an indoor point to another, through the best pair of site entrances

Usage: netweevil analyze door-to-door [OPTIONS] --dataset <DATASET> --profile <PROFILE> --request <REQUEST>

Options:
      --dataset <DATASET>    Id of an imported street dataset
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>    Street routing profile file (YAML or TOML), compiled for the dataset
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --request <REQUEST>    Door-to-door request (JSON or YAML)
      --out <OUT>            Result file: `.json` writes the result, `.geojson` one feature per leg. Omit it to write JSON to the runs directory
  -h, --help                 Print help
```

### `netweevil scenario` { #netweevil-scenario }

```text
Store, check, share and convert scenarios, parts and plans

Usage: netweevil scenario [OPTIONS] <COMMAND>

Commands:
  list     List the stored parts, scenarios, plans and edit logs
  show     Print a stored document
  save     Store a part, scenario or plan file as a new version
  delete   Delete all versions of a document
  export   Write a document and everything it uses to one file
  import   Store the documents of an exported file
  check    Compare a document with a dataset, for example after an update
  resolve  Show which edges a scenario, or each scenario of a plan, changes
  convert  Make a planner document from an overlay, a scenario batch, a study, a simulation scenario or a GTFS editor scenario
  help     Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario list` { #netweevil-scenario-list }

```text
List the stored parts, scenarios, plans and edit logs

Usage: netweevil scenario list [OPTIONS]

Options:
      --kind <KIND>          Only documents of this kind [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario show` { #netweevil-scenario-show }

```text
Print a stored document

Usage: netweevil scenario show [OPTIONS] <ID>

Arguments:
  <ID>  Id of the document (`id` or `id@version`)

Options:
      --kind <KIND>          [default: scenario] [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario save` { #netweevil-scenario-save }

```text
Store a part, scenario or plan file as a new version

Usage: netweevil scenario save [OPTIONS] <FILE>

Arguments:
  <FILE>  Document (JSON/YAML) with its `schema`

Options:
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new document
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --author <AUTHOR>
          Name of the person who saves this version
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --comment <COMMENT>
          Reason for this version
      --dataset <DATASET>
          Dataset that the document belongs to, with `--profile`. Edge ids in the document can then follow an update of the dataset
      --profile <PROFILE>
          Routing profile file that loads with `--dataset`
  -h, --help
          Print help
```

#### `netweevil scenario delete` { #netweevil-scenario-delete }

```text
Delete all versions of a document

Usage: netweevil scenario delete [OPTIONS] <ID>

Arguments:
  <ID>  Id of the document

Options:
      --kind <KIND>          [default: scenario] [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --force                Delete it although other documents use it
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario export` { #netweevil-scenario-export }

```text
Write a document and everything it uses to one file

Usage: netweevil scenario export [OPTIONS] --out <OUT> <ID>

Arguments:
  <ID>  Id of the document (`id` or `id@version`)

Options:
      --kind <KIND>          [default: scenario] [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --out <OUT>            Bundle file (JSON)
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario import` { #netweevil-scenario-import }

```text
Store the documents of an exported file

Usage: netweevil scenario import [OPTIONS] <FILE>

Arguments:
  <FILE>  Bundle file that `scenario export` wrote

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil scenario check` { #netweevil-scenario-check }

```text
Compare a document with a dataset, for example after an update

Usage: netweevil scenario check [OPTIONS] --dataset <DATASET> --profile <PROFILE> <DOCUMENT>

Arguments:
  <DOCUMENT>  Id of a stored document, or a file

Options:
      --kind <KIND>          [default: scenario] [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --dataset <DATASET>    Id of an imported dataset
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --profile <PROFILE>    Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --migrate              Store new versions with the edge ids of the dataset
      --out <OUT>            Report (JSON). Omit it to print the report
  -h, --help                 Print help
```

#### `netweevil scenario resolve` { #netweevil-scenario-resolve }

```text
Show which edges a scenario, or each scenario of a plan, changes

Usage: netweevil scenario resolve [OPTIONS] --dataset <DATASET> --profile <PROFILE> <DOCUMENT>

Arguments:
  <DOCUMENT>  Id of a stored document, or a file

Options:
      --kind <KIND>          `scenario` or `plan` [default: scenario] [possible values: part, scenario, plan, edits]
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --dataset <DATASET>    Id of an imported dataset
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --profile <PROFILE>    Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --edges                List the ids of the changed edges
  -h, --help                 Print help
```

#### `netweevil scenario convert` { #netweevil-scenario-convert }

```text
Make a planner document from an overlay, a scenario batch, a study, a simulation scenario or a GTFS editor scenario

Usage: netweevil scenario convert [OPTIONS] --out <OUT> <FILE>

Arguments:
  <FILE>  Overlay file, `scenario-batch` request, `experiment` study, simulation scenario or GTFS editor scenario

Options:
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --variant <VARIANTS>       A simulation scenario that becomes a scenario of the plan, with what it changes of the first file. Repeat it for more
      --profile-id <PROFILE_ID>  Profile id for the analyses of a scenario batch
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --out <OUT>                Planner document (JSON)
  -h, --help                     Print help
```

### `netweevil plan` { #netweevil-plan }

```text
Compare the scenarios of a plan over its analyses

Usage: netweevil plan [OPTIONS] <COMMAND>

Commands:
  run     Run the analyses of a plan for the baseline and each scenario
  report  Make one HTML report from the results of a plan
  export  Write the differences or indicators of a plan result as a table
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil plan run` { #netweevil-plan-run }

```text
Run the analyses of a plan for the baseline and each scenario

Usage: netweevil plan run [OPTIONS] --dataset <DATASET> --profile <PROFILE> [PLAN]

Arguments:
  [PLAN]  Id of a stored plan, or a plan file (JSON/YAML)

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --resume <RUN_ID>
          Go on with a run that stopped: the name of its directory in `.netweevil/runs`. Analyses and simulations that are done stay
      --dataset <DATASET>
          Id of an imported dataset
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --traffic <TRAFFIC>
          Id of an imported traffic set
      --transit-feed <FEED>
          Imported transit feed that the transit analyses of the plan use. Repeat it for more
      --analysis <ANALYSIS>
          Run this analysis in place of those of the plan: the path of an endpoint without `/v1/`, such as `matrix`
      --request <REQUEST>
          Request body (JSON/YAML) of `--analysis`
      --report <REPORT>
          Report (HTML) of all analyses of the run
      --out <OUT>
          Directory for a copy of each result and its exports
      --export <EXPORT>
          Format to write to `--out` besides JSON: geojson, gpkg, csv, parquet or arrow. Repeat it for more
      --max-differences <MAX_DIFFERENCES>
          Items that differ to list for each scenario [default: 1000]
  -h, --help
          Print help
```

#### `netweevil plan report` { #netweevil-plan-report }

```text
Make one HTML report from the results of a plan

Usage: netweevil plan report [OPTIONS] --out <OUT> <RESULTS>...

Arguments:
  <RESULTS>...  Result files (JSON) of `plan run` or of an analysis with `--plan`

Options:
      --out <OUT>            Report file (HTML)
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil plan export` { #netweevil-plan-export }

```text
Write the differences or indicators of a plan result as a table

Usage: netweevil plan export [OPTIONS] --out <OUT> <RESULT>

Arguments:
  <RESULT>
          Result file (JSON) of `plan run` or of an analysis with `--plan`

Options:
      --out <OUT>
          Output file: `.geojson`, `.gpkg`, `.csv`, `.parquet`, `.arrow` or `.html`. GeoJSON and GeoPackage hold both tables

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --table <TABLE>
          Table for a format that holds one

          Possible values:
          - differences: One row for each item that differs
          - indicators:  One row for each indicator and scenario
          
          [default: differences]

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil edits` { #netweevil-edits }

```text
Change the street network, with undo, history and change files

Usage: netweevil edits [OPTIONS] <COMMAND>

Commands:
  change   Add operations to a log, which starts with the first ones
  undo     Take back the last change
  redo     Put back the change that the last undo took away
  goto     Return to an earlier state of a log
  name     Give a state of a log a name
  history  List the changes of a log, the newest first
  show     Print the operations that hold in a state of a log
  compare  Compare two states of a log: edges, nodes and turns that were added, removed or changed
  export   Write a state of a log as an OSM change file or as GeoJSON
  import   Read an OSM change file or GeoJSON into a log
  apply    Put the edits of a log into the dataset itself
  help     Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil edits change` { #netweevil-edits-change }

```text
Add operations to a log, which starts with the first ones

Usage: netweevil edits change [OPTIONS] --dataset <DATASET> --profile <PROFILE> --operations <OPERATIONS> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
      --operations <OPERATIONS>
          Operations (JSON/YAML): a list, or a document with `operations`
  -h, --help
          Print help
```

#### `netweevil edits undo` { #netweevil-edits-undo }

```text
Take back the last change

Usage: netweevil edits undo [OPTIONS] --dataset <DATASET> --profile <PROFILE> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
  -h, --help
          Print help
```

#### `netweevil edits redo` { #netweevil-edits-redo }

```text
Put back the change that the last undo took away

Usage: netweevil edits redo [OPTIONS] --dataset <DATASET> --profile <PROFILE> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
  -h, --help
          Print help
```

#### `netweevil edits goto` { #netweevil-edits-goto }

```text
Return to an earlier state of a log

Usage: netweevil edits goto [OPTIONS] --dataset <DATASET> --profile <PROFILE> --state <STATE> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
      --state <STATE>
          Version of the log or the name of a state
  -h, --help
          Print help
```

#### `netweevil edits name` { #netweevil-edits-name }

```text
Give a state of a log a name

Usage: netweevil edits name [OPTIONS] --dataset <DATASET> --profile <PROFILE> --name <NAME> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
      --name <NAME>
          The name: letters, digits, `-`, `_` and `.`, not a number
      --state <STATE>
          Version of the log or the name of a state. Omit it for the current state
  -h, --help
          Print help
```

#### `netweevil edits history` { #netweevil-edits-history }

```text
List the changes of a log, the newest first

Usage: netweevil edits history [OPTIONS] <ID>

Arguments:
  <ID>  Id of the edit log

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil edits show` { #netweevil-edits-show }

```text
Print the operations that hold in a state of a log

Usage: netweevil edits show [OPTIONS] <ID>

Arguments:
  <ID>  Id of the edit log

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --state <STATE>        Version of the log or the name of a state. Omit it for the current state
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil edits compare` { #netweevil-edits-compare }

```text
Compare two states of a log: edges, nodes and turns that were added, removed or changed

Usage: netweevil edits compare [OPTIONS] --dataset <DATASET> --profile <PROFILE> <ID>

Arguments:
  <ID>  Id of the edit log

Options:
      --dataset <DATASET>    Id of an imported dataset
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>    Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --from <FROM>          Version, name, or `base` for the dataset without edits [default: base]
      --to <TO>              Version or name. Omit it for the current state
      --out <OUT>            Report: `.json`, or `.geojson` for a map. Omit it to print the counts
  -h, --help                 Print help
```

#### `netweevil edits export` { #netweevil-edits-export }

```text
Write a state of a log as an OSM change file or as GeoJSON

Usage: netweevil edits export [OPTIONS] --dataset <DATASET> --profile <PROFILE> --out <OUT> <ID>

Arguments:
  <ID>  Id of the edit log

Options:
      --dataset <DATASET>    Id of an imported dataset
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>    Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --state <STATE>        Version or name. Omit it for the current state
      --out <OUT>            `.osc` for an OSM change file, `.geojson` or `.json` for GeoJSON
  -h, --help                 Print help
```

#### `netweevil edits import` { #netweevil-edits-import }

```text
Read an OSM change file or GeoJSON into a log

Usage: netweevil edits import [OPTIONS] --dataset <DATASET> --profile <PROFILE> --file <FILE> <ID>

Arguments:
  <ID>  Id of the edit log. A new id starts a log

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --expected-version <EXPECTED_VERSION>
          Fail when another version than this one is the newest; 0 for a new log
      --author <AUTHOR>
          Name of the person who makes the change
      --comment <COMMENT>
          Reason for the change
      --dry-run
          Check the change and print what it does, but store nothing
      --file <FILE>
          `.osc` change file, or `.geojson` or `.json` with features
  -h, --help
          Print help
```

#### `netweevil edits apply` { #netweevil-edits-apply }

```text
Put the edits of a log into the dataset itself.

The dataset is updated with an OSM change file. Its state before is kept: `dataset states` lists the states and `dataset restore` brings one back.

Usage: netweevil edits apply [OPTIONS] --dataset <DATASET> --profile <PROFILE> <ID>

Arguments:
  <ID>
          Id of the edit log

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML). Repeat it for more profiles; the first is the default

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --author <AUTHOR>
          Name of the person who applies the edits

      --partial
          Leave out the edits that OSM data cannot hold, such as costs

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil experiment` { #netweevil-experiment }

```text
Run reproducible study files

Usage: netweevil experiment [OPTIONS] <COMMAND>

Commands:
  run   Run every scenario in a study file and write a summary
  help  Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil experiment run` { #netweevil-experiment-run }

```text
Run every scenario in a study file and write a summary

Usage: netweevil experiment run [OPTIONS] <STUDY>

Arguments:
  <STUDY>  Study file (YAML or TOML). Paths in the file are relative to it

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

### `netweevil simulate` { #netweevil-simulate }

```text
Validate and run agent-based traffic simulations

Usage: netweevil simulate [OPTIONS] <COMMAND>

Commands:
  validate   Validate a simulation scenario file without running it
  run        Run an agent-based traffic simulation scenario
  export     Write exports from the result file of an earlier run
  compare    Compare the result files of two runs and print the deltas
  calibrate  Scale the demand of a scenario until the run matches link counts
  help       Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil simulate validate` { #netweevil-simulate-validate }

```text
Validate a simulation scenario file without running it

Usage: netweevil simulate validate [OPTIONS] <SCENARIO>

Arguments:
  <SCENARIO>  Scenario file (YAML, TOML or JSON)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil simulate run` { #netweevil-simulate-run }

```text
Run an agent-based traffic simulation scenario

Usage: netweevil simulate run [OPTIONS] --dataset <DATASET> <SCENARIO>

Arguments:
  <SCENARIO>
          Simulation scenario file (YAML/TOML/JSON)

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILES>
          Profile files; every fleet's profile_id must resolve to one of these (compile them first with `netweevil profile compile`)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --scenario <ID_OR_FILE>
          Run on the network of a scenario: the id (`id` or `id@version`) of a stored one, or a scenario file (JSON/YAML)

      --plan <ID_OR_FILE>
          Run the baseline and each scenario of a plan and compare them: the id of a stored plan, or a plan file (JSON/YAML). Writes JSON

      --seeds <COUNT_OR_LIST>
          Run several seeds and report the spread: a number of seeds, or a list such as `1,2,3`

      --keep-results
          With `--scenario`, `--plan` or `--seeds`: also write the full result of every run

      --engine <ENGINE>
          Engine of the run; the scenario decides when the flag is absent

          Possible values:
          - tick:  Fixed time steps over all active agents
          - queue: Events on link queues; faster, and needed for link results and assignment

      --trips <TRIPS>
          Trips that replace the demand of a fleet: CSV, MATSim plans or a SUMO route or trip file (.gz is read too)

      --keep-routes
          Keep the routes of the trip file. Without the flag the engine routes each trip

      --od-matrix <OD_MATRIX>
          OD matrix CSV (`origin,destination,trips[,start_s,end_s]` over zone ids) that replaces the demand of a fleet

      --demand-fleet <DEMAND_FLEET>
          Fleet that takes `--trips` or `--od-matrix` (defaults to the first)

      --counts <COUNTS>
          Observed link counts to compare the run with: CSV, SUMO edge data or MATSim events

      --export <EXPORTS>
          Files to write next to the result. Repeat the flag for more than one

          Possible values:
          - links-csv:        Flow, density, speed, queue and travel time per link and interval (queue engine)
          - links-geojson:    One line per link with totals and the slowest interval (queue engine)
          - trajectories-csv: One row per agent and edge with entry and exit time
          - trips-csv:        The trips of the run with the routes that the agents drove
          - counts-csv:       Vehicles that entered each edge per interval
          - matsim-network:   MATSim network.xml of the first fleet
          - matsim-plans:     MATSim plans with the driven routes
          - matsim-events:    MATSim events.xml.gz
          - sumo-network:     SUMO plain node and edge files for netconvert
          - sumo-routes:      SUMO routes with the driven edges
          - sumo-trips:       SUMO trips between the endpoints
          - sumo-edge-data:   SUMO edge data (meandata) per interval
          - sumo-fcd:         SUMO floating car data from the frames
          - traffic:          Simulated speeds as a traffic source for `traffic import`

      --crs <CRS>
          Coordinates of MATSim files: `utm` (the zone of the dataset), `wgs84`, or the EPSG code of a UTM zone
          
          [default: utm]

      --export-interval-s <EXPORT_INTERVAL_S>
          Interval in seconds of the counts, SUMO edge data and traffic exports
          
          [default: 900]

      --timezone <TIMEZONE>
          IANA time zone of the traffic export. Time 0 of the run is midnight
          
          [default: UTC]

      --summary-only
          Write the result without trajectories and frames

      --out-dir <OUT_DIR>
          Output directory (defaults to .netweevil/runs)

      --temporal-geojson
          Also write a temporal GeoJSON of agent frames for the QGIS temporal controller

      --min-traversals <MIN_TRAVERSALS>
          Minimum traversals for an edge to appear in the busy-segments output
          
          [default: 1]

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil simulate export` { #netweevil-simulate-export }

```text
Write exports from the result file of an earlier run

Usage: netweevil simulate export [OPTIONS] --dataset <DATASET> <RESULT>

Arguments:
  <RESULT>
          Result file of `simulate run` (`simulation-<id>-result.json`)

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILES>
          Profile files; every fleet's profile_id must resolve to one of these (compile them first with `netweevil profile compile`)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --export <EXPORTS>
          Files to write next to the result. Repeat the flag for more than one

          Possible values:
          - links-csv:        Flow, density, speed, queue and travel time per link and interval (queue engine)
          - links-geojson:    One line per link with totals and the slowest interval (queue engine)
          - trajectories-csv: One row per agent and edge with entry and exit time
          - trips-csv:        The trips of the run with the routes that the agents drove
          - counts-csv:       Vehicles that entered each edge per interval
          - matsim-network:   MATSim network.xml of the first fleet
          - matsim-plans:     MATSim plans with the driven routes
          - matsim-events:    MATSim events.xml.gz
          - sumo-network:     SUMO plain node and edge files for netconvert
          - sumo-routes:      SUMO routes with the driven edges
          - sumo-trips:       SUMO trips between the endpoints
          - sumo-edge-data:   SUMO edge data (meandata) per interval
          - sumo-fcd:         SUMO floating car data from the frames
          - traffic:          Simulated speeds as a traffic source for `traffic import`

      --crs <CRS>
          Coordinates of MATSim files: `utm` (the zone of the dataset), `wgs84`, or the EPSG code of a UTM zone
          
          [default: utm]

      --export-interval-s <EXPORT_INTERVAL_S>
          Interval in seconds of the counts, SUMO edge data and traffic exports
          
          [default: 900]

      --timezone <TIMEZONE>
          IANA time zone of the traffic export. Time 0 of the run is midnight
          
          [default: UTC]

      --out-dir <OUT_DIR>
          Output directory (defaults to the directory of the result)

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil simulate compare` { #netweevil-simulate-compare }

```text
Compare the result files of two runs and print the deltas

Usage: netweevil simulate compare [OPTIONS] <BASE> <OTHER>

Arguments:
  <BASE>   Result file of the base run
  <OTHER>  Result file of the run to compare with the base

Options:
      --out <OUT>            Write the comparison as JSON
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --edges <EDGES>        Edges with the largest change in traversals to list in the JSON [default: 200]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil simulate calibrate` { #netweevil-simulate-calibrate }

```text
Scale the demand of a scenario until the run matches link counts

Usage: netweevil simulate calibrate [OPTIONS] --dataset <DATASET> --counts <COUNTS> --out <OUT> <SCENARIO>

Arguments:
  <SCENARIO>
          Scenario file (YAML/TOML/JSON)

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILES>
          Profile files; every fleet's profile_id must resolve to one of these (compile them first with `netweevil profile compile`)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --counts <COUNTS>
          Observed link counts: CSV (`edge_id,start_s,end_s,count`), SUMO edge data, or MATSim events (.xml or .xml.gz)

      --counts-interval-s <COUNTS_INTERVAL_S>
          Interval in seconds for counts that come from MATSim events
          
          [default: 900]

      --iterations <ITERATIONS>
          Largest number of runs
          
          [default: 5]

      --tolerance <TOLERANCE>
          Stop when the demand multiplier of an iteration is this close to 1
          
          [default: 0.02]

      --engine <ENGINE>
          Engine of the runs; the scenario decides when the flag is absent

          Possible values:
          - tick:  Fixed time steps over all active agents
          - queue: Events on link queues; faster, and needed for link results and assignment

      --out <OUT>
          Where to write the scenario with the calibrated demand (JSON)

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil report` { #netweevil-report }

```text
Render reports from run manifests

Usage: netweevil report [OPTIONS] <COMMAND>

Commands:
  render  Render a run manifest as a Markdown or HTML report
  help    Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil report render` { #netweevil-report-render }

```text
Render a run manifest as a Markdown or HTML report

Usage: netweevil report render [OPTIONS] <MANIFEST>

Arguments:
  <MANIFEST>  Run manifest (JSON) of an analysis or simulation run

Options:
      --out <OUT>            Output path. Use `.md` for Markdown or `.html` for HTML. Any other path becomes a directory with both reports and the run files. Omit it to print Markdown
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

### `netweevil cache` { #netweevil-cache }

```text
List and prune compiled profiles and bundle files

Usage: netweevil cache [OPTIONS] <COMMAND>

Commands:
  list   List datasets, compiled profiles and transit feeds in the workspace
  prune  Remove stale compiled profiles and unreferenced bundle files
  help   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil cache list` { #netweevil-cache-list }

```text
List datasets, compiled profiles and transit feeds in the workspace

Usage: netweevil cache list [OPTIONS]

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil cache prune` { #netweevil-cache-prune }

```text
Remove stale compiled profiles and unreferenced bundle files.

A compiled profile is stale when its dataset was removed or re-imported, its bundle is missing or in an old format, or a newer compile of the same profile id exists. Stale profiles recompile on demand. Transit bundles are not touched.

Usage: netweevil cache prune [OPTIONS]

Options:
      --dry-run
          List what would be removed without deleting anything

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil bench` { #netweevil-bench }

```text
Measure routing speed and quality

Usage: netweevil bench [OPTIONS] <COMMAND>

Commands:
  corpus      Write a route corpus with pairs sampled over distance bands
  run         Measure a workload in this process with one shared routing engine
  http        Measure a corpus against a running HTTP routing server
  compare     Compare two benchmark JSON reports of the same corpus
  trip        Measure trip optimization quality and latency on real stop matrices
  transit     Measure transit routes and service areas over one or several feeds
  traffic     Measure bucket customization, live swaps and route latency with traffic
  cost-model  Measure cost model preparation and route and matrix latency under a cost model
  bulk        Measure a bulk workload against a running API through the JSON endpoint and the Arrow endpoint, and compare the values they return
  verify      Check that two engine paths give the same results on a dataset
  help        Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil bench corpus` { #netweevil-bench-corpus }

```text
Write a route corpus with pairs sampled over distance bands.

The same seed gives the same corpus.

Usage: netweevil bench corpus [OPTIONS] --dataset <DATASET> --profile <PROFILE> --out <OUT>

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --count <COUNT>
          Number of routes in the corpus
          
          [default: 1000]

      --seed <SEED>
          Random seed for the sampling
          
          [default: 42]

      --out <OUT>
          Corpus file (CSV)

      --bbox <BBOX>
          Restrict sampling to `min_lon,min_lat,max_lon,max_lat` instead of the full topology bounds

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil bench run` { #netweevil-bench-run }

```text
Measure a workload in this process with one shared routing engine

Usage: netweevil bench run [OPTIONS] --dataset <DATASET> --profile <PROFILE> --corpus <CORPUS>

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --corpus <CORPUS>
          Route corpus (CSV) from `bench corpus`

      --engine <ENGINE>
          Routing engine to measure

          Possible values:
          - accelerated: Use the dataset's CCH acceleration bundle when the profile has one
          - exact:       Ignore the acceleration bundle and search the exact graph
          
          [default: accelerated]

      --concurrency <CONCURRENCY>
          Number of requests that run at the same time
          
          [default: 1]

      --warmup <WARMUP>
          Untimed requests executed before the measured phase
          
          [default: 0]

      --iterations <ITERATIONS>
          Number of passes over the corpus in the measured phase
          
          [default: 1]

      --workload <WORKLOAD>
          Kind of request to measure

          Possible values:
          - route:          Point-to-point routes returning summaries only
          - route-geometry: Point-to-point routes returning full geometry
          - matrix:         One NxN travel-time matrix over the first N corpus origins
          - service-area:   One service area per corpus row, seeded from its origin
          
          [default: route]

      --barebones
          Run the route workloads on the barebones engine of `POST /v1/route/barebones`; `route-geometry` asks for a 6-digit polyline

      --limit <LIMIT>
          Only use the first N corpus rows

      --matrix-size <MATRIX_SIZE>
          Side length of the `matrix` workload
          
          [default: 100]

      --threshold-s <THRESHOLD_S>
          Travel-time cutoff of the `service-area` workload, in seconds
          
          [default: 900]

      --service-area-output <SERVICE_AREA_OUTPUT>
          Output of the `service-area` workload: reachable network segments only, or traced isochrone polygons with geometry

          Possible values:
          - network: Reachable network summary without geometry
          - polygon: Isochrone polygons with geometry
          
          [default: network]

      --json <JSON>
          Write the machine-readable report here

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil bench http` { #netweevil-bench-http }

```text
Measure a corpus against a running HTTP routing server

Usage: netweevil bench http [OPTIONS] --corpus <CORPUS>

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --url <URL>
          Base URL of the routing server
          
          [default: http://127.0.0.1:8080]

      --corpus <CORPUS>
          Route corpus (CSV) from `bench corpus`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --backend <BACKEND>
          API that the server provides

          Possible values:
          - netweevil:           The NetWeevil HTTP API (`POST /v1/route`)
          - netweevil-barebones: The NetWeevil barebones route (`POST /v1/route/barebones`)
          - osrm:                An OSRM `route` service (`GET /route/v1/{profile}/...`)
          - valhalla:            A Valhalla route service (`POST /route`)
          
          [default: netweevil]

      --concurrency <CONCURRENCY>
          Number of requests that run at the same time
          
          [default: 1]

      --warmup <WARMUP>
          Untimed requests executed before the measured phase
          
          [default: 0]

      --iterations <ITERATIONS>
          Number of passes over the corpus in the measured phase
          
          [default: 1]

      --limit <LIMIT>
          Only use the first N corpus rows

      --profile-id <PROFILE_ID>
          `profile_id` sent to the NetWeevil API; omitted means the server default

      --geometry
          Ask the NetWeevil backends for geometry: `full` from `/v1/route`, a 6-digit polyline from `/v1/route/barebones`

      --osrm-profile <OSRM_PROFILE>
          OSRM profile path segment
          
          [default: driving]

      --valhalla-costing <VALHALLA_COSTING>
          Valhalla costing model, such as auto, bicycle, or pedestrian
          
          [default: auto]

      --request-interval-ms <REQUEST_INTERVAL_MS>
          Minimum interval between HTTP request starts; requires --concurrency 1
          
          [default: 0]

      --timeout-s <TIMEOUT_S>
          Per-request timeout in seconds
          
          [default: 300]

      --json <JSON>
          Write the machine-readable report here

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil bench compare` { #netweevil-bench-compare }

```text
Compare two benchmark JSON reports of the same corpus

Usage: netweevil bench compare [OPTIONS] --baseline <BASELINE> --candidate <CANDIDATE>

Options:
      --baseline <BASELINE>    Reference report
      --output <OUTPUT>        Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --candidate <CANDIDATE>  Report being judged against the baseline
      --progress <PROGRESS>    Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                   Print help
```

#### `netweevil bench trip` { #netweevil-bench-trip }

```text
Measure trip optimization quality and latency on real stop matrices

Usage: netweevil bench trip [OPTIONS] --dataset <DATASET> --profile <PROFILE> --corpus <CORPUS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --corpus <CORPUS>
          Stops are the first N corpus origins
      --sizes <SIZES>
          Stop counts to measure, separated by commas [default: 10 50 200 1000]
      --reference-runs <REFERENCE_RUNS>
          Seeded runs, each with `--reference-factor` times the default iterations, whose best order is the reference for large sizes [default: 8]
      --reference-factor <REFERENCE_FACTOR>
          Iteration multiplier of each reference run [default: 5]
      --bound-max-size <BOUND_MAX_SIZE>
          Skip the O(n³) assignment bound above this size [default: 1000]
      --json <JSON>
          Write the machine-readable report here
  -h, --help
          Print help
```

#### `netweevil bench transit` { #netweevil-bench-transit }

```text
Measure transit routes and service areas over one or several feeds

Usage: netweevil bench transit [OPTIONS] --datetime <DATETIME>

Options:
      --feed <FEED>
          Id of an imported transit feed, or `catalog:<region>/<name>` for a feed of the catalogue, which is fetched on first use. Repeat it to search several feeds as one network. `catalog:<region>` gives all usable feeds of a region

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --feed-set <SET>
          Name of a feed set (`transit feed-set save`) in place of `--feed`

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --realtime <MODE>
          Use live data: the sources of the feed catalogue and of `transit realtime add` are read once [default: off]

          Possible values:
          - off:      The schedule only
          - auto:     Live data where it is in time, else the schedule
          - required: Fail when a feed of the journey has no live data in time

      --keep-duplicates
          Keep every copy of a run that several feeds have. Without it, one copy counts

      --edit <EDIT>
          Timetable edit on top of the feeds, as `<edit>[@<version>][:<variant>]` for a stored one or as `<file>.json[:<variant>]`. Repeat it to stack edits; the first is the lowest. Without a feed the analysis uses the feeds that the edit was made for

      --edit-dataset <DATASET>
          Dataset whose streets and rail tracks the new lines of an edit follow

      --edit-profile <FILE>
          Compiled profile for lines that follow streets, or the foot profile of the transfers at new stops; repeatable

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --datetime <DATETIME>
          Local date and time of the requests, such as 2026-12-14T08:00:00

      --count <COUNT>
          Number of routes of each kind
          
          [default: 100]

      --service-areas <SERVICE_AREAS>
          Number of service areas
          
          [default: 20]

      --max-travel-time-s <MAX_TRAVEL_TIME_S>
          Longest journey of a service area in seconds
          
          [default: 3600]

      --search-window-s <SEARCH_WINDOW_S>
          Search window of the routes in seconds
          
          [default: 14400]

      --repeat <REPEAT>
          Runs of each request; the fastest counts
          
          [default: 3]

      --seed <SEED>
          Seed of the requests
          
          [default: 1]

      --json <JSON>
          Write the machine-readable report here

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil bench traffic` { #netweevil-bench-traffic }

```text
Measure bucket customization, live swaps and route latency with traffic

Usage: netweevil bench traffic [OPTIONS] --dataset <DATASET> --profile <PROFILE> --traffic <TRAFFIC> --corpus <CORPUS>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML) of a motorized mode
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --traffic <TRAFFIC>
          Id of an imported historical traffic set
      --corpus <CORPUS>
          Route corpus (CSV) from `bench corpus`
      --departures <DEPARTURES>
          Departures whose buckets are customized and routed [default: 2026-10-05T08:15:00+02:00 2026-10-05T12:30:00+02:00 2026-10-05T17:30:00+02:00 2026-10-04T03:00:00+02:00]
      --live-batches <LIVE_BATCHES>
          Live batch sizes to publish (alternating closures and slowdowns) [default: 1 100 1000]
      --verify-exact
          Compare bucket routes with the exact engine on the same metric
      --time-dependent-routes <TIME_DEPENDENT_ROUTES>
          Corpus routes to time with the exact time-dependent engine [default: 0]
      --passes <PASSES>
          Number of passes over the corpus for each measurement [default: 5]
      --json <JSON>
          Write the machine-readable report here
  -h, --help
          Print help
```

#### `netweevil bench cost-model` { #netweevil-bench-cost-model }

```text
Measure cost model preparation and route and matrix latency under a cost model

Usage: netweevil bench cost-model [OPTIONS] --dataset <DATASET> --profile <PROFILE> --corpus <CORPUS> --cost-model <COST_MODEL>

Options:
      --dataset <DATASET>            Id of an imported dataset
      --output <OUTPUT>              Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>            Routing profile file (YAML or TOML)
      --progress <PROGRESS>          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --corpus <CORPUS>              Route corpus (CSV) from `bench corpus`
      --cost-model <COST_MODEL>      Cost model (JSON or YAML) with inline zones
      --matrix-size <MATRIX_SIZE>    Side length of the matrices, over the first corpus origins and destinations [default: 200]
      --passes <PASSES>              Number of passes over the corpus for each route measurement [default: 3]
      --verify-exact <VERIFY_EXACT>  Compare this many corpus routes under the model with the exact engine on the same metric [default: 0]
      --json <JSON>                  Write the machine-readable report here
  -h, --help                         Print help
```

#### `netweevil bench bulk` { #netweevil-bench-bulk }

```text
Measure a bulk workload against a running API through the JSON endpoint and the Arrow endpoint, and compare the values they return

Usage: netweevil bench bulk [OPTIONS] --corpus <CORPUS> --workload <WORKLOAD>

Options:
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --url <URL>
          Base URL of a running `netweevil api serve`
          
          [default: http://127.0.0.1:8080]

      --corpus <CORPUS>
          Route corpus (CSV) from `bench corpus`; needs at least `size` rows

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --workload <WORKLOAD>
          Kind of request to measure

          Possible values:
          - matrix:       A `size x size` matrix: `/v1/matrix` and `/v1/arrow/matrix`
          - routes:       `size` barebones routes: `/v1/route/barebones/batch` and `/v1/arrow/routes`
          - od:           `size` OD pairs: `/v1/od` and `/v1/arrow/od`
          - service-area: Isochrone polygons of `size` origins: `/v1/service-area` and `/v1/arrow/service-area`

      --size <SIZE>
          Matrix side, pair count or origin count
          
          [default: 1000]

      --backends <BACKENDS>
          Interfaces to measure, in this order within each iteration

          Possible values:
          - json:  The JSON endpoint
          - arrow: The Arrow endpoint
          
          [default: json arrow]

      --iterations <ITERATIONS>
          Measured repetitions; the report gives medians
          
          [default: 3]

      --profile-id <PROFILE_ID>
          `profile_id` sent to the API; omitted means the server default

      --threshold-s <THRESHOLD_S>
          Travel-time limit of the `service-area` workload, in seconds
          
          [default: 600]

      --json <JSON>
          Write the machine-readable report here

  -h, --help
          Print help (see a summary with '-h')
```

#### `netweevil bench verify` { #netweevil-bench-verify }

```text
Check that two engine paths give the same results on a dataset

Usage: netweevil bench verify [OPTIONS] <COMMAND>

Commands:
  sparse-matrix  Compare the sparse cutoff matrix with the dense cost matrix, cell by cell
  timed          Compare time-dependent routes of the default engine with the exhaustive label search, route by route
  static         Compare static routes of the orientation query with one hierarchy search per pair of snap orientations, result by result, and time both
  snap-frame     Compare static routes that snap in the frame of the point with routes that snap in the frame of each edge's tail node (the earlier rule), and the accelerated engine with the exact one. Fails when a route got costlier or the engines disagree
  junction       Compare a dataset imported with `--compact=junction` with the uncompacted import of the same source: junction topology, edge sums, polyline distance, route costs between junctions, routes between coordinates, guidance text and service areas
  help           Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

##### `netweevil bench verify sparse-matrix` { #netweevil-bench-verify-sparse-matrix }

```text
Compare the sparse cutoff matrix with the dense cost matrix, cell by cell

Usage: netweevil bench verify sparse-matrix [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>
          Id of an imported dataset
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>
          Routing profile file (YAML or TOML)
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --rows <ROWS>
          Number of row points (the streamed side) [default: 20000]
      --columns <COLUMNS>
          Number of column points (the indexed side) [default: 500]
      --max-time-s <MAX_TIME_S>
          Keep pairs whose best path takes at most this long, in seconds
      --max-cost <MAX_COST>
          Keep pairs whose optimized cost is at most this
      --max-distance-m <MAX_DISTANCE_M>
          Keep pairs whose best path is at most this long, in metres
      --columns-are-origins
          Route from the columns to the rows instead of from the rows to the columns
      --jitter-m <JITTER_M>
          Largest distance of a sampled point from its network node, in metres [default: 150]
      --seed <SEED>
          Seed of the point sample [default: 1]
      --show <SHOW>
          Print at most this many differing pairs [default: 20]
      --json <JSON>
          Write the machine-readable report here
  -h, --help
          Print help
```

##### `netweevil bench verify timed` { #netweevil-bench-verify-timed }

```text
Compare time-dependent routes of the default engine with the exhaustive label search, route by route

Usage: netweevil bench verify timed [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>
          Id of an imported dataset

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --profile <PROFILE>
          Routing profile file (YAML or TOML)

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --traffic <TRAFFIC>
          Id of an imported historical traffic set, for the traffic variants

      --corpus <CORPUS>
          Route corpora (CSV) from `bench corpus`; may be given several times

      --random <RANDOM>
          Number of random pairs added to the corpus rows
          
          [default: 1000]

      --conditional-share <CONDITIONAL_SHARE>
          Share of the random pairs that start next to an edge with a schedule or at a time-conditional turn restriction of the dataset
          
          [default: 0.3]

      --min-distance-m <MIN_DISTANCE_M>
          Shortest straight-line distance of a random pair, in metres
          
          [default: 100]

      --max-distance-m <MAX_DISTANCE_M>
          Longest straight-line distance of a pair, in metres. Corpus rows beyond it are skipped: the exhaustive search of a long route takes minutes
          
          [default: 3000]

      --departures <DEPARTURES>
          Departures; each pair takes one in turn
          
          [default: 2026-10-05T08:15:00+02:00 2026-10-05T12:30:00+02:00 2026-10-05T17:30:00+02:00 2026-10-04T03:00:00+02:00 2026-10-03T22:45:00+02:00]

      --variants <VARIANTS>
          Request kinds; each pair takes one in turn. The default is every kind the inputs allow

          Possible values:
          - plain:           Only `departure_time`: the schedules and conditional restrictions of the dataset apply
          - closure:         A scenario that closes features of the static route for a window around the departure
          - blocked:         A scenario that closes features of the static route for good
          - slow:            A scenario that slows features of the static route down
          - holiday:         The departure date as a public holiday
          - traffic:         Traffic speeds integrated along every edge (needs `--traffic`)
          - traffic-closure: `traffic` together with `closure`

      --seed <SEED>
          Seed of the random pairs and of the scenarios
          
          [default: 1]

      --concurrency <CONCURRENCY>
          Number of threads
          
          [default: 4]

      --tolerance <TOLERANCE>
          Largest accepted relative difference of the generalized cost
          
          [default: 0.000000001]

      --only <ONLY>
          Run only the requests with these ids, as a report names them

      --show <SHOW>
          Print at most this many differing routes
          
          [default: 20]

      --json <JSON>
          Write the machine-readable report here

  -h, --help
          Print help (see a summary with '-h')
```

##### `netweevil bench verify static` { #netweevil-bench-verify-static }

```text
Compare static routes of the orientation query with one hierarchy search per pair of snap orientations, result by result, and time both

Usage: netweevil bench verify static [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>          Id of an imported dataset
      --output <OUTPUT>            Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>          Routing profile file (YAML or TOML)
      --progress <PROGRESS>        Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --corpus <CORPUS>            Route corpora (CSV) from `bench corpus`; may be given several times
      --random <RANDOM>            Number of random pairs added to the corpus rows. Both ends are points near uniformly sampled network nodes [default: 3000]
      --jitter-m <JITTER_M>        Largest distance of a random point from its network node, in metres [default: 30]
      --seed <SEED>                Seed of the random pairs [default: 1]
      --repetitions <REPETITIONS>  Timed passes over all pairs per engine path, after the pass that compares the results. The passes of the two paths alternate [default: 5]
      --show <SHOW>                Print at most this many differing routes [default: 10]
      --json <JSON>                Write the report as JSON to this path
  -h, --help                       Print help
```

##### `netweevil bench verify snap-frame` { #netweevil-bench-verify-snap-frame }

```text
Compare static routes that snap in the frame of the point with routes that snap in the frame of each edge's tail node (the earlier rule), and the accelerated engine with the exact one. Fails when a route got costlier or the engines disagree

Usage: netweevil bench verify snap-frame [OPTIONS] --dataset <DATASET> --profile <PROFILE>

Options:
      --dataset <DATASET>        Id of an imported dataset
      --output <OUTPUT>          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --profile <PROFILE>        Routing profile file (YAML or TOML)
      --progress <PROGRESS>      Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --corpus <CORPUS>          Route corpora (CSV) from `bench corpus`; may be given several times
      --random <RANDOM>          Number of random pairs added to the corpus rows [default: 2000]
      --jitter-m <JITTER_M>      Largest distance of a random point from its network node, in metres [default: 30]
      --seed <SEED>              Seed of the random pairs [default: 1]
      --noise-cost <NOISE_COST>  Cost differences up to this count as equal. The two frames place a snapped point millimetres apart, which changes the cost of the first and last edge by that share [default: 0.01]
      --show <SHOW>              Print at most this many routes per group [default: 10]
      --json <JSON>              Write the report as JSON to this path
  -h, --help                     Print help
```

##### `netweevil bench verify junction` { #netweevil-bench-verify-junction }

```text
Compare a dataset imported with `--compact=junction` with the uncompacted import of the same source: junction topology, edge sums, polyline distance, route costs between junctions, routes between coordinates, guidance text and service areas

Usage: netweevil bench verify junction [OPTIONS] --dataset <DATASET> --reference <REFERENCE> --profile <PROFILE>

Options:
      --dataset <DATASET>
          Id of the dataset imported with `--compact=junction`
      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --reference <REFERENCE>
          Id of the uncompacted import of the same source
      --profile <PROFILE>
          Routing profile file (YAML or TOML), compiled on both datasets
      --corpus <CORPUS>
          Route corpora (CSV) from `bench corpus`; may be given several times. Their rows are routed between coordinates
      --random <RANDOM>
          Number of random pairs of junctions, and of random pairs of coordinates [default: 2000]
      --jitter-m <JITTER_M>
          Largest distance of a random coordinate from its junction, in metres [default: 30]
      --seed <SEED>
          Seed of the random pairs [default: 1]
      --guidance <GUIDANCE>
          Number of junction pairs whose guidance text is compared [default: 200]
      --service-areas <SERVICE_AREAS>
          Number of junctions whose service area is compared [default: 20]
      --service-area-s <SERVICE_AREA_S>
          Travel time limit of the service areas, in seconds [default: 300]
      --noise-cost <NOISE_COST>
          Cost differences between junctions up to this count as equal, on top of the rounding of the search. The engine searches on weights in units of 1/1024, so a route of `n` edges is within `n / 2048` of the cheapest; the two datasets give routes of different edge counts [default: 0.01]
      --show <SHOW>
          Print at most this many examples per group [default: 5]
      --json <JSON>
          Write the report as JSON to this path
  -h, --help
          Print help
```

### `netweevil api` { #netweevil-api }

```text
Run the HTTP API server

Usage: netweevil api [OPTIONS] <COMMAND>

Commands:
  serve  Start the HTTP API and the web console
  help   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil api serve` { #netweevil-api-serve }

```text
Start the HTTP API and the web console.

Without a dataset, the API starts in setup mode.

Usage: netweevil api serve [OPTIONS]

Options:
      --dataset <DATASET>
          Dataset to load. Without it the selection saved in `.netweevil/workspace.json` is used, or the API starts in setup mode

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --default-profile <DEFAULT_PROFILE>
          Routing profile file that requests use when they name no profile

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --bind <BIND>
          Address and port to listen on
          
          [default: 127.0.0.1:8080]

      --profile <PROFILES>
          Additional routing profile file to load; repeatable

      --transit-feed <TRANSIT_FEEDS>
          Id of an imported transit feed to load, `catalog:<region>/<name>` for a feed of the catalogue, or `catalog:<region>` for all feeds of a region; repeatable

      --traffic <TRAFFIC>
          Historical traffic set (`netweevil traffic import`) for departure times; live updates work without one

      --offline
          Never use the network: a `catalog:` feed must be in the workspace, or its file must be downloaded already

      --transit-realtime [<SECONDS>]
          Poll the GTFS Realtime sources of the loaded feeds (`netweevil transit realtime add`), for requests with `realtime`. The value is the number of seconds between two requests to a source, at least 30

      --console-dir <CONSOLE_DIR>
          Built web console (`frontend/dist`) to serve at `/`; auto-detected

      --no-mcp
          Do not serve the MCP endpoint for AI agents at `/mcp`

      --mcp-allow-write
          Offer the MCP tools that change state (imports, activation, traffic updates, layer edits, deletes). Without it MCP is read-only

      --mcp-token <TOKEN>
          Bearer token that MCP requests must send. The default is the environment variable `NETWEEVIL_MCP_TOKEN`. On an address that is not localhost, `/mcp` is served only with a token

      --mcp-allow-origin <ORIGIN>
          Browser origin that may call `/mcp` besides localhost; repeatable

      --mcp-import-dir <DIR>
          Directory outside the workspace from which the MCP import tools may read source files; repeatable

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil mcp` { #netweevil-mcp }

```text
Run the Model Context Protocol (MCP) server for AI agents

Usage: netweevil mcp [OPTIONS] <COMMAND>

Commands:
  serve  Serve the Model Context Protocol on stdin and stdout
  help   Print this message or the help of the given subcommand(s)

Options:
      --output <OUTPUT>      Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --progress <PROGRESS>  Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
  -h, --help                 Print help
```

#### `netweevil mcp serve` { #netweevil-mcp-serve }

```text
Serve the Model Context Protocol on stdin and stdout.

AI agent clients start this command and talk to it over the standard streams. The command answers at once and loads the dataset in the background. Logs go to stderr. Without `--dataset` it uses the selection saved in `.netweevil/workspace.json`. The HTTP form of the same server is the `/mcp` endpoint of `netweevil api serve`.

Usage: netweevil mcp serve [OPTIONS]

Options:
      --dataset <DATASET>
          Dataset to load. Without it the selection saved in `.netweevil/workspace.json` is used

      --output <OUTPUT>
          Output on stdout: `text`, or `json` for one JSON document when the command ends
          
          [default: text]
          [possible values: text, json]

      --default-profile <DEFAULT_PROFILE>
          Routing profile file that tools use when a call names no profile

      --progress <PROGRESS>
          Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
          
          [default: auto]
          [possible values: auto, on, off]

      --profile <PROFILES>
          Additional routing profile file to load; repeatable

      --transit-feed <TRANSIT_FEEDS>
          Id of an imported transit feed to load; repeatable

      --traffic <TRAFFIC>
          Historical traffic set for departure times

      --workspace <DIR>
          Workspace directory (the one that holds `.netweevil/`). The default is the current directory. Use it when the client cannot set the working directory of the command

      --allow-write
          Offer the tools that change state (imports, activation, traffic updates, layer edits, deletes). Without it the server is read-only

      --import-dir <DIR>
          Directory outside the workspace from which the import tools may read source files; repeatable

      --response-chars <CHARS>
          Target size of one tool response in characters (about 4 characters per token). Tools shorten lists to stay near it
          
          [default: 16000]

  -h, --help
          Print help (see a summary with '-h')
```

### `netweevil bootstrap` { #netweevil-bootstrap }

```text
Start the API and web console in setup mode for a new workspace

Usage: netweevil bootstrap [OPTIONS]

Options:
      --bind <BIND>                Address and port to listen on [default: 127.0.0.1:8080]
      --output <OUTPUT>            Output on stdout: `text`, or `json` for one JSON document when the command ends [default: text] [possible values: text, json]
      --console-dir <CONSOLE_DIR>  Built web console (`frontend/dist`) to serve at `/`; the copy embedded in this binary is used when present
      --progress <PROGRESS>        Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always [default: auto] [possible values: auto, on, off]
      --no-open                    Do not open the console in the default browser
  -h, --help                       Print help
```

