# Transit feed catalogue

NetWeevil has a catalogue of public transit feeds: about 2,980 feeds in 168
countries and states, of which about 2,320 are timetables that you can
import. You find a feed by name, country or area, and you download and import
it with one command. The catalogue is part of the program and works without a
network.

Each feed has an id `<region>/<name>`, such as `fi/hsl`. The region is a
country code (`fi`) or a country and state code (`us-ca`).

## Find a feed

```bash
netweevil transit catalog list hsl
netweevil transit catalog list --country FI --realtime
netweevil transit catalog list --bbox 24.5,60.1,25.3,60.4 --usable
netweevil transit catalog show fi/hsl
```

`list` has one line for each feed: the id, the publisher, the licence, and
marks such as `realtime` and `needs key`. `show` has the address, the source
of the entry, the licence, the options and the live data.

| Option of `list` | Meaning |
| --- | --- |
| `[FILTER]` | Part of the id, the publisher, an operator or the region name |
| `--country` | ISO 3166-1 code |
| `--bbox` | Feeds whose known extent meets the box |
| `--realtime` | Feeds with live data |
| `--kind` | `gtfs`, `gtfs-flex`, `gbfs`, `siri`, `siri-json`, `netex`, `gtfs-rt` |
| `--usable` | Timetables that can be downloaded and imported |
| `--json` | One JSON document |

The catalogue does not know the extent of each feed. With `--bbox` the
command says how many feeds it left out for that reason. Feeds of other kinds
than `gtfs` are in the list, but NetWeevil cannot route with them.

## Download and import

```bash
netweevil transit fetch fi/hsl --import --name hsl --service-start 2026-12-14
```

