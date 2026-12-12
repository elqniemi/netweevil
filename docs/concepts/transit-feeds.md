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
| Poll state, back-off, status of the sources | `crates/transit-network`, `realtime` (`LiveData`) |
| Fetching | `realtime::HttpSource` behind the trait `RealtimeSource`, over the `HttpTransport` of `crates/fetch` |
| Sources and keys of catalogue feeds | `crates/feedstore`, `FeedStore::realtime_sources` |
| Poll worker and endpoints; one-time fetch | `crates/api`, `transit_feeds`; `crates/cli`, `transit_network` |
| Timetable edits: documents, changes, storage, export | `crates/transit-edits` |
| Feed sets, sources, corrections, link tables | `crates/transit-network`, `NetworkStore`, in `.netweevil/transit-networks/` |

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
the overlay. Stops that the overlay does not touch have only the test of the hidden bit. The passes over
the whole timetable that bound a search use a second set of bits, one for each base connection: they skip
hidden connections in groups and do not look up the run of each.

### Interface

```rust
let lookup = RunLookup::new(router.clone())?;             // needs a feed with run details
let mut builder = OverlayBuilder::new(&router);           // or OverlayBuilder::on(&router, &lower)?
builder.remove_run(run);
builder.replace_run(run, NewRun { trip, calls, status })?; // changed times, stops, dwell
let stop  = builder.add_stop(stop);
let shape = builder.add_shape(shape);
let route = builder.add_route(route);
let trip  = builder.add_trip(trip)?;
let run   = builder.add_run(NewRun { trip, calls, status })?; // one vehicle on one date
builder.replace_route(route, changed)?;
let overlay: Arc<FeedOverlay> = builder.finish();

let feed = NetworkFeed { edits: Some(overlay), ..NetworkFeed::scheduled(router) };
let view = networks.view(vec![feed], &NetworkOptions::new(now))?;
let result = view.execute_route(&request, None)?;
```

A `RunCall` has the stop, the arrival and the departure in seconds from the time origin of the feed, and
whether riders can board and alight. Edits set `status: None`: the edited timetable is the schedule then.
Live data sets `status` and the scheduled time of each call, which results show beside the expected one.
`TransitNetworks` keeps what joined feeds share between requests, so a host keeps one of it.

`OverlayBuilder::on` starts from a lower overlay: its contents are copied and the calls above change
them. Live data is applied on top of the edits in this way, so a live update of an edited run works, and a
run that only the edit has gets no live data. `LiveData::live_feed(router, edits, now)` gives the live
data of a feed on top of an edit, and keeps the result for the last four edits.

### How the edits map to it

`crates/transit-edits` turns an edit document into these calls. [Timetable edits](transit-edits.md)
describes the document, the rules and the interface for other programs.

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

Transfers to added stops are found by distance when the network is built. For a routed transfer profile
the host routes the walks of the added stops (`AddedStopWalks`) and gives them to
`TransitNetworks::view_with_walks`. An added route has the agency and the fare network of the base route
in `OverlayFares::routes_like`, an added stop the zone of the stop in `stops_like`, and `route_prices`
sets a price of its own. `FeedOverlay::merged_bundle` gives the feed with its changes as a feed that
stands alone.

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
| Groningen | 7 days | 23,612 | 43,694 | 527 | 15.7 MB | 0.67 MB |
| Netherlands | 2 days | 135,769 | 243,548 | 2,297 | 178.2 MB | 4.4 MB |

A bundle without the section stays byte for byte as it was. It loads, and a request for live data
reports "import the feed again with --realtime". Nothing is guessed.

## Live data

### Snapshot

A `RealtimeSnapshot` is immutable: the overlay of one feed, the alerts, the cancelled runs, counts of
matched and unmatched entities, and the time of the data. The poller builds the next one aside and
swaps it in. A request takes one set of snapshots at its start and keeps it.

Two designs were compared: a patch overlay, and a router rebuilt from a changed timetable.

