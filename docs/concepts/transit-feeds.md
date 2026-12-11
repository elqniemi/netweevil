# Transit feeds: live data, several feeds and edits

This page describes how the transit engine uses live data (GTFS Realtime) and several feeds in one
search, and how a timetable edit is applied. It is written for people who change the engine. For use,
see the [transit guide](../guides/transit.md).

## The problem

A prepared feed is an immutable timetable: one array of connections ordered by departure, lists of
connection numbers for each stop, and links between the connections of one vehicle run. Three features
change what a search sees:

- live data changes, cancels and adds runs, every 30 seconds or so;
- several feeds must act as one network;
- an edit adds, removes and changes runs and stops.

All three use the same two parts: an **overlay** on one feed, and a **network** that joins feeds and
their overlays. Nothing is copied from the base timetable.

| Part | Crate and module |
|---|---|
| Search (routes, service areas, stop costs, fares) | `crates/transit`, generic over `SearchNetwork` |
| Overlay of one feed | `crates/transit-network`, `overlay` |
| Joined feeds | `crates/transit-network`, `network` |
| Links between feeds, duplicates | `crates/transit-network`, `links` and `duplicates` |
| Live data: decoding, matching, snapshot | `crates/transit-network`, `realtime` |
| Fares over several feeds | `crates/transit-network`, `fares` |
| Fetching | `crates/api` (polling) and `crates/cli` (one time), behind `RealtimeSource` |

## One search, two networks

The searches are written once, over the trait `SearchNetwork`: stops, departures of a stop from a time,
the next connection of a run, transfers, transfer rules, and the bounding passes. There are two
implementations, chosen at compile time:

- `TransitRuntime`, one prepared feed. A request with one feed and no live data uses only this one. Its
  inner loop has no check for overlays, live data or feeds.
- `TransitNetwork`, joined feeds with overlays. It lives in a crate of its own, so that its code does not
  change how the compiler lays out the code of the first.

## Overlay

An overlay (`FeedOverlay`) is an immutable set of changes to one feed. It holds:

- a bit for each base run that is removed;
- added stops, routes, trips and shapes;
- changed routes (mode, names);
- added and replaced runs, as a small timetable of their own: connections in departure order, links
  along the run, and departures and arrivals only for the stops they touch;
- for each changed run, its scheduled times, so that results can show both.

Numbers below the size of the base mean base items. Larger numbers mean added items. A run is always
replaced as a whole: the base run is hidden, and the new run keeps its run and trip number. This keeps
the rule that all connections of one run are in one array, which the bounding passes need.

At a stop, a search reads the base departures without the hidden runs, merged with the departures of
the overlay. Stops that the overlay does not touch have only the test of the hidden bit.

### Interface

```rust
let mut builder = OverlayBuilder::new(&base);            // or OverlayBuilder::on(&base, &lower)
builder.remove_run(run);
builder.replace_run(run, NewRun { trip, calls, .. })?;   // changed times, stops, dwell
let stop  = builder.add_stop(stop);
let route = builder.add_route(route);
let trip  = builder.add_trip(trip);
let run   = builder.add_run(NewRun { trip, calls, .. })?; // one vehicle on one date
builder.replace_route(route, changed);
let overlay: Arc<FeedOverlay> = builder.finish();
```

`OverlayBuilder::on` starts from a lower overlay: its contents are copied and the calls above change
them. Live data is applied on top of the edits in this way, so a live update of an edited run works, and a
run that only the edit has gets no live data.

### How the edits map to it

| Edit | Calls |
|---|---|
| Frequency, service days | `remove_run` for runs that go, `add_run` for runs that come |
| Run and dwell times | `replace_run` for each run |
| Stop added to, removed from or moved along a line | `add_stop`, `replace_run` |
| Line cut, split, joined, extended | `remove_run`, `add_trip`, `add_run` |
| Trip added, cancelled | `add_trip` and `add_run`, `remove_run` |
| Route or agency removed | `remove_run` for each run |
| Stop closed | `replace_run` without the call |
| Mode and names | `replace_route` |
| Line of the user that joins two operators | a feed of its own in the network, linked to both |

The cost follows the edit: building reads only the runs that change, and memory holds only them.
`RunLookup` gives the runs of a trip and a date. Ids of base stops, routes, trips and runs never change.
Added items get their number in the order of the calls, so the same edit gives the same numbers.

Transfers to added stops are found by distance when the network is built. Fares of added routes follow
the rules of the feed that name no route; a custom fare model can name the added route.

## Run details in the bundle

Live data names a run by trip id, service date, start time and `stop_sequence`. The packed timetable
does not have the last three. A bundle can carry them in an optional section, written when a feed is
imported with `--realtime`:

- for each trip: its first run, its service dates, its first stop and first departure, its frequency
  starts, and its list of `stop_sequence` values;
- for each stop: its parent station and its shared identifiers (`stop_ifopt`, `stop_code`).

Service dates, sequence lists and starts are stored once and shared between trips.

| Feed | Window | Trips | Runs | Sequence lists | Bundle | Section |
|---|---|---:|---:|---:|---:|---:|
| Groningen | 7 days | 23,612 | 43,694 | 527 | 15.7 MB | see below |
| Netherlands | 2 days | 135,769 | 243,548 | 2,297 | 178.2 MB | see below |

A bundle without the section stays byte for byte as it was. It loads, and a request for live data
reports "import the feed again with --realtime". Nothing is guessed.

## Live data

### Snapshot

