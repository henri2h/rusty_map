# Self-hosted tiles

`just build` turns an OpenStreetMap extract into one vector tile archive, `rusty_map.pmtiles`,
holding everything the app needs from the map:

| Layers | Content |
|---|---|
| OpenMapTiles schema (`water`, `transportation`, `poi`, …) | The base map — what the osm-bright style draws, same layout as the data.gouv.fr tiles |
| `transit_lines` | Public-transport lines with their number, colour and name |
| `poi_details` (z14) | The OSM tags the place drawer shows, so a tapped POI needs no network request |
| `bike_ways` | Every way a bike can take, with how it rides (the map's Bikes layer) |
| `bike_routes` | Signed cycle routes (EuroVelo, national, regional, local, mountain bike) |
| `road_access` (z13–14) | Roads closed to cars that OpenMapTiles shows as open (`access=private`…) |

Bike repair stations, repair shops and pumps are added to OpenMapTiles' `poi` layer (it has bike
shops, parking and rental, not those). All of it comes out of one Planetiler run
(`RustyMapTiles.java`: Planetiler's OpenMapTiles profile with extra layer handlers), so the app
has a single tile source.

## `transit_lines`

One feature per stretch of track or road used by the same set of lines, from OSM route
relations (`type=route`, `route=train|subway|light_rail|tram|monorail|funicular`, plus
`bus|trolleybus` when `BUS=true`). A line's directions are collapsed into one entry, named and
coloured after the line's `route_master` when it has one.

| Attribute | Example |
|---|---|
| `mode` | `subway` — the most important mode on that stretch |
| `route_count` | `2` |
| `route_<n>_ref` | `1` |
| `route_<n>_colour` | `#ffbe00` |
| `route_<n>_name` | `Ligne 1 : La Défense (Grande Arche) ↔ Château de Vincennes` |
| `route_<n>_network` | `Métro de Paris` |
| `route_<n>_mode` | `subway` |
| `route_<n>_id` | `3328695` — the line's `route_master` relation |

`n` goes from 1 to 12, rail first. Train lines appear from z5, metro/tram from z9, buses from
z12.

## `poi_details`

At z14 only (the app over-zooms past it), one point per point of interest (anything with an
`amenity`, `shop`, `tourism`, `office`, `healthcare`, … key, or a bus stop) with `osm_type`
(`node`/`way`/`relation`), `osm_id` and `name`, plus **every other OSM tag** of the element
except noise: name translations and variants (`name:*`, `*_name`), `source*`, `note*`, `fixme`,
`created_by`, `*:wikidata`/`*:wikipedia`, `mapillary`, `not:*`. Values are cut at 600
characters. An element whose only tags say what it is (`amenity=bench`) gets no point — the app
asks the OSM API for those. The OpenMapTiles `poi` feature id encodes the same element
(`osm_id * 10 + 1|2|3`), which is how the app joins a tapped POI to its details — so a point is
kept only when its tile has that icon (most elements with a POI key get none: plain buildings,
benches, platform ways…).

The `poi` layer itself loses its unnamed `swimming_pool`, `gate`, `lift_gate`, `waste_basket`
and `bollard` icons (hundreds per city tile, nobody looks for them); unnamed parking stays.

Wikipedia/Wikidata *links* therefore work offline; the article intro and photo still come from
Wikipedia/Wikimedia when the drawer shows them.

## `bike_ways`

OpenMapTiles' `transportation` keeps a way's `class`, a paved/unpaved `surface` and
`access=no`: a forest track closed to cars, a gravel path and a lane painted on a main road look
alike. This layer carries what tells a rider apart:

| Attribute | Values |
|---|---|
| `kind` | `cycleway`, `path`, `footway` (bikes allowed), `bridleway`, `track`, `road` (a road with cycle infrastructure or open to bikes both ways) |
| `highway` | the OSM value, for `road`s |
| `cycleway` | `track`, `lane`, `busway`, `shared_lane` — the best of both sides (roads) |
| `contraflow` | `true`: a one-way street open to bikes both ways |
| `bicycle` | `designated`, `yes`, `permissive`, `dismount` |
| `motor` | `no`, `private`, `agricultural`, `forestry`: closed to cars and motorbikes (tracks, roads) |
| `surface` | `paved`, `cobbles`, `compacted`, `gravel`, `ground`, `unpaved` (OSM's values grouped) |
| `smoothness` | OSM's, `excellent` … `impassable` |
| `tracktype` | `grade1` (paved) … `grade5` (soft) |
| `mtb_scale` | 0 … 6, from `mtb:scale` |
| `lit` | `true` |

Ways closed to bikes (`bicycle=no`, or `access`/`vehicle` `no`/`private` without a `bicycle`
exception) are left out. Cycleways from z11, roads from z12, tracks and paths from z13.

## `bike_routes`

One feature per stretch of way used by the same cycle routes (`route=bicycle|mtb` relations),
like `transit_lines`: `route_count`, and `route_<n>_network` (`icn`, `ncn`, `rcn`, `lcn`, `mtb`),
`route_<n>_ref`, `route_<n>_name`, `route_<n>_id` for n = 1..6, longest-distance network first.
A route's stages (separate relations sharing a `ref`) count once. EuroVelo from z5, national
from z6, regional from z8, the rest from z10.

Measured on Corsica (34 MB extract): both layers add 3.5 MB.

## Bike stops in `poi`

Points with `class=bicycle` (the bike icon) at the lowest rank (30, drawn where there's room)
and `subclass` `bicycle_repair_station` (`amenity=bicycle_repair_station`),
`bicycle_repair_shop` (a `shop`/`craft` other than a bike shop that mends bikes:
`service:bicycle:repair=yes`, or a `shop=repair` with a pump) or `bicycle_pump` (a free-standing
`service:bicycle:pump=yes`). z14 only; their tags are in `poi_details` like any POI's. Alsace has
80 repair stations, 8 repair shops and 6 pumps.

## `road_access`

Roads (not tracks: those are in `bike_ways`) closed to cars and motorbikes, `motor` = `no`,
`private`, `agricultural` or `forestry`, from the most specific of `motorcar`, `motor_vehicle`,
`vehicle` and `access` that says anything. OpenMapTiles' `transportation` keeps only
`access=no`; private roads are ten times as common (Alsace: ~10,900 against ~1,000). The app
draws grey dashes along them (brown for farm and forestry roads). Measured on Alsace (132 MB
extract): all the bike layers, stops and this one add about 10 MB.

## Building

Two [just](https://just.systems) recipes (`justfile`), so the slow download (about an hour for
France) only runs when the data needs refreshing:

```sh
just fetch           # downloads Planetiler, the OSM extract and the other sources into work/
just build           # writes out/rusty_map.pmtiles from them, offline
```

| Variable | Default | |
|---|---|---|
| `AREA` | `europe/france` | Geofabrik extract path |
| `JAVA_HEAP` | `16g` | Java heap for Planetiler |
| `WORK` | `work/` next to `justfile` | Downloads and temporary files |
| `OUT` | `out/` next to `justfile` | Finished archive |
| `BUS` | `true` | Include bus lines |

Needs just, Java 21+ and curl. `fetch` only re-downloads the extract when Geofabrik has a newer
one, so a weekly cron job is enough to stay current (Geofabrik updates daily):

```cron
0 3 * * 1  cd /path/to/tiles && just fetch build && docker compose restart martin
```

Measured on Île-de-France (339 MB extract, 16 cores): 168 MB archive (transit lines ≈ 8 MB,
POI details ≈ 10 MB of that), 65 s, 8 GB peak memory; the densest Paris tile is 870 KB
gzipped. France (5.1 GB extract) is roughly 15× the input: expect a few GB, ~20–40 min,
16–24 GB RAM, and ~40 GB of free disk for the extract, Planetiler's temporary files and the
output.

## Serving

`compose.yaml` runs [Martin](https://maplibre.org/martin/) (config: `martin.yaml`) next to a
PostGIS database, serving the archive as `/rusty_map/{z}/{x}/{y}` on `127.0.0.1:3000` — put a
reverse proxy in front for HTTPS and caching:

```sh
cp .env.example .env     # then set POSTGRES_PASSWORD (openssl rand -hex 24)
docker compose up -d     # Martin starts once the database is healthy
```

`just build` swaps in the new archive by renaming, which Martin won't notice while it holds the old
file open — restart it after each build (the cron line above does).

Point the app at it with:

```sh
RUSTY_MAP_TILE_URL='https://tiles.example.org/rusty_map/{z}/{x}/{y}' cargo run
```

## Licence

- The data is OpenStreetMap's, under the [ODbL](https://opendatacommons.org/licenses/odbl/):
  the archive is a derivative database. Credit "© OpenStreetMap contributors" wherever it is
  shown, and keep this directory (the method to rebuild it) published.
- The base map follows the [OpenMapTiles schema](https://github.com/openmaptiles/openmaptiles#license),
  whose terms ask maps using it to credit "© OpenMapTiles" as well.