| | Overlay | Rebuilt router |
|---|---:|---:|
| Groningen, 1,414 changed runs: make it | 18 ms | 106 ms, and the time to change the timetable |
| Groningen: memory | 2.8 MB | 28 MB for the connections alone |
| Groningen: depart-at query, mean (median) | 0.50 ms (0.38) | 0.42 ms (0.34) |
| Netherlands, 24,122 changed runs: make it | 245 ms | 406 ms, and the time to change the timetable |
| Netherlands: memory | 39 MB | 139 MB for the connections alone |
| Netherlands: depart-at query, mean (median) | 2.14 ms (1.66) | 1.88 ms (1.44) |

Both gave the same journeys for all queries (200 and 100). Decoding the message took 7 ms (0.4 MB) and
102 ms (6.3 MB). The overlay is the choice: it takes less time and memory for each update, and the same
code serves edits, whose cost must follow their size. The price is paid only by requests with `realtime`.
All numbers on this page are from `examples/network_bench.rs` in release mode on a 16-thread AMD EPYC
Milan machine. The trip updates were made from the timetable: every run within 90 minutes of the request
was late. A real message usually changes fewer runs.

### Matching

1. With `trip_id` and `start_date`: the run of that trip on that service date. For a trip in
   `frequencies.txt`, `start_time` selects the run. With `exact_times=0` the nearest start within half a
   headway is taken.
2. With `trip_id` and no `start_date`: the run whose scheduled time is nearest to the first absolute
   time in the update. Without an absolute time: the run whose interval from first departure to last
   arrival is nearest to the time of the data. On a tie, the earlier run. So at 00:30, a trip of the
   previous service day that runs past midnight is matched to the previous day.
   With a service date, times after 24:00 belong to that date. A `start_date` is never moved to another
   day.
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
- Data older than the limit (300 seconds) is not used. The age counts from the time in the message. With
  several sources of one feed, an old one is left out and the others stay.
- Vehicle positions, shapes and `TripModifications` are counted and not used.

### Fetching

The sources of a feed come from two places. `FeedStore::realtime_sources` joins them.

- The feed catalogue links sources to a feed. The manifest of the feed has the catalogue id, and nothing
  about the sources is stored. The source reads the user's key from the environment or the credentials file
  for each request. Without the key it fails before a request, with the name of the feed and the page to get
  a key. A source that contains only vehicle positions is not read. Most entries do not say what they
  contain; then the path of the address tells.
- `transit realtime add` adds a source with a URL and headers. They are in
  `.netweevil/transit-networks/realtime-sources.json`, which only the user can read, because they can hold
  keys.

All requests go through `netweevil_fetch::send`, as the downloads do. It follows redirects, drops the headers
when a redirect leaves the host, and stops a redirect that would take a key in the address to another host.
The host gives the transport: sockets in the native build; a browser page can give its own. The API has no
endpoint that sets a URL: a server that fetches any address it is sent could be used to reach private
machines. Status and errors name a source without its key.

Each source has its own state and its own thread while a request runs, so a slow source delays nothing
else. A request has a timeout of 20 seconds and a limit of 128 MB after decompression. It sends
`If-None-Match` and `If-Modified-Since`. The interval is at least 30 seconds. After a failure the time to the next request
doubles, up to 30 minutes, with 20 % jitter. When the server sends `Retry-After`, the wait is at least that
long, up to one day. The last good snapshot stays until it is too old.

### Request field

`realtime` is `off`, `auto` or `required`. Without the field the request takes the same path and gives
the same bytes as before. `auto` uses the schedule of a feed whose data is missing or old and says so.
`required` fails when a feed used in the journey has no live data in time; the API then sends status 503.
For a service area these are the feeds of the reached stops. When nothing is found, all feeds in service
must have live data. Cancelled runs and alerts are in the results of routes and directions, not of
service areas.

## Several feeds

### Identity

A network sorts its feeds by feed id, so the order in a request has no effect. Stops, routes, trips, runs
and connections of all feeds are numbered one feed after another, then the items of the overlays. The
numbers are internal. Results name the feed of each leg and each stop, with the ids of that feed.