A `RealtimeSnapshot` is immutable: the overlay of one feed, the alerts, the cancelled runs, counts of
matched and unmatched entities, and the time of the data. The poller builds the next one aside and
swaps it in. A request takes one set of snapshots at its start and keeps it.

Two designs were compared: a patch overlay, and a router rebuilt from a changed timetable.

<!-- numbers:snapshot -->

### Matching

1. With `trip_id` and `start_date`: the run of that trip on that service date. For a trip in
   `frequencies.txt`, `start_time` selects the run. With `exact_times=0` the nearest start within half a
   headway is taken.
2. With `trip_id` and no `start_date`: the run whose scheduled time is nearest to the first absolute
   time in the update. Without an absolute time: the run whose interval from first departure to last
   arrival is nearest to the time of the data. On a tie, the earlier run. So at 00:30, a trip of the
   previous service day that runs past midnight is matched to the previous day.
3. Without `trip_id`: `route_id`, `start_time` and `start_date`, when exactly one run has them.
4. Within a run: `stop_sequence`, else `stop_id` when the run calls at that stop only one time.

What does not match is counted by reason and left out.

### Rules

- A time wins over a delay. A delay is added to the scheduled time.
- A delay carries to the following stops until the next update. `NO_DATA` ends it: from there on the
  schedule holds. A `SKIPPED` stop does not end it.
- A delay of the whole trip holds until the first stop update.
- Stops before the first update keep their schedule, limited so that times never decrease.
- Times that would decrease along a run are raised to the previous time.
- `SKIPPED` removes the call. The rider cannot board or alight there; the run goes on.
- `CANCELED` and `DELETED` remove the run. `CANCELED` is reported in results, `DELETED` is not.
- `ADDED`, `NEW`, `DUPLICATED`, `REPLACEMENT` and `UNSCHEDULED` trips run as the update describes them.
- `FULL_DATASET` replaces the entities of that source. `DIFFERENTIAL` merges by entity id and honours
  `is_deleted`.
- A run that clipping shortened is matched by `stop_sequence`. Updates before its first kept stop still
  give the delay it arrives with.
- Data older than the limit (300 seconds by default) is not used.

### Request field

`realtime` is `off`, `auto` or `required`. Without the field the request takes the same path and gives
the same bytes as before. `auto` uses the schedule of a feed whose data is missing or old and says so.
`required` fails when a feed used in the journey has no live data in time.

## Several feeds

### Identity

A network sorts its feeds by feed id, so the order in a request has no effect. Stops, routes, trips, runs
and connections of all feeds are numbered one feed after another, then the items of the overlays. The
numbers are internal. Results name the feed of each leg and each stop, with the ids of that feed.

### Time

Each feed counts seconds from its own origin. The network takes the earliest origin and adds one fixed
shift to each feed. Daylight saving is already in the seconds of a feed. A local time without an offset
is accepted when it names the same moment in all time zones of the network; else the request must give an
offset. A feed whose service window does not hold the requested time is reported and not searched. When
no feed holds it, the request fails.

### Links between feeds

A link is a transfer between stops of two feeds. Straight-line links use the radius, speed and slack of
the request, like transfers inside a feed. Each link keeps the first reason that holds:

1. `same_id`: both stops have the same `stop_ifopt`, or the same global stop id;
2. `same_station`: their parent stations have the same id;
3. `same_name`: equal names after folding, at most 250 m apart;
4. `nearby`: within the radius.

A shared identifier counts only when the stops are at most 1 km apart. With a street dataset, a table of
routed links is built for each pair of feeds, with the same router, limits and minimum times as the
tables inside a feed. When one feed changes, only its pairs are rebuilt. A correction file adds links
with a time, or forbids them:

```json
{"schema_version": 1,
 "links": [
   {"from": {"feed_id": "a", "stop_id": "1"}, "to": {"feed_id": "b", "stop_id": "9"}, "time_s": 90},
   {"from": {"feed_id": "a", "stop_id": "2"}, "to": {"feed_id": "b", "stop_id": "8"}, "forbidden": true}]}
```

### Duplicates

Two runs of different feeds are the same vehicle when the route name and mode are equal, the stops match
through `same_id`, `same_station` or `same_name` links or lie within 100 m, and every time differs by at
most 60 seconds. A run that is contained in the other one, as in a clipped feed, also counts. The run to
keep comes from the feed with live data, then the feed with fewer stops (the local one), then the first feed
id. When the kept feed has no live data for the run and the other one does, the other one is kept. The
others are hidden with the same bit as a removed run. The result reports how many runs of which feed were
merged. `duplicates: "keep"` turns this off.

### Fares

Each leg is priced by the rules of its feed. A ticket never crosses to another feed, unless the fare model
of the request sets `transfer.across_feeds`. Amounts in different currencies are listed for each currency and
never added. Objectives that compare money (`cheapest`, `generalized_cost`, `pareto`, a cap or a budget)
need one currency: with mixed currencies the request must give `exchange_rates`.

The cost-aware search keeps the open ticket of each feed in its labels. A label rules out another one only
when the tickets of at most one feed differ and that feed's rules say so. At most four tickets are held
at the same time; a fifth drops the oldest, which can only make the reported price higher, never lower than
what the rules allow.

### Scale

The network shares the prepared feeds. Joining them costs a table of two bytes for each stop, the links,
and one bit for each run that is hidden. Links and duplicates are kept for each pair of feeds, so a change
of one feed does not touch the pairs of the others.

<!-- numbers:network -->
