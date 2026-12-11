# Edit a timetable

This guide changes a timetable without a new import: more buses, a closed stop, a new line. An edit is a
small JSON document on top of an imported feed. The feed stays as it is, and you can use, combine and
remove edits at any time. For all fields and rules see [Timetable edits](../concepts/transit-edits.md).

## Prerequisites

- An imported feed. See [Import a GTFS feed](transit.md#import-a-gtfs-feed). Edits need the default
  timetable layout, not `patterns`.
- For lines that follow streets or rail: a street dataset.

The examples use a feed with the id `groningen`.

## More departures

Write this to `more_buses.json`:

```json
{
  "edit_id": "more_buses",
  "label": "All buses in the city every 10 minutes",
  "base": {"feed_ids": ["groningen"]},
  "changes": [
    {
      "id": "often",
      "op": "set_headway",
      "select": {"modes": ["bus"], "area": {"bbox": [6.48, 53.17, 6.65, 53.26]}},
      "windows": [{"start": "06:00", "end": "20:00", "headway_min": 10}]
    }
  ]
}
```

Check what it does, and store it:

```bash
netweevil transit edit check more_buses.json
netweevil transit edit save more_buses.json
```

`check` prints the departures that each change adds and removes, and what it did not find. `save` stores
version 1. A changed document becomes version 2; the first version stays.

## Use an edit

Name the edit in an analysis. Without `--feed` the analysis uses the feeds of the edit:

```bash
netweevil analyze transit-route --edit more_buses --request request.json
netweevil analyze transit-route --feed groningen --edit more_buses.json --request request.json
```

The second command uses the file without storing it. `--edit` is also in `analyze transit-batch`,
`analyze location-allocation` (for the transit modes of `--mode`) and `bench transit`. Repeat it to stack
edits, the lowest first. `more_buses@1` is a version, and `lelylijn:direct` a variant.

In the API, put `edits` beside the feed:

```json
{"feed_id": "groningen", "edits": ["more_buses"], "request": {}}
```

To compare with the timetable of today, send the same request without `edits`.

## Draw a new line

Stops are positions, or ids of stops of the feed. This line follows the streets:

```json
{
  "edit_id": "north_line",
  "base": {"feed_ids": ["groningen"]},
  "changes": [
    {
      "op": "add_line",
      "line_id": "N1",
      "short_name": "N1",
      "mode": "bus",
      "stops": [
        {"name": "Zernike north", "lon": 6.535, "lat": 53.246},
        {"name": "Vinkhuizen", "lon": 6.525, "lat": 53.222},
        {"name": "Centre", "lon": 6.562, "lat": 53.2165},
        {"name": "Kardinge", "lon": 6.598, "lat": 53.2385}
      ],
      "running": {"follow": {"network": "streets", "profile_id": "bus_city_v1"}},
      "services": [
        {"days": "weekdays", "windows": [{"start": "06:00", "end": "22:00", "headway_min": 10}]}
      ]
    }
  ]
}
```

The program needs the dataset and the compiled profile to find the way. `fill` writes the way into the
document, so that later commands do not need them:

```bash
netweevil transit edit fill north_line.json \
  --edit-dataset groningen --edit-profile examples/profiles/bus_city_v1.yml
netweevil transit edit check north_line.json --map north_line.geojson
```

`--map` writes the changed lines and stops as GeoJSON, for QGIS. For a line on rails use
`{"network": "rail"}` and read the tracks of the dataset one time:

```bash
netweevil transit edit tracks groningen
```

You can also draw the line in a GIS: put a GeoJSON `FeatureCollection` with one line and its stops as
points in `geojson`, in place of `stops`.

## Compare variants

Variants share what they have in common. The example `examples/transit-edits/lelylijn.json` has two
alignments for a railway from Lelystad to Groningen:

```bash
netweevil transit edit save examples/transit-edits/lelylijn.json
netweevil analyze transit-route --edit lelylijn:via_heerenveen --request request.json
netweevil analyze transit-route --edit lelylijn:direct --request request.json
```

## Vehicles and kilometres

```bash
netweevil transit edit fleet more_buses
```

The report compares trips, vehicles, vehicle kilometres and vehicle hours of the changed routes, before
and after. `--date` picks the day, and `--json` writes the figures of every day.

## Exchange with other programs

```bash
# The whole feed with the edit, and only the changes
netweevil transit edit export more_buses --out more_buses.gtfs.zip
netweevil transit edit export more_buses --content changes --out more_buses.changes.gtfs.zip

# An edit from a feed that another program changed
netweevil transit import changed.gtfs.zip --name changed --service-start 2026-12-14
netweevil transit edit compare groningen changed --id from_elsewhere --out from_elsewhere.json

# A scenario of the GTFS editor as an edit
netweevil transit edit from-scenario .netweevil/gtfs_scenarios/tram.json --out tram.json
```

`netweevil transit edit build more_buses --output-feed groningen_more_buses` stores the feed with the
edit as a feed of its own, for tools that take a feed id and no edits.

## Edits in scenarios and plans

A `transit` change of the [scenario planner](scenario-planner.md#change-the-timetable) names
edits as `edits` of a request does. A plan compares variants, headways and street changes in one
run, with the vehicles and kilometres of each scenario. An export of a scenario or a plan holds the
stored edits that it names, and an import stores them.

## A new version of the feed

Import the new feed under the same id. The edits stay. The next `check` says that the base has changed,
which routes and stops were found again under another id, and what is gone:

```text
edit 'more_buses' was made for another import of its feeds
warning: edit 'more_buses', change 'close': no feed of the request and no edit has stop '10050'
```

Change the document where it is needed, and save it. The new version knows the new import.

## Related pages

- [Timetable edits](../concepts/transit-edits.md): the document, the rules and the API.
- [Transit](transit.md): imports, requests and results.
- [Transit feeds](../concepts/transit-feeds.md): the engine behind it.