`FeedSelection::resolve` turns the names of a request into feed ids. A name that starts with `catalog:` goes to
the host: the CLI fetches the feed or the region, the API takes what is loaded. A feed that two names give
counts once. A result carries the credit of each feed that came from the catalogue.

### Time

Each feed counts seconds from its own origin. The network takes the earliest origin and adds one fixed
shift to each feed. Daylight saving is already in the seconds of a feed. A local time without an offset
is accepted when it names the same moment in all time zones of the network; else the request must give an
offset. A feed whose service window does not hold the requested time stays in the network, so that other
requests can use the same one. It has no departures to find. The result has `in_service: false` for it and
a diagnostic with its dates.

### Links between feeds

A link is a transfer between stops of two feeds. Straight-line links use the radius, speed and slack of
the request, like transfers inside a feed. Each link keeps the first reason that holds:

1. `same_id`: both stops have the same `stop_ifopt`, or the same global stop id;
2. `same_station`: their parent stations have the same id;
3. `same_name`: equal names after folding, at most 250 m apart;
4. `nearby`: within the radius.

A shared identifier counts only when the stops are at most 1 km apart. With a street dataset, a table of
routed links is built for each pair of feeds, with the same router, limits and minimum times as the
tables inside a feed. When one feed changes, only its pairs are rebuilt. A table names the import time of
both feeds and the profile. One that does not fit any more is left out and reported. A correction file
adds links with a time, or forbids them. An added link still obeys the transfer radius of the request,
with `distance_m` when given. A link with a stop that no feed has is reported.

```json
{"schema_version": 1,
 "links": [
   {"from": {"feed_id": "a", "stop_id": "1"}, "to": {"feed_id": "b", "stop_id": "9"}, "time_s": 90},
   {"from": {"feed_id": "a", "stop_id": "2"}, "to": {"feed_id": "b", "stop_id": "8"}, "forbidden": true}]}
```

### Duplicates

Two runs of different feeds are the same vehicle when the route name and mode are equal, the stops match
through `same_id`, `same_station` or `same_name` links or lie within 100 m, and every time differs by at
most 60 seconds. A run that is contained in the other one, as in a clipped feed, also counts; then the
longer run stays, and it takes over the live times of the shorter one. Of two equal runs, the one with
live data stays, then the one of a feed with live data, then of the feed with fewer stops (the local one),
then of the first feed id. A run that one feed cancels is cancelled in all. The others are hidden with the
same bit as a removed run. The result reports how many runs of which feed were
merged. `duplicates: "keep"` turns this off.

### Fares

Each leg is priced by the rules of its feed. A ticket never crosses to another feed, unless the fare model
of the request sets `transfer.across_feeds`. Amounts in different currencies are listed for each currency and
never added. Objectives that compare money (`cheapest`, `generalized_cost`, `pareto`, a cap or a budget)
need one currency: with mixed currencies the request must give `fares.currency` and
`fares.exchange_rates`. `fares.feeds` sets other rules for one feed.

The cost-aware search keeps each open ticket until its own rules close it. A rider can
return to a feed after using any number of other feeds and still use a valid transfer.
The search compares tickets separately for each feed or group of feeds that share a
ticket. It counts a cheaper journey's savings only once when comparing the tickets.

### Scale

The network shares the prepared feeds. Joining them costs a table of two bytes for each stop, the links,
and one bit for each run that is hidden. When runs are hidden, each feed they are in also has one bit for
each connection. Links and duplicates are kept for each pair of feeds, so a change of one feed does not
touch the pairs of the others.

| Network | Join | Links | Beside the feeds | One feed replaced | Same feeds again |
|---|---:|---:|---:|---:|---:|
| Groningen split by line into 3 feeds, all with all 9,512 stops | 23 ms | 90 ms, 664,356 links | 16.1 MB | 95 ms | 0.04 ms |
| Two of these parts and the Netherlands (56,667 stops, 4.3 million connections) | 269 ms | 105 ms, 708,892 links | 18.5 MB | 185 ms | 0.08 ms |

