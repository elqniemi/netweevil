# Transit feed catalogues

NetWeevil contains a catalogue of public transit feeds
(`crates/feeds/data/catalog.json.gz`). It is built from the sources below.
`netweevil transit catalog show <feed>` names the source of each entry.

| Source | Project | Licence of the data | What NetWeevil uses |
| --- | --- | --- | --- |
| Feed list of Transitous | <https://github.com/public-transport/transitous> | CC0-1.0 | The JSON files of `feeds/`: which feeds exist, their options, licences and live data |
| `license.json` of Transitous | <https://api.transitous.org/gtfs/license.json> | No licence stated | File names, licences and attribution texts |
| Transitland Atlas | <https://github.com/transitland/transitland-atlas>, <https://www.transit.land> | [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/) | Addresses, licences and operators of the DMFR records that the feed list names |
| Mobility Database | <https://mobilitydatabase.org> | CC0-1.0 | Addresses, licences and extents of the records that the feed list names |

NetWeevil changed the data: it joins the sources into one file, keeps only
the records that the feed list names, and removes access keys.

NetWeevil uses the Transitous feed list. NetWeevil contains no program code
of these projects. The projects do not endorse NetWeevil and do not support
it.

The timetables are not part of NetWeevil. Each publisher sets the licence of
its feed. NetWeevil shows the licence before a download and the attribution
with the results. You must follow the licence of each feed that you use.
