# Timetable edits

A timetable edit is a small document that changes the timetable of a transit feed. The feed stays as it
is: a request names the edit, and the search uses the feed with the changes. This page describes the
document, how it is applied, and the interface for programs that use it. For examples of use, see the
[guide](../guides/transit-edits.md).

## The document

```json
{
  "schema_version": 1,
  "edit_id": "more_buses",
  "label": "More buses",
  "base": {"feed_ids": ["groningen"]},
  "stops": [
    {"stop_id": "north", "name": "North", "lon": 6.551, "lat": 53.246}
  ],
  "changes": [
    {
      "id": "often",
      "op": "set_headway",
      "select": {"modes": ["bus"], "area": {"bbox": [6.48, 53.17, 6.65, 53.26]}},
      "windows": [{"start": "06:00", "end": "20:00", "headway_min": 10}]
    }
  ],
  "variants": [
    {"variant_id": "all_day"},
    {
      "variant_id": "peak",
      "without": ["often"],
      "changes": [
        {
          "op": "set_headway",
          "select": {"modes": ["bus"]},
          "windows": [{"start": "07:00", "end": "09:00", "headway_min": 10}]
        }
      ]
    }
  ],
  "default_variant": "all_day"
}
```

| Field | Meaning |
|---|---|
| `schema_version` | `1`. |
| `edit_id` | Name of the edit: letters, digits, `_` and `-`. An inline document can leave it out. |
| `version` | Set by the store. It counts up when a changed document is stored. |
| `label`, `description` | Text for people. |
| `base` | `feed_ids` or `feed_set`: the feeds that the edit was made for. `feeds` is written by the store; see [A newer base](#a-newer-base). |
| `stops` | New stops that the changes use by `stop_id`. |
| `changes` | The changes, applied in order. |
| `variants` | Versions of the project that share `stops` and `changes`. |
| `default_variant` | The variant of a request that names none. |

An unknown field is an error, so that a typing error does not disappear. Times are `HH:MM` or
`HH:MM:SS`; hours over 24 are after midnight, as in GTFS. Dates are `YYYY-MM-DD`. `days` is `daily`,
`weekdays`, `weekend`, or a list such as `["mon", "tue"]`.

### Selections

A change names its trips with `select`. Every field that is given must hold, and a list holds when one
of its values does. An empty selection is every trip of the request.

| Field | Trips |
|---|---|
| `feed_ids` | of these feeds |
| `route_ids`, `route_names` | of routes with this id or short name. A `line_id` of this or a lower edit counts as a route id. |
| `agency_ids`, `modes` | of these agencies or modes |
| `trip_ids` | with this GTFS trip id |
| `directions` | with this `direction_id` (0 or 1) |
| `stop_ids` | that call at one of these stops or stations |
| `area` | with stops in a `bbox` or in GeoJSON polygons (`geojson`), both with `buffer_m`. `stops` is `most` (at least half, the default), `any` or `all`. |
| `days`, `dates`, `from_date`, `to_date` | on these days |
| `from_time`, `to_time` | that leave their first stop in this time window |

A change on some days or times splits a trip: the selected days change and the other days stay.

### Changes

`op` names the operation. Each change can have an `id` and a `label`. Reports use the `id`, and a
variant leaves a shared change out by its `id`.

| `op` | Effect | Fields beside `select` |
|---|---|---|
| `set_headway` | Replaces the departures inside the windows. A new trip has the stops and times of the trip nearest in time. | `windows`, `per` (`direction` or `pattern`) |
| `set_service_hours` | Cuts the trips outside the hours and fills the day up to both ends. | `start`, `end`, `headway_min` |
| `copy_service_day` | Runs the timetable of one day on other days. | `from_day`, `to_days`, `keep` |
| `add_trips` | Adds trips like the selected ones. | `windows`, `departures` |
| `remove_trips` | Cancels trips. | |
| `remove_routes` | Removes routes, for example all routes of an agency. | |
| `shift_trips` | Moves trips in time. | `by_s` |
| `set_running_times` | Changes the time between stops, for the whole trip or between two stops. | one of `factor`, `add_s`, `average_speed_kph`, `speed_profile`; `from_stop_id`, `to_stop_id`, `keep` |
| `set_dwell_times` | Changes the time at stops. | one of `dwell_s`, `add_s`, `factor`; `stop_ids` |
| `insert_stops` | Adds stops between two calls. | `stops`, `after_stop_id`, `before_stop_id`, `running` |
| `skip_stops` | The trips pass the stops. | `stop_ids`, `saves_s`, `keep_times` |
| `close_stops` | No vehicle stops there. | `stop_ids` |
| `move_stop` | Moves or renames a stop. | `stop_id`, `lon`, `lat`, `name`, `new_stop_id` |
| `replace_stop` | The trips call at another stop at the same times. | `stop_id`, `with_stop_id` |
| `extend_line` | Continues the line after one of its ends, in both directions. | `at_stop_id`, `stops`, `running` |
| `cut_line` | Keeps the part between two stops. | `from_stop_id`, `to_stop_id` |
| `split_line` | Ends each trip at a stop. The other part is a line of its own. | `at_stop_id`, `toward_stop_id`, `line_id`, `short_name`, `long_name` |
| `join_lines` | A trip that ends where another one starts goes on as that trip. | `with`, `at_stop_id`, `max_wait_s` |
| `reroute` | Another way and other stops between two stops. | `from_stop_id`, `to_stop_id`, `stops`, `last_travel_s`, `last_path`, `running` |
| `set_route` | Changes the names or the mode of routes. | `mode`, `short_name`, `long_name` |
| `copy_line` | A new line with the selected trips. | `line_id`, `short_name`, `long_name`, `mode`, `skip_stop_ids` |
| `add_line` | A new line. | see [New lines](#new-lines) |

Where a change names a stop, the other stops of the same place count too: the two sides of a street, or
the platforms of a station. These are the stops with the same parent station, or with the same name
close by. `exact_stops: true` turns this off.

### New lines

```json
{
  "op": "add_line",
  "line_id": "N1",
  "short_name": "N1",
  "mode": "bus",
  "stops": [
    {"name": "North", "lon": 6.535, "lat": 53.246},
    {"stop_id": "north"},
    {"name": "Centre", "lon": 6.562, "lat": 53.2165, "dwell_s": 60}
  ],
  "running": {"follow": {"network": "streets", "profile_id": "bus_city_v1"}},
  "services": [
    {"days": "weekdays", "windows": [{"start": "06:00", "end": "22:00", "headway_min": 10}]}
  ]
}
```

- **Stops.** A stop is an existing one by `stop_id` (for a station its stop with the most departures), a new one by `lon` and `lat`, or one of `stops` of
  the edit. With `use_stops_within_m` a position uses the nearest base stop within this distance that
  vehicles of the same mode serve.
- **GeoJSON.** `geojson` replaces `stops`: a `FeatureCollection` with one `LineString` and a `Point` for
  each stop. The properties of a point are the fields of a stop. The stops are in the order in which the
  line passes them, or in the order of `stop_sequence` when the points have it.
- **Way.** A stop can have a `path` from the stop before. Other parts follow `running.follow`: `streets`
  with a routing profile, or `rail`, which uses the tracks of the dataset. Without both the way is a
  straight line.
- **Times.** `travel_s` of a stop gives the running time. Without it the time comes from the length of
  the way and `running.average_speed_kph`, or a `speed_profile` with top speed, acceleration, braking and
  a margin. Without these the mode has a profile.
- **Departures.** `services` gives `windows` and single `departures` on days and dates. `bidirectional`
  is true by default: the line runs both ways with the same departures from both ends.
- **Route of its own.** The line becomes a new route with `line_id` as its id. With `route_id` the trips
  go on an existing route.
- **Fares.** The line has the agency and the fare network of a base route like it: the route in
  `fare.like_route_id`, else one of the same mode at its stops. `fare.price` with `fare.currency` sets a
  price for each ride. A new stop has the fare zone of `fare_like_stop_id`, else of the nearest base stop
  within 5 km.

`insert_stops`, `extend_line` and `reroute` use the same stops and the same `running`.

## Variants

A variant has the shared `stops` and `changes` of the document without the changes in `without`, and then
its own `stops` and `changes`. A request names one variant. Without a name it gets `default_variant`; an
edit with variants and without a default one is then an error.

## Several edits

A request can have several edits. The first one is the lowest, and each edit sees the timetable as the
edits below it left it. So the order has an effect: a headway on all buses also counts for a bus line of
a lower edit, and not for one of a higher edit.

A conflict is a change on something that a lower edit changed, for example two headways for one route.
The higher edit holds, and the result reports the conflict with both edits, the route or stop and the
number of departures.

## A newer base

When an edit is stored and its feeds are there, the store writes a fingerprint of each feed into
`base.feeds`, with the names and places of the routes and stops that the edit uses. With another import
of the feed:

- the result says that the base has changed (`base_changed`);
- an id that the new import does not have is looked up by its short name, mode and agency (routes) or by
  its name and place (stops). The report names each match (`route_matched_by_name`,
  `stop_matched_by_name`);
- what is not found is an issue, and the rest of the edit applies.

National feeds often give trips and stops other ids with each export. Selections by route name, mode,
agency, area and time last longer than lists of trip ids.

## Storage

Edits are in `.netweevil/transit_edits/<edit_id>/<version>.json`. Each version is a whole document, and
a stored version never changes. Storing a document that is the same as the latest version makes no new
one. A reference is `<edit_id>`, `<edit_id>@<version>`, or either of them with `:<variant_id>`; without a
version it means the latest. A program that has to get the same timetable again stores the version too.

The rail tracks for `follow: rail` are in `.netweevil/bundles/tracks/<dataset_id>.bin`.
`netweevil transit edit tracks` or `POST /v1/workspace/rail-tracks` writes them.

## In a request

`edits` is a list beside `feed_id`, `feed_ids` and `feed_set`, in `POST /v1/transit-route`,
`/v1/transit-directions` and `/v1/transit-service-area`, and in a transit mode of
`/v1/location-allocation`:

```json
{
  "edits": ["more_buses@2:peak", {"edit": {"changes": []}}, {"edit_id": "lelylijn", "variant": "direct"}],
  "request": {}
}
```

An entry is a reference, or an object with `edit_id`, `version` and `variant`, or an object with a whole
document in `edit` and a `variant`. A request without feeds uses the feeds of the first edit that has a
`base`.

`service.edits` of the result has `applied` (edit, version, variant, `base_changed`), `conflicts` and
`issues`. The result also has them as text in `diagnostics`.

With `realtime`, live data changes the trips that no edit touches. A new or changed trip has no live
data: its status is `no_data`, and `required` fails for a journey that needs it.

New stops get transfers by walking distance, as stops of two feeds do. With a routed transfer profile
(`transfer_profile_id`) the walks to and from new stops are routed when the request is prepared. This
needs the profile in the API, or `--edit-dataset` and `--edit-profile` on the command line. Without it
the result says that new stops have no transfers. A new stop can also be at a place that the profile
cannot reach, such as a street that is not connected to the others. The result then names the stop in
`issues` with the code `no_transfer_walks`.

## How it is applied

`netweevil-transit-edits` reads the trips of a selection from the prepared feed, changes them in memory
and gives an [overlay](transit-feeds.md#overlay) for each feed. The search reads the overlay beside the
base timetable. Nothing is imported or built.

- The base departures of changed trips are hidden, and the changed trips are added as new runs. A trip
  that only has other times keeps its `trip_id`.
- The cost follows the number of changed departures. An index of the feed (trips of a route, stops by
  name) is made one time per loaded feed.
- The overlay is kept for each stack of documents, variants and feeds, at most 16. A later request with
  the same edits uses it. A new version of an edit or a new import makes a new one.
- A request without edits does not enter this code.

### Cost

Milliseconds on a workstation with 16 threads, measured from outside the API with an inline document. The
feeds are a regional one (Groningen, 7 days, 0.9 million connections) and the national one of the
Netherlands (2 days, 4.3 million connections). "First" is a journey with an edit that was not used
before, "again" the same request after it. The same journey without an edit takes 1.2 ms and 2.1 ms.

| Edit | Regional: departures | First | Again | National: departures | First | Again |
|---|---|---|---|---|---|---|
| A new bus line | 1,358 | 5 | 1.8 | 388 | 5 | 3.6 |
| One stop closed | 3,682 | 37 | 1.8 | 300 | 24 | 4.8 |
| One route 10 % faster | 975 | 23 | 1.7 | 390 | 32 | 4.7 |
| All buses in the city every 10 minutes | 28,494 | 268 | 2.0 | 12,502 | 141 | 3.4 |
| All buses 5 % faster | 39,979 | 464 | 1.9 | 206,293 | 2,496 | 6.1 |

"Departures" are those that change, are added or go, over all days. The first edit on a loaded feed also
makes the index of the feed: about 80 ms for the national feed.

These times are from before the [faster search over overlays](transit-feeds.md). A request with an edit
now uses the same search structures. The times below are those of the search alone, on the regional feed,
with an edit that was used before: the mean of 100 journeys, and the median in brackets. Both builds gave
the same results.

| Edit | Depart-at, before | Depart-at | Arrive-by, before | Arrive-by |
|---|---|---|---|---|
| None | 0.91 ms (0.68) | 0.77 ms (0.58) | 0.52 ms (0.51) | 0.44 ms (0.42) |
| A new bus line | 1.76 ms (1.30) | 0.89 ms (0.69) | 0.97 ms (0.99) | 0.57 ms (0.55) |
| One stop closed | 2.47 ms (1.48) | 1.07 ms (0.73) | 0.99 ms (1.01) | 0.52 ms (0.51) |
| All buses in the city every 10 minutes | 2.40 ms (1.56) | 1.04 ms (0.71) | 1.29 ms (1.31) | 0.66 ms (0.62) |
| These three together | 3.52 ms (1.90) | 1.32 ms (0.86) | 1.42 ms (1.43) | 0.73 ms (0.69) |

## Reports

**Check.** Each change reports the departures that it changed, added and removed, and its routes. A
departure counts one time for each day of the timetable. Issues have a severity:

| Severity | Meaning |
|---|---|
| `error` | The change, or a part of it, was left out. |
| `warning` | The change was applied, and the result may not be what was meant. |
| `info` | Good to know. |

**Map.** The changed lines and stops as GeoJSON, with the departures before and after, the travel time
and the length. A line editor can ask for it after each action of the user.

**Vehicles.** For each changed route and day, before and after: trips, vehicle kilometres and vehicle
hours, the most trips under way at one time, and the vehicles. A vehicle stays on its route. After its
trip and a layover (300 s by default) it takes the next trip from the place where it is, or it drives
empty to another end of the line at the average speed of its last trip. `empty_km` has these kilometres.
The ways from and to the depot are not counted, and a plan that mixes routes can need fewer vehicles.

## Exchange with GTFS

- **Full export** writes the feed with the edits as a GTFS zip, for the dates of the imported timetable.
  Agencies have their id as name, because an import keeps no more. GTFS Fares v2 tables and the prices of
  new lines are not written; the command names what is left out.
- **Export of the changes** writes only new and changed trips with their stops, routes and shapes. It
  also has `removed_trips.txt` with the trips and dates that are gone, and the documents in
  `netweevil_edit.json`.
- **Comparison** makes an edit from two feeds, the base and a changed one. It compares the dates that both
  have, trip by trip, with stops matched by id and place. Use it for a feed that another program changed.
- **Scenarios** of the [GTFS editor](../guides/transit.md#gtfs-editor) keep working. One can be opened as
  an edit, and gives the same trips.
- **Build** stores the feed with its edits as a feed of its own. It keeps the fares and transfer rules of
  the base. It has no details for live data; export the zip and import it with `--realtime` for that.

## API

| Endpoint | Use |
|---|---|
| `GET /v1/transit-edits` | List the stored edits with their versions and variants. |
| `GET /v1/transit-edits/{edit_id}?version=` | The document. |
| `PUT /v1/transit-edits/{edit_id}?expected_version=` | Store the next version. 409 when the stored version is another one. |
| `DELETE /v1/transit-edits/{edit_id}` | Remove all versions. |
| `POST /v1/transit-edits/apply/check` | Report of a stack of edits. |
| `POST /v1/transit-edits/apply/map` | Report and GeoJSON of the changed lines and stops. |
| `POST /v1/transit-edits/apply/fleet` | Vehicles and vehicle kilometres. |
| `POST /v1/transit-edits/apply/export` | GTFS zip, `content` `full` or `changes`. |
| `POST /v1/transit-edits/apply/build` | Job: a feed of its own. |
| `POST /v1/transit-edits/convert/fill` | Write the ways that follow streets or rail into a document. |
| `POST /v1/transit-edits/convert/compare` | Edit from two loaded feeds. |
| `POST /v1/transit-edits/convert/scenario` | Edit from a GTFS scenario. |
| `POST /v1/workspace/rail-tracks` | Job: rail tracks of the active dataset. |

The `apply` endpoints take the fields `feed_id`, `feed_ids`, `feed_set` and `edits` of a transit request.
The [API reference](../api/reference.md) has all fields.

## Rust interface

The crate `netweevil-transit-edits` has no network or server code.

| Item | Use |
|---|---|
| `TransitEdit`, `EditChange`, `ChangeAction`, `TripSelection`, … | The document. `TransitEdit::parse`, `from_value`, `validate`, `chosen_variant`. |
| `EditStore::new(paths.transit_edits_dir())` | `list`, `get(edit_id, version)`, `put(edit, expected_version)`, `delete`, `versions`. |
| `EditUse` (in `netweevil-transit-network`) | A reference or an inline document. It parses from and to the text form, and it is the type of `FeedSelection::edits`. |
| `EditStore::choose(&[EditUse]) -> Vec<ChosenEdit>` | The documents of a request. `UnknownEdit` is the error for a missing one. |
| `EditHost` | Store, caches and path search of a program. `prepare` gives the overlays for a search, `apply` an `EditedFeeds`, `walks` the routed transfers of new stops. |
| `EditedFeeds` | `report`, `overlays`, `fleet`, `geojson`, `write_gtfs`, `build`. |
| `TransitEdit::record_base`, `fill_ways`, `from_scenario`; `edit_from_feeds` | Documents from something else. |
| `StreetHost`, `PathFinder`, `TrackNetwork` | The street and rail network behind `follow`. |

A scenario that combines edits with other changes stores references: the text
`<edit_id>@<version>:<variant_id>`. It gives them to a request in `edits`, in the order of the stack.

## Design choices

- **Whole trips.** An edit changes trips, not stop times one by one. The overlay of the engine replaces a
  run as a whole, and a person thinks of lines and departures.
- **Selections, not lists.** A document says "all buses in this area", and not the 20,000 trips that this
  is today. It stays small, and it still works on the next export of the feed.
- **Versions are whole files.** A document is small, and a file that never changes is simple to refer to.
- **One kind of line.** A new line is a part of one feed. Its stops can be near the stops of other feeds;
  the transfers are found as between two feeds.
- **No silent failure.** A change that finds nothing is an issue in every result, and not an error: the
  other changes still give an answer.