The command shows the licence, downloads the file to `datasets/`, checks it
and imports it. Without `--import` it only keeps the zip file. `--import`
takes the service window, the timetable layout and the region options of
[`transit import`](transit.md#import-a-gtfs-feed).

| Option of `fetch` | Meaning |
| --- | --- |
| `<FEEDS>...` | Feed ids, or a region such as `fi` for all its usable feeds |
| `--country` | All usable timetables of a country |
| `--dry-run` | Show the feeds, licences and sizes, and download nothing |
| `--out` | Directory for the zip files. Default: `datasets` |
| `--yes` | Download several feeds without a question |
| `--import` | Import the downloaded feeds |
| `--update` | Ask for newer files, and import changed feeds again |
| `--mirror` | Allow the [copy of Transitous](#the-mirror) |
| `--realtime`, `--no-realtime` | Keep, or leave out, the details that [live data](#live-data) needs. Default: keep them when the catalogue has live data for the feed |
| `--force` | Download again, also when the file is current |
| `--sizes` | Ask for the size of each file, also for more than 50 feeds |

For several feeds, the command first shows the number of feeds and the known
total size. It then asks for permission. Without a terminal it needs `--yes`.
A feed that fails does not stop the others. The command ends with a list of
the failures and a non-zero exit code.

A download continues after an interruption. The old file stays until the new
one is complete and correct. The check refuses web pages, incomplete
archives, archives without the GTFS tables, unsafe paths, and archives that
expand to an unreasonable size. An import that would have no trips fails and
keeps the old feed.

### Update the feeds

```bash
netweevil transit fetch --update
netweevil transit fetch fi/hsl --update --service-start 2027-01-04
```

Without ids the command asks for all fetched feeds. A server that supports it
answers only "not changed". A changed feed is imported again with the options
of its first import. When a new edition does not have stops that a stop
binding names, NetWeevil leaves these bindings out and tells you. It also
tells you which transfer tables to build again.

## Use a feed directly

A command that takes `--feed` also takes a feed of the catalogue:

```bash
netweevil analyze transit-route --feed catalog:fi/hsl --request request.json
```

The first use downloads the feed and imports 8 service days, from one day
before the date of the request. Later uses read the stored feed. A request
for a date outside the stored days imports the file again. NetWeevil prints
each of these steps.

`--offline` forbids the network. The feed must then be in the workspace, or
its file must be downloaded.

| Command | With `catalog:<region>/<name>` |
| --- | --- |
| `analyze transit-route`, `analyze transit-batch`, `bench transit` | The days of the requests. `catalog:<region>` gives all usable feeds of the region |
| `analyze location-allocation` | The days of the transit modes. `catalog:<region>` gives all feeds of the region. A mode names the feed as `fi_hsl` |
| `transit bindings apply`, `transit transfers build` | The stored feed, with the days that it has |
| `transit links list`, `transit links build` | The stored feeds. `catalog:<region>` gives the stored feeds of the region |
| `transit feed-set save` | The set keeps the name. The feeds are fetched when a command uses the set |
| `transit realtime add`, `remove`, `check` | The stored feed |
| `api serve --transit-feed` | The days around today, before the service starts. `catalog:<region>` gives all feeds of the region |

`transit bindings apply` and `transit transfers build` change one feed.
`catalog:fi` with these is an error that lists the feeds of the region,
unless the region has only one.

### Several feeds

Repeat `--feed`, or name a region, to search feeds as
[one network](transit.md#journeys-over-several-feeds):

```bash
netweevil analyze transit-route --feed catalog:fi/nysse --feed catalog:fi/digitraffic \
  --feed catalog:fi/hsl --request request.json
netweevil analyze transit-route --feed catalog:fi --request request.json
```

A feed of a region that cannot be fetched gives a warning, and the others are
used. A feed that you name by its own id must work. A region can have many
feeds: `transit fetch fi --dry-run` shows them with their sizes.

## Live data

The catalogue links live data (GTFS Realtime) to its timetables. `transit
catalog list --realtime` shows the feeds that have it. You add no address:

```bash
netweevil transit fetch fi/hsl --import
netweevil analyze transit-route --feed catalog:fi/hsl --realtime auto --request request.json
netweevil api serve --transit-feed catalog:fi/hsl --transit-realtime
```

- The import keeps the details that live data needs when the catalogue has
  live data for the feed. They add 2 % to 5 % to the file. `--no-realtime`
  leaves them out. A feed that was imported without them says that it must be
  imported again with `--realtime`.
- A source that needs a key uses [your own key](#keys). Without it, the feed
  has no live data. The result, or `GET /v1/transit-realtime`, then names the
  feed and the page to get a key. NetWeevil reads the key for each request to
  the source, so a running server takes a new key from the file.
- Sources that have only vehicle positions are not read.
- Sources that you add with `transit realtime add` are used too. An added
  source with the same address takes the place of the one of the catalogue.
- `transit realtime list` shows all sources, and `transit realtime check
  catalog:fi/hsl` reads them once.
- `--offline` reads no live data.

The id of the stored feed is `<region>_<name>`, such as `fi_hsl`. An id with
other characters than letters, digits, `-` and `_` gets a short hash at its
end.

## The API

| Operation | Purpose |
| --- | --- |
| `GET /v1/transit-catalog` | Search: `q`, `country`, `region`, `bbox`, `realtime`, `kind`, `usable`, `limit`, `offset` |
| `GET /v1/transit-catalog/feeds/{region}/{name}` | One feed |
| `POST /v1/transit-catalog/import` | Start a job that downloads, imports and loads feeds |

```bash
curl -X POST http://127.0.0.1:8080/v1/transit-catalog/import \
  -H 'content-type: application/json' \
  --data @examples/api/transit_catalog_import.json
```

A request names feeds by id. It cannot give an address or a key. A route
request never starts a download: a request with `catalog:fi/hsl` gives a 404
that names the import operation until the feed is loaded. Then both
`fi_hsl` and `catalog:fi/hsl` work, in `feed_id`, `feed_ids` and feed sets.
`catalog:fi` is all loaded feeds of the region. `service.feeds_not_loaded`
then lists the usable feeds of the region that the server does not have. See
the [API reference](../api/index.md).

## Keys

Some publishers give data only with a key of your own. `show` says so and
names the page where you can get one. Give the key in an environment variable
or in a file.

```bash
export NETWEEVIL_FEED_KEY_FI_FINTRAFFIC='your key'
```

`transit catalog show` prints the name of the variable. A feed with more than
one value has one variable for each, with two underscores and the name of the
value at the end.

The file is `.netweevil/transit_catalog/credentials.toml`, or the file that
`NETWEEVIL_FEED_CREDENTIALS` names. NetWeevil refuses a file that other users
can read. Set the permissions with `chmod 600`.

```toml
["fi/fintraffic"]
key = "your key"

# One key for all feeds of a host.
["host:api.example.org"]
key = "your key"
```

| Where the key goes | Value |
| --- | --- |
| A header | The whole header value, for example `Bearer abc` |
| A part of the address | The value only |
| A login | `user:password` |
| An address that is not public | The whole address |

NetWeevil does not write keys to manifests, logs, errors or API results, also
not when a key is part of an address. It does not send a key to another host
when the server redirects.

The public lists contain some keys of their maintainers. Some are encrypted;
NetWeevil cannot read them and never sends the encrypted text. Some are plain
text; NetWeevil removes them when it builds the catalogue. You need your own
key for all of these feeds.

## Licences and attribution

Each publisher sets the licence of its feed. You must follow it.

- `list`, `show` and `fetch` show the licence before a download. A licence
  that the catalogue does not have is `unknown`. Ask the publisher before you
  use or publish results from such a feed.
- The manifest of an imported feed has the catalogue id and revision, the
  address, the time of the download, the SHA-256 of the file, the licence and
  the attribution.
- Results have a `credit` with the feed, the licence and the attribution
  text. Results over several feeds have `credits`, with one entry for each
  feed. The CLI prints them. Show this text with the results that you
  publish.

The catalogue comes from three projects:

- **Transitous** (<https://transitous.org>): the feed list, which says which
  feeds exist and how to use them.
- **Transitland Atlas** (<https://github.com/transitland/transitland-atlas>):
  addresses and licences of the feeds that the list refers to. Its licence is
  CC-BY-4.0.
- **Mobility Database** (<https://mobilitydatabase.org>): addresses, licences
  and extents of the feeds that the list refers to.

NetWeevil uses the Transitous feed list. These projects do not endorse
NetWeevil. The file `NOTICE-feed-catalogues.md` in the repository has the
details.

### The mirror

Transitous keeps copies of the files. NetWeevil downloads from the publisher
first. It uses the copy only when the publisher fails and you give
`--mirror`. The manifest says which source the file came from.

!!! warning
    The operators of Transitous do not allow commercial use of their service.
    Read their terms before you use `--mirror`, above all for commercial
    work. Do not copy the whole mirror.

NetWeevil asks the mirror for one file at a time and keeps the files. The
copies are already filtered for the Transitous service. NetWeevil does not
apply the options of the list a second time.

## Options of the feed list

The list has import options for some feeds.

| Option | NetWeevil |
| --- | --- |
| `drop-agency-names`, `keep-agency-names` | Applied. Other feeds have these agencies, so results have no double trips |
| `drop-shapes` | Applied |
| Request headers | Applied |
| `extend-calendar` | Only with `--extend-calendar`, because the added days are not from the publisher |
| `fix`, `script`, `function` and others | Not applied. `show` and the import name them |

Feeds that need an FTP download, a POST request or a program of the project
are in the list but not usable.

## Update the catalogue

```bash
netweevil transit catalog update
```

The command downloads the current lists and builds the catalogue on your
computer. It writes it to `.netweevil/transit_catalog/`. The old catalogue
stays in use until the new one is complete. Delete
`.netweevil/transit_catalog/catalog.json.gz` to go back to the catalogue of
the program.

The ids are stable. When a region has several feeds of one name, the first
timetable in use has the plain id, and the others have `~2`, `~3` and so on
in the order of the list. Live data belongs to the timetable of the same name
in the same region.

## In the browser app

The [browser app](browser-app.md#feed-catalogue) runs the engine in the
page. It searches the same catalogue, which it loads as a file of 342 kB on
first use, and downloads feeds from the page straight into the browser's
storage. The page imports them; no server takes part.

A browser sends a request to another site only when that site allows it
with CORS headers. Tested on 2026-12-11 with one request each:

| Feed | Timetable | Live data |
| --- | --- | --- |
| `fi/hsl` | Refused (`infopalvelut.storage.hsldev.com`) | Refused (`realtime.hsl.fi`) |
| `fi/digitraffic` | Works (`rata.digitraffic.fi`) | Works |
| `fr/reseau-urbain-mat` | Works (`data.gouv.fr`, redirected to `static.data.gouv.fr`) | Works (`proxy.transport.data.gouv.fr`) |
| `fr/breizhgo-ter` | Works (`data.gouv.fr`, redirected to `korrigo.bzh`) | None |
| `es/Metro-Bilbao` | Refused | Refused |

When a server refuses, the panel says so and names the host. Two ways work
then:

- **A file that you downloaded.** Download the zip with your own browser or
  tool and choose it in the import form. The page checks it and imports it
  as the download of that feed.
- **The local proxy.** Run it on your own computer and enter its address
  under "Feeds and sets":

  ```bash
  python3 scripts/feed_proxy.py --origin https://your-host.example
  ```

  It listens on `127.0.0.1:8737` and answers only pages of the origins that
  you give, and pages on `localhost`. It forwards requests only to public
  addresses and does not follow redirects. It keeps nothing, and it logs
  only the host and the status. It needs only the Python standard library.

There is no hosted proxy. The page follows these rules:

- Keys that you enter are kept in the browser's storage only (the
  workspace in the browser, not exports). They are not written to logs or
  errors.
- A key goes only to the host of the address that it belongs to, through the
  local proxy if you use one. A request with a key asks the browser not to
  follow redirects (`redirect: "error"`), so a key never reaches another
  host. The engine follows redirects itself with the rules of
  [Keys](#keys).
- Requests carry no cookies and no referrer. Browsers do not allow the page
  to set `User-Agent`.
- Errors name the host only, never the address.

Live data is read from the page every 30 seconds or more while the page is
visible, and only when a transit tool has "Live data" on `auto` or
`required`, or you start it under "Live data".

## Design choices

- `crates/feeds` has the catalogue and no network code. `crates/fetch` has
  the HTTP code behind the trait `HttpTransport`, so another host can give
  its own. `crates/feedstore` joins them to the workspace.
- Maintainers rebuild the embedded catalogue with
  `scripts/build_feed_catalog.sh`. The same sources give the same bytes. The
  file has 342 kB.
- A download asks a server again only after the interval that the list gives,
  if it gives one. `--force` ignores it.
- NetWeevil downloads at most four feeds at a time and one from each host. It
  tries a failed request four times and follows `Retry-After`.
- A first use with `catalog:` stores 8 days, because most feeds are small and
  a second request for the same week must not download again. When a new date
  is near the stored days, the stored window grows to hold both, up to 21
  days. A request file may span up to 62 days.

## Related pages

- [Transit](transit.md)
- [Browser app](browser-app.md)
- [State directory](../concepts/state-layout.md)