The feeds overlap fully, so the links and the duplicates are the worst case. The first row has no
duplicates. The time to join is paid by the first request.

The first route request over several feeds also builds one list of walks for each stop, out of the transfers
inside the feeds and the links. It leaves out walks to stops that no vehicle leaves and walks from stops
where none arrives. It took 44 ms and 11.1 MB for the first row, 97 ms and 31.1 MB for the second. It is
made again when a feed changes, and kept when only live data or edits change.

A route search first bounds the times at all stops with passes over the timetable in order of time. Over
several feeds, a pass reads the connections of each feed with the numbers of that feed, in slices as long as
the slack of a change. Nothing that happens in a slice in one feed can matter to another feed in the same
slice, so the feeds need no merge of single connections.

Times before and after these two changes and the work below, for the same requests and the same results:

| Query, mean (median) | Before | Now | One feed, own router, now |
|---|---:|---:|---:|
| Groningen in 3 parts, depart-at | 1.81 ms (1.40) | 0.61 ms (0.46) | 0.40 ms (0.32) |
| Groningen in 3 parts, arrive-by | 1.50 ms (1.29) | 0.50 ms (0.40) | 0.37 ms (0.30) |
| Groningen in 3 parts, 4 alternatives | 4.17 ms (2.34) | 1.51 ms (0.92) | |
| Groningen in 3 parts, service area of 45 minutes | 12.7 ms | 7.6 ms | 5.1 ms |
| Netherlands and 2 parts, depart-at | 6.90 ms (6.04) | 2.24 ms (1.74) | 1.85 ms (1.42) |
| Netherlands and 2 parts, arrive-by | 6.76 ms (5.73) | 2.28 ms (1.79) | 1.73 ms (1.36) |
| Netherlands and 2 parts, service area of 45 minutes | 9.0 ms | 6.9 ms | 5.8 ms |
| Groningen with live data, depart-at | 1.24 ms (0.92) | 0.50 ms (0.38) | 0.42 ms (0.34) |
| Netherlands with live data, depart-at | 10.1 ms (8.64) | 2.14 ms (1.66) | 1.88 ms (1.44) |

In the two rows with live data, the last column is a router rebuilt from the changed timetable. Each number is
the middle one of three runs, each of 200 (Groningen) or 100 pairs of stops. The runs of the old and the new
program alternated, on a machine with other load. All 2,065 results of the two programs, with alternatives,
fares, duplicates and live data, were byte for byte equal. Every journey had the same times and boardings as
in the one feed or the rebuilt router.

What is left of the difference comes from the stops. The three parts of Groningen all have all stops, so
there are three times as many stops to bound and to walk between, and a service area lists each of them:
26,363 stops, not 8,907. Fares are the exception. `fares.optimize` over the three parts took 139 ms in the
mean (median 0.81 ms), before 152 ms (2.27 ms), and about 2 ms on the one feed. Tickets do not cross feeds,
so the search has to keep many more combinations of price and open tickets.

Requests with one feed do not use the network. A search from a stop no longer repeats walks and boardings for
a later vehicle that can add nothing; this and cheaper distance calculations also serve one feed:

| One feed, mean of two runs | Before | Now |
|---|---:|---:|
| Groningen, depart-at | 0.50 ms | 0.42 ms |
| Groningen, arrive-by | 0.39 ms | 0.33 ms |
| Groningen, 4 alternatives | 1.05 ms | 0.82 ms |
| Groningen, service area of 60 minutes | 12.3 ms | 9.4 ms |
| Netherlands, depart-at | 2.01 ms | 1.86 ms |
| Netherlands, service area of 60 minutes | 21.5 ms | 16.5 ms |

The 11 result files of this comparison were byte for byte equal too.

Link tables with routed walks are built before use (`netweevil transit links build`). For the 3 parts in
Groningen, each pair took about 2 s and gave 113,548 links in a file of 4.9 MB.
