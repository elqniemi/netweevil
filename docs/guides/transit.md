# Transit

This guide shows how to import a GTFS feed and plan door-to-door public
transport journeys. A journey has three parts:

1. an access leg from the origin to a stop;
2. one or more transit rides, with transfers between them;
3. an egress leg from the last stop to the destination.

The guide also covers journeys over several feeds, live data, transit service
areas, stop bindings, network transfer tables, service-day time rules and GTFS transfer
rules.

```mermaid
flowchart LR
    O((Origin)) -->|access leg: walk, bicycle or car| S1[Boarding stop]
    S1 -->|transit ride| S2[Transfer stop]
    S2 -->|transfer walk: straight line or transfer table| S3[Next boarding stop]
    S3 -->|transit ride| S4[Alighting stop]
    S4 -->|egress leg: walk, bicycle or car| D((Destination))
```

## Prerequisites

- A GTFS archive (zip) or a directory of GTFS text files. `agency.txt` must
  have a valid IANA `agency_timezone`.
- For network access, egress or transfers: an imported street dataset and a
  compiled foot profile. See [Datasets](datasets.md).

!!! tip
    NetWeevil knows the addresses of about 2,300 public timetables.
    `netweevil transit fetch fi/hsl --import` downloads and imports one, and
    `--feed catalog:fi/hsl` uses one directly. See
    [Transit feed catalogue](transit-catalogue.md).

## Import a GTFS feed

1. Choose the first service date and the number of service days.
2. Run the import:

    ```bash
    cargo run -p netweevil-cli -- transit import \
      datasets/gtfs-openov-nl.zip \
      --name openov_nl_2026_05 \
      --service-start 2026-05-09 \
      --service-days 7
    ```

3. Check the feed with `netweevil transit list`.

| Flag | Default | Meaning |
| --- | --- | --- |
| `<SOURCE>` | required | GTFS zip archive or directory |
| `--name` | required | Id of the new feed |
| `--timetable` | `connections` | How the timetable is stored: `connections` or `patterns`. See [Choose a timetable layout](#choose-a-timetable-layout) |
| `--service-start` | required | First service date (`YYYY-MM-DD`). Optional with `--timetable patterns` |
| `--service-days` | 7 | Number of service days to import. With `--timetable patterns`: the rest of the calendar |
| `--stop-bindings` | none | JSON or CSV stop binding table, applied before the bundle is written |
| `--realtime` | off | Keep the details that [live data](#live-data) needs |

The import accepts a UTF-8 BOM and stop times after 24:00. It interpolates
blank intermediate stop times when the trip has timed endpoints.

!!! note
    Re-import feeds after an upgrade that changes the transit bundle schema.
    The reader rejects unsupported schemas. Re-importing a feed replaces its
    bundle and removes its registered transfer tables.

The console import endpoint is `POST /v1/workspace/transit/import` with
`{source, name, service_start, service_days, timetable}`. `source` is the name of a file
in `.netweevil/uploads/`. The endpoint starts a job.

The import reads the tables of the zip row by row and keeps the timetable in
a packed form, so the memory it takes follows the trips of the chosen service
days and not the size of the text. Measured on Linux with 16 threads: a feed
of the Netherlands (275.6 MB zip, 1.2 GB of `stop_times.txt`, 13.7 million
departures in 7 days) imports in 11 s with a peak of 745 MB.

### Choose a timetable layout

The default layout, `connections`, has one record for each ride between two
stops on each service date. All records are in memory. Its size grows with
the number of service days. It supports every feature.

The layout `patterns` groups the trips that call at the same stops. It has
each trip one time, with a set of the dates on which the trip runs. The
router reads the timetable in place from the file, so the operating system
loads only the parts that queries use. Use it when the feed is very large,
when you need a long calendar, or when memory is small.

```bash
netweevil transit import datasets/gtfs-nl.zip \
  --name nl_year \
  --timetable patterns
```

Without `--service-start`, the import takes the whole calendar, up to 1,100
days. A longer calendar gives an error; set a window for it. The region and
filter options work with both layouts. The API field is `timetable`. In the
console, the transit step of Setup has the list "Service days".

Both layouts use the same rules for boarding, slack, transfers, service days
and street legs. They find the same arrival time (the same departure time
for arrive-by). Both layouts break ties by choosing fewer transfers.
If the number of transfers also matches, a depart-after search prefers
the shorter street leg to the destination. An arrive-by search prefers
the shorter street leg from the origin. For example, if staying on the
bus for one more minute saves exactly one minute of walking, a depart-after
search keeps you on the bus. A transfer that gets you there earlier still wins.

| Feature | `connections` | `patterns` |
| --- | --- | --- |
| Depart-after and arrive-by routes, transit directions | Yes | Yes |
| Straight-line and network street legs, indoor ends | Yes | Yes |
| Stop bindings and network transfer tables | Yes | Yes |
| GTFS transfer rules, frequencies, time zones | Yes | Yes |
| Service areas of stops and street isochrones | Yes | Yes |
| `returns.include_stop_segments` of a service area | Yes | No |
| `alternatives.max_routes` above 1 | Yes | No |
| Fares and cost-aware search | Yes | No |
| `min_transit_leg_duration_s` and `min_transit_leg_distance_m` | Yes | No |
| Location-allocation with a transit mode | Yes | No |
| Several feeds in one request, live data | Yes | No |
| Base feed of a GTFS editor scenario, stop patterns of a route | Yes | No |

A request for a feature without support gives an error that names the
feature. `returns.include_stop_segments` is `true` by default in a service
area; set it to `false` for a feed in the `patterns` layout.

The numbers below are for the national feed of the Netherlands (1.2 GB of
stop times, a calendar of 369 days) on a 16-thread computer with 64 GB of
memory. The queries are 1,000 random requests at random times of day.

| | `connections`, 7 days | `patterns`, 7 days | `connections`, 369 days | `patterns`, 369 days |
| --- | --- | --- | --- | --- |
| Import time | 25 s | 6.6 s | 181 s | 8.4 s |
| Highest memory of the import | 2.8 GB | 0.23 GB | 25.4 GB | 0.28 GB |
| Timetable file | 220 MB | 106 MB | 434 MB | 149 MB |
| Load time | 2.2 s | below 1 ms | 57 s | below 1 ms |
| Highest memory of the load | 1.4 GB | 8 MB | 30.8 GB | 8 MB |
| Process memory after the queries | 0.78 GB | 8 MB | 19.4 GB | 8 MB |
| Mapped file pages after the queries | 6 MB | 45 MB | 6 MB | 70 MB |
| Depart-after query, median and mean | 1.9 ms, 6.3 ms | 0.5 ms, 2.4 ms | 4.5 ms, 10.4 ms | 0.7 ms, 3.4 ms |
| Depart-after query, 95th percentile | 25 ms | 12 ms | 44 ms | 18 ms |
| Arrive-by query, median and mean | 4.9 ms, 9.6 ms | 0.5 ms, 2.4 ms | not measured | 0.7 ms, 3.8 ms |
| Arrive-by query, 95th percentile | 38 ms | 12 ms | not measured | 19 ms |

The queries of `connections` with 369 days are 3,000 requests of the same
kind. The operating system can drop mapped file pages when other programs
need memory. The memory of `connections` is about 4.4 GB for 56 days and
7.9 GB for 112 days. A computer with 8 GB of memory cannot import 56 days in
that layout.

All numbers of `connections` in this section are from before the import read
the tables row by row and before a loaded timetable took less memory. The
import of 7 days now takes the 11 s and 745 MB given above. The other numbers
were not measured again; the memory is lower now.

### Import a part of a feed

A national feed is much larger than the street dataset of one province. The
import can keep only the trips that call in a region. The filter reads the
GTFS files as streams and holds ids in memory, so the cost of the import
follows the size of the region and not the size of the feed.

```bash
netweevil transit import datasets/gtfs-nl.zip \
  --name ovapi_groningen \
  --service-start 2026-12-14 \
  --clip-dataset groningen
```

Give one region:

| Flag | API field | Region |
| --- | --- | --- |
| `--clip-dataset <DATASET>` | `clip.dataset` | The area of an imported street dataset: the grid cells that hold nodes of the dataset |
| `--clip-admin-area <AREA>` | `clip.admin_area` | With the dataset: only its nodes in this country or state (`NL`, `NL-GR` or a name). The dataset must have administrative areas |
| `--bbox <W,S,E,N>` | `clip.bbox` | A box in degrees |
| `--polygon <FILE>` | `clip.polygon` | The `Polygon` and `MultiPolygon` geometry of a GeoJSON file. The API takes the GeoJSON object |

These options change what the region keeps:

| Flag | API field | Default | Meaning |
| --- | --- | --- | --- |
| `--buffer-m` | `clip.buffer_m` | 2000 | Margin around the region in metres. A stop is in the region when it is in the area or at most this far from it |
| `--trips` | `clip.trips` | `touching` | Which stop times of a trip stay. See below |
| `--outside-stops` | `clip.outside_stops` | 1 | With `touching`: calls kept outside the region on each side of a trip |
| `--agency` | `clip.agencies` | all | `agency_id` to keep. Repeat the flag |
| `--route-type` | `clip.route_types` | all | GTFS `route_type` to keep. Repeat the flag |
| `--route` | `clip.routes` | all | `route_id` to keep. Repeat the flag |

The filters work together and also work without a region. The service window
of the import is always a filter: trips of services that do not run in the
window are not read. An id that the feed does not have is an error.

The cell of a dataset region is 250 m, or a quarter of the margin when that
is larger. The edge of the region is exact to one cell.

A trip stays when one or more of its calls are at a stop in the region.
`--trips` sets which of its stop times stay:

| Policy | Stop times kept |
| --- | --- |
| `touching` | From the first call in the region to the last call in the region. Calls outside the region between those two stay, so a trip that leaves the region and comes back is one trip. `--outside-stops` more calls stay on each side |
| `inside` | Only the calls in the region. A trip that leaves the region and comes back runs directly between the two calls on each side of the gap, with the times of the feed |
| `whole` | All calls of the trip |

A trip with fewer than two kept calls is dropped. A shortened trip gets new
`stop_sequence` values from 1. Its arrival and departure times do not change.
When the feed has blank times that the import interpolates, the filter
writes the interpolated times to the kept calls, so the times are those of
the full feed.

Journeys between two points in the region are the journeys of the full feed
when all their rides and transfers are at kept calls. With `touching` and
one call outside, a journey that changes vehicles at the first stop outside
the region stays possible. A journey that rides to a stop farther outside
the region and comes back on another trip is not possible. Use a larger
margin, more `--outside-stops`, or `--trips whole` when such journeys
matter. `whole` keeps all rides of the trips that call in the region, but
not trips that run only outside the region.

The filter keeps the other tables consistent with the kept stop times:

- Stops: the stops of kept stop times, their parent stations, and the
  entrances, nodes and boarding areas of kept stations. Pathways stay when
  both ends stay. Levels stay when a kept stop uses them.
- Routes, agencies, `calendar.txt` and `calendar_dates.txt`: the rows that
  kept trips use. Services of `timeframes.txt` stay. With a service window,
  calendar rows are cut to the window.
- Shapes: the shapes of kept trips. The shape of shortened trips is cut to
  the kept calls, with one more point on each side. The filter uses
  `shape_dist_traveled` when the stop times and the shape have it, and the
  stop positions otherwise. A shape that an unshortened trip uses stays
  whole.
- Transfers: rows whose stops, routes and trips all stay.
- Frequencies: rows of kept trips. When a trip loses its first calls, the
  start and end time move by the running time to the first kept call.
- Fares V1: rules of dropped routes and of zones without a kept stop go. A
  fare goes when it had rules and lost them all, or when its agency goes.
- Fares V2: `stop_areas.txt` and `route_networks.txt` rows of kept stops and
  routes. An area that loses all its stops and a network that loses all its
  routes go, with the leg rules that name them and the transfer rules of
  leg groups that lose all their rules. Fare products stay.
- `translations.txt` and `attributions.txt`: rows of kept records. Rows for
  stop times get the new `stop_sequence`.
- `feed_info.txt`: the feed dates are cut to the service window.
- `block_id` does not change. The vehicle of a block still serves the kept
  calls in the same order.

The import prints the rows read and kept of each file. The job result of the
API has the same numbers in `clip`. `examples/api/transit_import_clip.json`
is a request body. In the console, the transit step of Setup has the box
"Keep only the area of dataset", on by default when a dataset is loaded. The
margin and the trip policy are under Advanced.

### Write a filtered GTFS file

`netweevil transit clip` writes the filtered feed as a GTFS zip file for use
in other software. It takes the same region and filter flags.

```bash
netweevil transit clip datasets/gtfs-nl.zip \
  --out datasets/gtfs-groningen.zip \
  --bbox 6.1,52.8,7.3,53.6 \
  --service-start 2026-12-14 --service-days 14
```

Without `--service-start`, all service dates stay. With it, only services
that run in the window stay, and the calendars and the feed dates are cut to
the window. Files that the filter does not know are copied unchanged.
Optional files that keep no row are left out. `--json` prints the report as
JSON.

`stop_times.txt` is read one time when the rows of each trip are together in
the file. When they are not, the filter reads the file two times and says so
in the report.

## Plan a journey

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- analyze transit-route \
      --feed openov_nl_2026_05 \
      --request examples/requests/transit_openov_groningen.json \
      --out .netweevil/runs/example-transit-route.json
    ```

    `analyze transit-batch --requests <file>` runs a JSON file with a
    `requests` list of transit route requests.

=== "HTTP"

    1. Load the feed at startup:

        ```bash
        cargo run -p netweevil-cli -- api serve \
          --dataset groningen_2026_05 \
          --default-profile examples/profiles/car_research_v1.yml \
          --transit-feed openov_nl_2026_05 \
          --bind 127.0.0.1:8080
        ```

    2. Send `{feed_id, pedestrian_profile_id?, access_profile_id?,
       egress_profile_id?, request}` to `POST /v1/transit-route`.

[Journeys over several feeds](#journeys-over-several-feeds) and
[live data](#live-data) have their own parts below.

`GET /v1/service` reports each loaded feed with its bound-stop count and its
available transfer profile ids.

### Request fields

| Field | Default | Meaning |
| --- | --- | --- |
| `route_id` | required | Identifier of the result |
| `origin`, `destination` | required | `{id, lon, lat, z?}` |
| `time.datetime` | required | Departure time, or arrival deadline with `arrive_by` |
| `time.arrive_by` | `false` | Plans backward from a deadline |
| `time.search_window_s` | 3600 | Length of the search window |
| `modes` | defaults | See [Mode options](#mode-options) |
| `returns.include_geometry` | `false` | Includes leg geometry |
| `returns.walking_geometry` | `straight_line` | `straight_line` or `network` |
| `returns.include_stops` | `false` | Includes stops |
| `returns.include_stop_segments` | `false` | Includes the segments between stops |
| `alternatives.max_routes` | 1 | Number of journeys |
| `alternatives.max_time_ratio` | 1.5 | Largest travel time relative to the best journey |
| `alternatives.max_extra_time_s` | none | Largest extra travel time |
| `fares` | none | Prices the journeys. See [Fares and cost-aware journeys](#fares-and-cost-aware-journeys) |

The API envelope selects profiles explicitly with `pedestrian_profile_id`,
`access_profile_id` and `egress_profile_id`. The pedestrian profile must use
the `foot` mode. Without it, the API uses the first loaded foot profile.

### Mode options

| Field | Default | Meaning |
| --- | --- | --- |
| `access`, `egress` | `["walk"]` | `walk`, `bicycle` or `car` |
| `mixed_access_egress` | `false` | Allows different access and egress lists |
| `transit` | all except `air` and `other` | `tram`, `subway`, `rail`, `bus`, `ferry`, `cable_car`, `gondola`, `funicular`, `coach`, `air`, `other` |
| `walk_speed_kph` | 4.8 | Walking speed |
| `bicycle_speed_kph` | 15 | Cycling speed |
| `car_access_speed_kph` | 25 | Car speed |
| `max_access_distance_m`, `max_egress_distance_m` | 1,000 | Walking limits |
| `max_bicycle_access_distance_m`, `max_bicycle_egress_distance_m` | 5,000 | Cycling limits |
| `max_car_access_distance_m`, `max_car_egress_distance_m` | 15,000 | Car limits |
| `max_endpoint_snap_distance_m` | 50 | Largest horizontal gap from an endpoint to its street attachment |
| `max_transfer_distance_m` | 500 | Radius of straight-line transfers |
| `transfer_profile_id` | none | Selects a network transfer table |
| `board_slack_s` | 30 | Time to board |
| `transfer_slack_s` | 120 | Extra time at each transfer |
| `max_transfers` | 4 | Largest number of transfers |
| `min_transit_leg_duration_s` | 0 | Shortest transit ride |
| `min_transit_leg_distance_m` | 0 | Shortest transit ride distance |
| `street_access` | `straight_line` | `straight_line` or `network` |

`max_endpoint_snap_distance_m` is independent of the radius that finds
candidate stops. A larger access distance does not permit a distant street
attachment.

## Access and egress legs

The first and last miles can use `walk`, `bicycle` or `car`. Each mode has
its own speed and distance limits.

By default, the access and egress mode lists must match. To plan an
asymmetric journey, set `modes.mixed_access_egress: true`. An example is to
cycle to the station and walk from the final stop. See
`examples/requests/transit_bike_access_groningen.json`.

### Straight-line and network legs

With `street_access: "straight_line"` (default), the engine prices access and
egress legs as straight-line distance over the mode speed.

With `street_access: "network"`, the engine uses street-network paths:

- The API resolves a loaded street profile for each access mode. Walking
  needs a foot profile.
- Each candidate stop must receive a routed network path. A missing engine, a
  disconnected pair, an inaccessible paid area or a missing profile removes
  that candidate.
- If no candidate remains, the journey is unreachable.

!!! warning
    Network mode never substitutes straight-line time. Select
    `street_access: "straight_line"` when you want geometric legs.

On the CLI, pass both `--street-dataset` and `--street-profile` when any
request selects network access:

```bash
netweevil analyze transit-route \
  --feed hk_example_mtr \
  --request path/to/network-access-request.json \
  --street-dataset hk_pedestrian_3d \
  --street-profile examples/profiles/pedestrian_multilayer.yml

netweevil analyze transit-batch \
  --feed hk_example_mtr \
  --requests path/to/network-access-batch.json \
  --street-dataset hk_pedestrian_3d \
  --street-profile examples/profiles/pedestrian_multilayer.yml
```

!!! note
    The CLI network estimator uses a foot profile. It accepts walk-only
    `modes.access` and `modes.egress`. Bicycle or car network legs on the CLI
    fail with an error. They are not priced as walking. Requests with
    `straight_line` do not need the street flags.

An endpoint can carry `z`. Network access and egress then use a one-metre
height window around that height.

### Indoor origins and destinations

An endpoint can be inside an [indoor site](indoor-routing.md): give
`site_id` with `lon`, `lat` and `level`, or with `poi`, or with `space`.
A point with a `level` and no `site_id` is in the site that contains it.
Indoor endpoints need `street_access: "network"`.

```json
"origin": {"id": "room-1.14", "site_id": "demo", "poi": "1.14"}
```

The service routes from the point to the 8 site entrances with the least
indoor time. For each stop it takes the entrance with the least indoor time
plus street time from the entrance to the stop. The itinerary then has an
`indoor` leg before the `access` leg (or after the `egress` leg). The indoor
leg has the site, the entrance and the indoor route in
`network_path.indoor`. `summary.indoor_time_s` gives the indoor time; it is
not part of `access_egress_time_s`.

The API takes the indoor profile in `indoor.profile` (default `walk`) next
to `request`. The CLI takes `--indoor-profile` on `analyze transit-route`:

```bash
netweevil analyze transit-route --feed groningen_gtfs \
  --request examples/indoor/transit_indoor_request.json \
  --street-dataset groningen \
  --street-profile examples/profiles/pedestrian_research_v1.yml \
  --indoor-profile wheelchair
```

`analyze transit-batch` does not accept indoor endpoints.

## Depart-after and arrive-by searches

Transit routes and transit service areas plan in both directions:

- With `time.arrive_by: false`, the scan finds the earliest arrival after
  `time.datetime`. `search_window_s` limits how long after that time a trip
  can depart.
- With `time.arrive_by: true`, the scan finds the latest departure that
  reaches the destination by `time.datetime`. `search_window_s` limits how
  long before that deadline a trip can arrive.

For a Groningen example, use
`examples/requests/transit_bernoulliplein_nettelbosje.json` with the
pedestrian street profile. In the timetable for Friday 18 December 2026,
leaving at 08:22 and walking to Station Noord catches bus 1. Taking bus 10
for one stop and changing to that same bus 1 gains no time. Staying on
bus 1 to Nijenborgh instead of getting off at Aletta Jacobshal saves a
minute of walking for this destination at the same arrival time.

The arrive-by scan is the mirror of the depart-after scan. It reads the same
connection arrays. Board slack, transfer slack, `max_transfers`, mode filters,
minimum leg constraints, access and egress pricing, stop bindings and
transfer tables all apply in the same way. Transfer tables are directed. The
reverse scan uses the transfers that end at a stop. Thus a passage priced
only from A to B is never used from B to A.

An arrive-by route returns legs in forward order with scheduled timestamps:

- `summary.departure_s` is the latest possible departure.
- `summary.arrival_s` is the arrival at or before the deadline.
- The access leg ends at the first boarding.
- Each transfer walk starts one transfer slack after the previous alighting.

Journeys that cannot meet the deadline are `unreachable`. The QGIS transit
and service-area tabs show the same option as an **Arrive by** checkbox.

Each dated or frequency departure has its own `run_index`. Transit legs
return it with the public trip id. Thus two vehicles that use the same GTFS
trip are not treated as one vehicle. Pickup and drop-off are allowed only at
regular scheduled stops. GTFS types `1`, `2` and `3` are excluded. The engine
does not model service arranged by phone or with the driver.

Straight-line transfers include each stop within `max_transfer_distance_m`.
The prepared router caches that adjacency for the active radius.

## Fares and cost-aware journeys

A request without `fares` is planned and returned exactly as before. A
request with `fares` gets the fare of every returned journey in
`summary.fare`. The journeys do not change unless `fares.optimize` is set.

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- analyze transit-route \
      --feed openov_nl_2026_05 \
      --request examples/requests/transit_fares_groningen.json
    ```

    `--fares <auto|gtfs-v1|gtfs-v2|custom>`, `--fare-model <file>`,
    `--fare-objective <pareto|fastest|cheapest|generalized-cost>`,
    `--value-of-time <amount>` and `--max-cost <amount>` add fares to any
    request. They override the same fields of the request. `analyze
    transit-batch` takes the same flags.

=== "HTTP"

    Put the `fares` object in the `request` of `POST /v1/transit-route`:

    ```json
    {"fares": {"source": "auto", "optimize": {"objective": "pareto"}}}
    ```

### Fare data

`transit import` reads these GTFS files when the feed has them. Feeds imported
before fares existed still load. Import a feed again to add its fares.

| Source | Files | What is applied |
| --- | --- | --- |
| `gtfs_v1` | `fare_attributes.txt`, `fare_rules.txt` | Price, currency, `transfers`, `transfer_duration`, `agency_id`, and rules by `route_id`, `origin_id`, `destination_id` and `contains_id` |
| `gtfs_v2` | `fare_products.txt`, `fare_leg_rules.txt`, `fare_transfer_rules.txt`, `stop_areas.txt`, `route_networks.txt` or `routes.network_id`, `timeframes.txt`, `rider_categories.txt` | Leg rules by network, areas and timeframes with `rule_priority`; transfer rules with `transfer_count`, `duration_limit`, `duration_limit_type` and `fare_transfer_type`; products by `fare_media_id` and `rider_category_id` |
| `custom` | `fares.model` in the request | See [Request fare models](#request-fare-models) |

`source: auto` uses `fares.model` when present, else Fares V2, else Fares V1.
`fare_media_id` and `rider_category_id` select Fares V2 products. Without
them the cheapest product of a leg group counts, for the default rider
category of the feed.

The fare of a journey is the cheapest way to pay for its rides under the
rules. The rider uses a transfer rule only when that is cheaper than a new
fare. Note these readings of the GTFS rules:

- Fares V1 tickets are priced from the zone of the first boarding to the zone
  of the last alighting. A transfer continues the ticket and pays the price
  difference. `transfer_duration` runs from the first boarding of the ticket
  to each later boarding.
- A Fares V1 fare with `contains_id` rows applies when the rows name exactly
  the zones the ticket passes through.
- Fares V2 transfer rules apply between two consecutive rides.
  `fare_leg_join_rules.txt` is not read. A transfer through a station is two
  rides.
- A ride that matches no rule is free and sets `complete: false`.
- Rows in a currency other than the main one of the feed are not used.

### Request fare models

`fares.model` prices feeds without fare files, or replaces their fares:

| Field | Meaning |
| --- | --- |
| `currency` | Required |
| `boarding_fare` | Fare of one ride |
| `by_mode`, `by_agency`, `by_route` | Fare of one ride by transit mode, `agency_id` or `route_id`. The route wins over the agency, the agency over the mode |
| `zone_fares` | `{from_zone?, to_zone?, amount}` rows by `stops.txt` `zone_id`. A matching row replaces the fare of the ride |
| `per_km` | Added per kilometre along the stops of the ride |
| `transfer.window_s` | Rides boarded this long after the first boarding of a ticket continue the ticket |
| `transfer.fare` | Charged for each ride on an existing ticket |
| `transfer.max_transfers` | Rides a ticket covers after the first |
| `transfer.pay_difference` | Also charges what the ride costs more than the dearest ride on the ticket |

`fares.cap` limits the transit fare of one journey. `fares.street` gives the
cost of access and egress legs by street mode as `{flat, per_km, per_min}`,
for example a parking fee or a shared-bicycle rate. Transfer walks are free.

### Fare results

```json
"fare": {
  "currency": "EUR", "fare": 3.4, "total": 3.4, "complete": true,
  "source": "custom",
  "components": [
    {"kind": "fare", "amount": 2.2, "leg_indexes": [1]},
    {"kind": "transfer", "amount": 1.2, "leg_indexes": [3], "transfer_from_leg_index": 1}
  ]
}
```

Each component names the legs it pays for. `fare` is a ticket or fare
product, `transfer` a ride on an earlier ticket, `street` an access or egress
leg, `cap` the reduction of the cap and `unpriced` a ride without a fare.
`total` is `fare` plus `street_cost`.

### Cost-aware search

`fares.optimize` makes the search weigh cost against arrival time. It works
on depart-after requests.

| `objective` | Result |
| --- | --- |
| `pareto` | Every journey that no other journey beats on arrival time, cost and transfers together. The fastest is the result. The others are in `alternatives`, ordered by arrival |
| `fastest` | The earliest arrival, by its cheapest journey. With `max_cost`: the fastest journey inside the budget |
| `cheapest` | The lowest cost, then the earliest arrival |
| `generalized_cost` | The lowest `total + value_of_time * weighted hours` |

The weighted time is riding time, plus `walk_time_factor` times street time,
plus `wait_time_factor` times waiting time, plus `transfer_penalty_s` for each
transfer. `value_of_time` is money per hour. `summary.fare.generalized_cost`
reports the value when the request gives a `value_of_time`.

`summary.fare.roles` marks the `fastest`, `cheapest`, `balanced` and
`fewest_transfers` journeys of a Pareto set. `balanced` is the journey with
the lowest generalized cost. Without `value_of_time` it is the journey with
the lowest sum of arrival time and cost, each scaled to its range in the set.
That choice is a convention, not an optimum.

The search is exact inside these limits:

- It considers journeys that arrive at most `max_extra_time_s` (default 3600)
  after the fastest journey. A cheaper journey that arrives later is not
  found. Raise the limit to find it; the search then takes longer.
- Boardings must fall inside `time.search_window_s`, and `max_transfers`
  applies, as in a plain request.
- `max_journeys` (default 8) limits a Pareto set. Over the limit the journeys
  with a role stay, then the earliest arrivals.
- The search stops after a fixed amount of work, about one second, and
  then returns the journeys it has with a note in `diagnostics`. Fare models
  with `per_km` on large feeds can reach that limit.

Within the limits every objective returns its true optimum: the search keeps
each partial journey that could still lead to a better result, including the
ticket it holds and when that ticket expires. The tests compare it with the
enumeration of all journeys on small timetables.

`fares.optimize` does not combine with `time.arrive_by`, with
`min_transit_leg_duration_s` or `min_transit_leg_distance_m`. The request
fails with an error. `alternatives` is not used: the Pareto set fills
`alternatives`. Fares on a plain arrive-by request work.

A plain request with fares costs the same time as one without. A cost-aware
request takes longer: about 5 to 25 ms on feeds with 600,000 to 860,000
connections for a two-hour window, against about 2 ms for a plain request.

## Journeys over several feeds

One request can search several feeds as one network. A journey can then
change from a line of one feed to a line of another.

=== "CLI"

    ```bash
    netweevil analyze transit-route --feed bus --feed rail \
      --request journey.json --out result.json
    ```

=== "HTTP"

    ```bash
    curl -s -X POST http://127.0.0.1:8080/v1/transit-route \
      -H 'content-type: application/json' \
      --data @examples/api/transit_route_several_feeds.json
    ```

`feed_ids` takes the place of `feed_id` in `POST /v1/transit-route`,
`/v1/transit-directions`, `/v1/transit-service-area` and in a transit mode of
[location-allocation](location-allocation.md#transit-layers). The feeds must
be loaded and have the default timetable layout. The order of the ids has no
effect.

To name the feeds once, save a feed set. Then use `--feed-set north` or
`"feed_set": "north"`:

```bash
netweevil transit feed-set save north --feed bus --feed rail
netweevil transit feed-set list
```

The API has `GET /v1/transit-feed-sets`, and `PUT` and `DELETE
/v1/transit-feed-sets/{set_id}`.

In the result, each leg has `feed_id`, `from_feed_id` and `to_feed_id`, and
each stop has `feed_id`. Ids are the ids of that feed. `result.feeds` lists
the feeds with their imported dates. `in_service: false` means that the
imported dates of the feed do not have the requested time. Import dates that
overlap.

When the feeds have different time zones, give `time.datetime` with an
offset. Without one, the request works only when the time is the same moment
in all the zones.

### Transfers between feeds

Stops of different feeds get a transfer when they are within
`modes.max_transfer_distance_m`. The transfer leg has `link`, the reason:

| `link` | Meaning |
| --- | --- |
| `correction` | Your correction file has the link |
| `same_id` | Both stops have the same shared identifier |
| `same_station` | The stops are in the same station |
| `same_name` | The names are equal and the stops are at most 250 m apart |
| `nearby` | Only the distance |

Import the feeds with `--realtime` to keep the station ids and the shared
identifiers of the stops. Without them more links have the reason
`same_name` or `nearby`.

Look at the links before you rely on them:

```bash
netweevil transit links list --feed bus --feed rail --out links.csv
```

`POST /v1/transit-links` gives the same list. To add a link, set its time or
forbid it, write a correction file. The command replaces all corrections:

```json
{
  "schema_version": 1,
  "links": [
    {"from": {"feed_id": "rail", "stop_id": "platform_2"},
     "to": {"feed_id": "bus", "stop_id": "bay_c"},
     "time_s": 240, "distance_m": 180, "both_ways": true},
    {"from": {"feed_id": "rail", "stop_id": "platform_2"},
     "to": {"feed_id": "bus", "stop_id": "far_side"}, "forbidden": true}
  ]
}
```

```bash
netweevil transit links correct corrections.json
```

`PUT /v1/transit-links/corrections` does the same. A server that runs reads
the file of the CLI when its feeds change or when it starts. A link of a
correction still obeys `max_transfer_distance_m`. Its length is `distance_m`,
or the straight line.

Without a table the walks are straight lines. With a street dataset, route
them once for each pair of feeds, with the same profile as the
[transfer tables](#network-transfer-tables) inside the feeds:

```bash
netweevil transit links build --feed bus --feed rail \
  --dataset groningen --profile examples/profiles/pedestrian_research_v1.yml
```

Then set `modes.transfer_profile_id`. After a new import of one feed, run
the command again: it builds only the pairs of that feed.

### The same line in two feeds

A national feed and a local feed often have the same trips. Of runs with the
same line, stops and times, one copy counts. The copy with more stops stays,
else the one with live data, else the one of the smaller feed.
`result.feeds[].merged_run_count` says how many were left out. Use
`--keep-duplicates` or `"duplicates": "keep"` to search all copies.

### Fares of several feeds

Each ride is priced with the rules of its own feed. A ticket is not valid in
another feed, unless the request has a fare model with
`transfer.across_feeds: true`. `fares.feeds` sets other rules for one feed:

```json
"fares": {
  "feeds": {"rail": {"model": {"currency": "EUR", "boarding_fare": 2.8, "per_km": 0.19}}},
  "currency": "EUR",
  "exchange_rates": {"GBP": 1.15}
}
```

When the feeds have different currencies, `summary.fare.by_currency` has one
amount for each and `fare` is `null`. With `fares.currency` and
`fares.exchange_rates`, all amounts are converted. `fares.optimize`,
`fares.cap` and `fares.street` need one currency.

## Live data

Requests can use GTFS Realtime data: delays, cancelled trips, added trips,
skipped stops and alerts. Vehicle positions are not used, and NetWeevil makes
no predictions of its own.

A feed of the [feed catalogue](transit-catalogue.md#live-data) has its
sources from the catalogue: steps 1 and 2 are then not needed.

1. Import the feed with the details that live data needs. This adds 2 % to
   5 % to the file. In the API the field is `realtime_details: true`.

    ```bash
    netweevil transit import gtfs-bus.zip --name bus \
      --service-start 2026-12-14 --service-days 7 --realtime
    ```

2. Add the addresses of the producer. One feed can have several, for example
   one for trip updates and one for alerts. Use `--header` for a key.

    ```bash
    netweevil transit realtime add bus https://producer.example/tripUpdates.pb \
      --header 'X-Api-Key: ...'
    netweevil transit realtime check bus
    ```

    `check` reads the sources once and prints how many trip updates fit the
    timetable.

3. Use the data. The CLI reads the sources once for each command:

    ```bash
    netweevil analyze transit-route --feed bus --realtime auto \
      --request journey.json --out result.json
    ```

    The API reads them in the background when it runs with
    `--transit-realtime`. The default is every 60 seconds; `--transit-realtime
    30` is the shortest. Then send `"realtime": "auto"`, as in
    `examples/api/transit_route_realtime.json`.

| `realtime` | Meaning |
| --- | --- |
| `off` | The schedule. The default |
| `auto` | Live data of each feed that has some in time, else the schedule |
| `required` | The request fails when a feed of the journey has no live data in time. The status of the API is 503 |

The field works for routes, directions, service areas and
location-allocation, with `arrive_by` or without it.

The times of the journey are the expected ones. The result also has:

- `legs[].realtime`: `status` (`live`, `no_data`, `added` or `replaced`),
  the scheduled times and the delays in seconds;
- `stops[].scheduled_arrival_s` and `scheduled_departure_s`;
- `result.realtime.feeds[]`: if the live data of the feed was used, its time
  and age, or the reason why it was not used;
- `result.realtime.cancellations` and `alerts` for the stops and lines of the
  journey. Service areas do not have them.

```json
"realtime": {
  "mode": "auto", "used": true,
  "feeds": [{"feed_id": "bus", "used": true, "data_time": "2026-12-14T07:58:10Z", "age_s": 41}]
}
```

Data older than 5 minutes is not used. `GET /v1/transit-realtime` shows each
source: the last success, the age of the data, the share of the trip updates
that fit (`match_rate`) and the last error. A low `match_rate` usually means
that the GTFS file and the live data are from different versions of the
timetable. Import the current file.

A feed from an older import loads and works as before. With `realtime:
auto` the reason is then that you must import it again with `--realtime`.

!!! note
    Addresses and headers are in
    `.netweevil/transit-networks/realtime-sources.json`. Only your user can
    read the file. A server reads it when it starts and when its feeds change.

[Transit feeds](../concepts/transit-feeds.md) has the rules for matching,
the rules for delays and the measured cost.

## Time zones and service days

GTFS imports require `agency.txt` with a valid IANA `agency_timezone`. All
agencies in a feed must have the same time zone. Stop time zones do not
change how the engine reads `stop_times.txt`.

The engine converts the timetable of each service day to real instants with
the GTFS rule:

1. Find local noon in the agency time zone.
2. Subtract twelve elapsed hours.
3. Add the GTFS stop time.

Around a daylight-saving change, two service-day origins can be 23 or 25
hours apart. Times above `24:00:00` stay attached to their service day. They
can run past the last imported calendar date.

For example, an Amsterdam trip on 24 October 2026 has stop times `26:15:00`
and `27:15:00`. It departs at `2026-10-25T02:15:00+02:00` and arrives at
`2026-10-25T02:15:00+01:00`. Its travel time is one hour, although the local
clock readings are the same.

### Request times

- Use RFC 3339 datetimes with an explicit UTC offset when possible.
  `2026-03-29T07:59:00+02:00` and `2026-03-29T05:59:00Z` are the same
  instant.
- A datetime without an offset is read in the agency time zone.
- The engine rejects an ambiguous time during an autumn clock change. Supply
  an offset.
- The engine rejects a local time that a spring clock change skips.
- Datetimes have whole-second precision.

These rules apply to depart-after, arrive-by and service-area queries.
Overnight queries can refer to the day after the imported service window.
The engine rejects a query before the time origin of the timetable. To search
earlier, import an earlier service day.

### Returned times

Route and service-area results include `time_context`:

```json
{
  "agency_timezone": "Europe/Amsterdam",
  "time_origin_unix_s": 1792792800
}
```

Each `departure_s` and `arrival_s` is an elapsed UTC-second offset from
`time_origin_unix_s`:

```text
unix_timestamp = time_origin_unix_s + departure_s
```

Durations such as `travel_time_s` are elapsed seconds.

!!! warning
    Do not divide returned times by 86,400 to find a service date. Do not use
    the remainder as a local clock time.

Rust callers can use `TransitTimeContext::datetime(seconds)` to get an
agency-local RFC 3339 datetime with the correct offset.

The origin is the earlier of two instants: local midnight of the first
service day, and its GTFS noon-minus-twelve-hours anchor. This also covers
midnight queries on an autumn transition day whose GTFS anchor is after
midnight. API service metadata and feed manifests show the same time zone and
origin. Exported QGIS and GeoJSON features keep both fields.

The web console shows GTFS departures and arrivals as dates and clock times
in the feed time zone, with the UTC offset at daylight-saving changes.

The time rules follow the
[GTFS schedule reference](https://gtfs.org/documentation/schedule/reference/#field-types)
and the [agency time zone requirement](https://gtfs.org/documentation/schedule/reference/#agencytxt).
Time zone conversion uses the IANA data in
[chrono-tz](https://docs.rs/chrono-tz/latest/chrono_tz/).

The bundle stores each repeated run pattern once, as stops and relative
times. It stores each vehicle run as a pattern and a start time. Loading
restores the exact connection order. A feed with 16 million connections takes
about 16 MB.

## GTFS transfer rules

The import reads `transfers.txt`. Depart-at, arrive-by and service-area
searches apply the rules when the traveller changes vehicles:

| `transfer_type` | Behavior |
| --- | --- |
| 0 | Recommended connection. Normal walking and boarding feasibility apply |
| 1 | Timed connection. The engine uses scheduled times. It does not simulate a vehicle that waits for another vehicle |
| 2 | Requires `min_transfer_time` between arrival and departure |
| 3 | Connection prohibited |
| 4, 5 | Rejected during import |

For type 1, the import output and each query result on the feed include this
limitation in the diagnostics.

A supplied minimum time applies to the full interchange, including the walk.
Request walking limits, boarding slack and transfer slack must also be
satisfied. A larger minimum replaces the smaller threshold. The engine does
not add it a second time to the walking time. Rules do not create a street
path when a network transfer table has none.

Rules can select stops, routes or trips. A station selector applies to all
its child stops. The strongest matching rule wins. The order follows the six
levels in the GTFS reference:

1. two trips;
2. one trip and the opposite route;
3. one trip;
4. two routes;
5. one route;
6. stops alone.

A trip selector takes precedence over its own route selector. When you supply
both, the engine validates the route membership of the trip.

- The import rejects duplicate normalized scopes.
- If two different rules of equal highest specificity match a trip pair, the
  query returns an error. It does not choose by input order. Add a more
  specific rule to resolve the conflict.
- The import omits trip-specific rules for services outside the imported
  window.

The router keeps the incoming and outgoing vehicle connection across a
transfer walk. Thus a faster forbidden interchange cannot discard a slower
legal one. Consecutive walking hops cannot erase the rule context. To stay on
the next connection of the same vehicle run is not a transfer. A prohibition
does not block it.

!!! note
    Cross-trip in-seat continuity, coupling and vehicle holding are not
    supported. Ordinary continuation within one GTFS trip is supported. The
    type 1 interpretation is a known limitation. See the
    [GTFS transfers reference](https://gtfs.org/documentation/schedule/reference/#transferstxt).

## Stop bindings

By default, a GTFS stop uses its own longitude and latitude. A stop binding
attaches a stop to an exact place in a street or indoor graph instead. The
place can be:

- a node;
- an edge with a fraction;
- a coordinate with a height and an attribute filter.

Use bindings for station platforms on different floors.

### Binding table format

A binding table belongs to one feed. When you apply it, it replaces all
bindings of the feed.

```json
{
  "schema_version": 1,
  "feed_id": "hk_example_mtr",
  "bindings": [
    {"stop_id": "ILLUSTRATIVE-PLATFORM-A", "node": {"node_id": 18432}},
    {"stop_id": "ILLUSTRATIVE-PLATFORM-B", "edge": {"edge_id": 9012, "fraction": 0.35}},
    {
      "stop_id": "ILLUSTRATIVE-PLATFORM-C",
      "coordinate": {
        "lon": 114.1577,
        "lat": 22.2820,
        "z": -8.2,
        "z_window_m": 1.5,
        "attribute_filter": {"indoor_location": "platform"}
      }
    }
  ]
}
```

!!! warning
    These ids and coordinates are illustrative. They are not built-in station
    data. Replace them with values from the imported feed and the prepared
    network. The full file is
    `examples/transit/hong_kong_example_stop_bindings.json`.

A CSV binding table has the columns
`stop_id,kind,node_id,edge_id,fraction,lon,lat,z,z_window_m,attribute_filter`.
The `attribute_filter` cell holds a JSON object. You can omit `kind` when the
populated target columns are unambiguous. See
`examples/transit/stop_bindings.csv`.

### Apply bindings

1. Apply the table during import with `--stop-bindings`, or later:

    ```bash
    netweevil transit bindings apply --feed hk_example_mtr \
      examples/transit/hong_kong_example_stop_bindings.json
    ```

2. Rebuild the transfer tables of the feed. See
   [Network transfer tables](#network-transfer-tables).

The engine validates and applies a table atomically.

!!! warning
    Applying bindings removes the registered transfer tables of the feed.
    Tables built against old platform locations must be rebuilt.

A bound stop whose network path is unreachable does not fall back to its GTFS
coordinate. A fallback would bypass the platform or node constraint.

### Audit bindings

Inspect each bound stop against the loaded graph:

```bash
curl --fail-with-body \
  'http://127.0.0.1:8080/v1/transit-feeds/hong_kong_multimodal/bindings?pedestrian_profile_id=pedestrian_fastest_multilayer'
```

The audit shows source coordinates, resolved graph coordinates, candidate
components and failures. It does not replace an unresolved platform with a
street stop.

## Network transfer tables

Without a transfer table, transfers use straight-line walking. A transfer
table holds directed stop-to-stop paths through a street or indoor graph for
one foot profile. Build separate tables for profiles such as `walk` and
`step_free`.

1. Compile the foot profile for the street dataset.
2. Build the table:

    ```bash
    netweevil transit transfers build \
      --feed hk_example_mtr \
      --dataset hk_pedestrian_3d \
      --profile examples/profiles/pedestrian_step_free_multilayer.yml \
      --max-transfer-distance-m 500 \
      --max-candidates-per-stop 32
    ```

3. Select the table in a request:

    ```json
    {
      "feed_id": "hk_example_mtr",
      "request": {
        "modes": {
          "street_access": "network",
          "transfer_profile_id": "pedestrian_step_free_multilayer",
          "max_transfer_distance_m": 500
        }
      }
    }
    ```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--feed` | required | Feed id |
| `--dataset` | required | Street or indoor dataset with the bound stops |
| `--profile` | required | Compiled foot profile for the transfers |
| `--max-transfer-distance-m` | 500 | Largest straight-line distance between stops |
| `--max-candidates-per-stop` | 32 | Largest number of nearest stops routed from each stop |
| `--out` | none | Output path. `.json` writes readable JSON. Other extensions use the packed binary layout |

The command routes each nearby directed stop pair. It registers the table on
the feed and records the dataset and profile document. The API loads the
tables registered for its active dataset. For API requests, put
`transfer_profile_id` in `request.modes`.

`street_access: "network"` controls access and egress separately from
`transfer_profile_id`.

### Transfer table behavior

- The table omits unreachable pairs. An unavailable lift or inaccessible
  platform does not get a geometric fallback.
- When a request selects a profile, the search uses only that table for
  stop-to-stop transfers. It does not fall back to straight-line walking for
  missing entries.
- A precomputed table uses its build-time candidate limit, not the request
  radius.
- An access, transfer or egress leg can include `network_path`. It has
  `travel_time_s`, the network distance, a 3D geometry, routed edge ids and
  named cost components. This shows the actual station corridor, escalator,
  stairs or lift path.

The packed layout keeps the routing columns (target stop, straight-line
distance, walking time) as flat arrays. It stores paths once per origin stop
as a trie of shared edge and geometry steps. Coordinates are in a
deduplicated point pool. Unpacking is lossless. The engine decodes only the
paths of returned legs. A packed pedestrian table for a city-size network is
tens of megabytes.

!!! note
    The reader rejects tables in older layouts. Rebuild them with
    `netweevil transit transfers build`.

Rust hosts can use `build_packed_transit_transfer_table`,
`read_packed_transit_transfer_table` and
`PreparedTransitRouter::new_with_packed_transfer_tables` to keep the table
packed. `build_transit_transfer_table`, `read_transit_transfer_table` and
`new_with_transfer_tables` work with the expanded `TransitTransferTable`.
`TransitTransferBuildOptions` holds the walking profile id, the distance
radius and the candidate cap.

A host that routes access and egress legs implements `StreetTimeEstimator`.
It receives the full `TransitStop`, including its binding, through
`point_to_stop_path`, `stop_to_point_path` and `stop_to_stop_path`. In
network mode, a `None` path makes that stop unreachable.

## Transit service areas

A transit service area shows what a traveller reaches with transit within a
time budget. Send `{feed_id, pedestrian_profile_id?, access_profile_id?,
egress_profile_id?, request}` to `POST /v1/transit-service-area`. Add
`?format=geojson` for GeoJSON.

| Field | Default | Meaning |
| --- | --- | --- |
| `analysis_id` | required | Identifier of the result |
| `origins[]` | `[]` | `{id, lon, lat, z?}` |
| `time` | required | As for a transit route |
| `modes` | defaults | As for a transit route |
| `catchment_mode` | `stops` | `stops` or `street_isochrone` |
| `max_travel_time_s` | 3600 | Time budget |
| `returns.include_stops` | `true` | Includes reachable stops |
| `returns.include_stop_segments` | `true` | Includes ridden segments |
| `returns.include_geometry` | `true` | Includes geometry |
| `returns.max_stops` | 100,000 | Upper limit of stops |
| `returns.max_stop_segments` | 200,000 | Upper limit of segments |
| `returns.max_geometry_points` | 1,000,000 | Upper limit of geometry points |

Transit service areas accept the same `modes` block as routes. Thus
cycling-and-transit or car-and-transit catchments work. See
`examples/requests/transit_service_area_car_access.json`.

### Street isochrone catchments

`catchment_mode: "street_isochrone"` continues on the street network after
transit:

- It uses network access.
- It continues from each stop where alighting is allowed. It spends the
  remaining `max_travel_time_s` on the egress street network.
- It includes direct street travel from the origin.
- The time budget includes access, waiting, rides, transfers and egress.
- The final street expansion has a time limit, not the stop-access distance
  limit.
- Arrive-by catchments expand backward along incoming streets to stops from
  which transit reaches the target by the deadline.

Load a foot profile and a street profile for each bicycle or car mode.
Street speeds, access restrictions and turn rules come from those profiles.
The result `features` contain the reachable network with edges cut at the
time limit, and polygons around it. Street costs use the loaded static
profile. The polygon boundary is an approximation. You can return or disable
stops and transit segments independently. See
`examples/requests/transit_service_area_isochrone.json`.

In the web console, select **Street isochrone** in the Transit reach tool.
In QGIS, select it in the transit service-area options.

### Arrive-by service areas

An arrive-by service area reports, for each stop, the latest clock time at
which a traveller can be there, in `arrival_s`. `travel_time_s` counts back
from the deadline. Ridden segments carry the time from their departure to the
deadline.

## Transit directions

`POST /v1/transit-directions` accepts the same payload as
`/v1/transit-route`. It also accepts `directions_options`. See
[Routing](routing.md#turn-by-turn-directions).

The JSON response contains `service`, the full route `result` and ordered
`directions`:

- Instructions cover access, waiting, boarding, riding, alighting, station
  transfers and egress.
- Each instruction has a leg index, a duration and timestamps in the feed
  time zone.
- Station names, platform codes, headsigns and XYZ locations accompany the
  text when available.
- `walking_maneuvers` holds street turns and source stair, escalator or lift
  instructions. Turns appear only when the instruction engine reproduces the
  saved walking path. `directions_diagnostics` explains an omission.
- An unreachable journey has an empty `directions` array.

This endpoint always includes geometry, stops and intermediate stop segments.
It returns JSON only.

## Station geometry

`POST /v1/transit-feeds/{feed_id}/station-geometry` returns platform polygons
and bound boarding points inside a WGS84 `bbox`. It keeps the source XYZ. The
GeoJSON response includes coverage and truncation metadata. `limit` defaults
to 2,000.

The server derives the optional surface sidecar file from the imported GTFS
file name. For example, `hong_kong_multimodal.gtfs.zip` uses
`hong_kong_multimodal.gtfs.stations.geojson` next to it. Boarding points come
from the graph bindings of the loaded feed. The endpoint accepts no
client-supplied file path.

## Vehicle geometry heights

Vehicle legs use GTFS shapes where present. Their Z is interpolated between
bound platform stops for display. The leg marks it with
`geometry_elevation_source`. With stop segments, the main geometry passes
through each returned intermediate platform height. Without them, the
interpolation uses the leg endpoints.

!!! note
    These heights are not surveyed rail tunnel geometry. Walking paths use
    the actual 3D network. Unknown source elevations stay marked as unknown.
    A display height of zero is not a measurement.

## Change the timetable

An edit is a small document that changes the timetable without a new import: more departures, a closed
stop, a new line. Put `edits` beside the feed in a request, or use `--edit` on the command line. See
[Edit a timetable](transit-edits.md).

### Edit in the GUIs

The [web console](../tools/web-console.md#timetable-editor) and the
[browser app](browser-app.md#timetable-editor) have a timetable editor for
these documents. It draws new lines on the map, changes the service of a
mode, line or map area in a few clicks, keeps variants side by side, and
shows the report, the vehicles and a journey with and without the edit
while you edit. The transit tools have a **Timetable edits** field that
adds `edits` to their requests.

## GTFS editor

The web console has a GTFS editor. Use it to draw new lines on the map, copy
routes as express variants, and give them a timetable: days, headway windows
and extra departures. A scenario builds into a separate feed, either on top
of an imported feed or from scratch. The imported feed and its zip do not
change. "Revert" removes the built feed.

A stop of a line can have a `path`: the way from the previous stop as
`[lon, lat]` points, both stops included. The built feed and the exported
`shapes.txt` follow it, and the running time comes from its length when
`travel_s` is not given. A path that does not start and end at its two
stops is not used. The [browser app](browser-app.md#gtfs-editor) writes
paths along the streets. The web console draws its lines straight and does
not write paths.

| Endpoint | Purpose |
| --- | --- |
| `GET|POST /v1/gtfs-editor/scenarios` | List or create scenario documents |
| `GET|PUT|DELETE /v1/gtfs-editor/scenarios/{id}` | Read, replace or delete a scenario |
| `POST /v1/gtfs-editor/scenarios/{id}/build` | Job that expands the timetable, merges it on the base feed (or builds a stand-alone feed), writes a new feed and loads it |
| `POST /v1/gtfs-editor/scenarios/{id}/revert` | Unloads and deletes the built feed. Keeps the scenario and the base feed |
| `GET /v1/gtfs-editor/scenarios/{id}/export` | The scenario as a GTFS zip, also written next to the document |
| `GET /v1/transit-feeds/{feed}/stops?bbox=&q=` | Stops of a loaded feed |
| `GET /v1/transit-feeds/{feed}/routes?q=` | Routes of a loaded feed |
| `GET /v1/transit-feeds/{feed}/patterns?route_id=` | Stop patterns of a route |

Scenario documents are JSON files in `.netweevil/gtfs_scenarios/<id>.json`.
Exported archives are `<id>.gtfs.zip` in the same folder.

A scenario can be opened as a [timetable edit](transit-edits.md), with the same
trips: `netweevil transit edit from-scenario` or
`POST /v1/transit-edits/convert/scenario`. `netweevil scenario convert` and
`POST /v1/planner/convert` with `gtfs_scenario` make a planner scenario of
it. The transit endpoints take `scenario` and `plan` of the
[scenario planner](scenario-planner.md#change-the-timetable).

## Related pages

- [Transit feed catalogue](transit-catalogue.md)
- [Edit a timetable](transit-edits.md)
- [Multilayer and temporal routing](multilayer-temporal-routing.md) for 3D
  pedestrian networks.
- [Hong Kong tutorial](hong-kong-tutorial.md) for a full transit example.
- [Service areas](service-areas.md) for street service areas.
- [HTTP API reference](../api/reference.md) for the full schema.
