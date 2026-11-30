use serde::Deserialize;

use crate::style::{self, StyleSpec};

use super::util::tiles::{
    fetch_text_cached, fetch_text_fresh, invalidate_text_cache, prune_tile_builds,
};

/// The map's style JSON. Its own `sources`/`sprite` fields (not any hardcoded URL here) drive
/// which tile source and sprite sheet get fetched — see [`resolve_style`].
const STYLE_URL: &str = "https://openmaptiles.geo.data.gouv.fr/styles/osm-bright/style.json";
/// The dark style night mode draws (see `MapController::night`): same tiles and schema.
pub const NIGHT_STYLE_URL: &str =
    "https://openmaptiles.geo.data.gouv.fr/styles/dark-matter/style.json";

/// The app's own tiles (`tools/tiles`): the OpenMapTiles schema the style expects plus the
/// `transit_lines` and `poi_details` layers. France only.
const TILE_URL: &str = "https://map.carnot.cc/rusty_map/{z}/{x}/{y}";

/// [`TILE_URL`]'s TileJSON, which tells the tiles' build (see [`own_tiles_build`]).
const TILEJSON_URL: &str = "https://map.carnot.cc/rusty_map";

/// How long launch waits for [`TILEJSON_URL`] before going on with the copy it has.
const TILEJSON_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Environment variable overriding [`TILE_URL`] with another `…/{z}/{x}/{y}…` template in the
/// same schema; `style` keeps the style's own source (data.gouv.fr, whole planet).
const TILE_URL_ENV: &str = "RUSTY_MAP_TILE_URL";

/// What night mode draws while the dark style is still loading: just dark-matter's near-black
/// background. The built-in default style is a day one, and showing it first made the map flash
/// bright at night on launch.
pub fn dark_placeholder() -> StyleSpec {
    let mut placeholder = style::default::default_style();
    placeholder.layers = vec![style::StyleLayer::Background(style::BgLayer {
        color: freya::engine::prelude::Color::from_rgb(12, 12, 12),
    })];
    placeholder
}

/// Fetches (with a permanent disk cache, like tiles) and parses the real style at [`STYLE_URL`],
/// falling back to `style::default::default_style()` on any network or parse error. A cached copy
/// that fails to parse is deleted and refetched once — a corrupt cache file must not permanently
/// pin the fallback style.
pub async fn load_style() -> StyleSpec {
    load_style_at(STYLE_URL).await
}

/// [`load_style`] for the style at `url`.
pub async fn load_style_at(url: &str) -> StyleSpec {
    // Tracks, private roads and cycleways told apart from streets (see `style::ways`), and no
    // boundaries along the shore (see `style::boundaries`).
    let night = url == NIGHT_STYLE_URL;
    let parse = |json: &str| {
        style::parser::parse_style(&style::boundaries::adapt(&style::ways::adapt(json, night)))
    };
    match fetch_text_cached(url.to_string()).await {
        Ok(json) => match parse(&json) {
            Ok(parsed) => {
                log::info!("[style] loaded {url}");
                return resolve_style(parsed).await;
            }
            Err(err) => {
                log::warn!("[style] cached parse failed ({err}), invalidating and refetching");
                invalidate_text_cache(url.to_string()).await;
                if let Ok(json) = fetch_text_cached(url.to_string()).await
                    && let Ok(parsed) = parse(&json)
                {
                    log::info!("[style] loaded {url} after cache invalidation");
                    return resolve_style(parsed).await;
                }
                log::warn!("[style] refetch failed too, using default");
            }
        },
        Err(err) => log::warn!("[style] fetch failed, using default: {err:?}"),
    }
    style::default::default_style()
}

/// Turns a [`style::parser::ParsedStyle`]'s raw source info into a final [`StyleSpec`]: an
/// inline `tiles` template is used as-is, a `url`-indirected source needs a further TileJSON
/// fetch to pull its `tiles[0]` out. Either side failing falls back to the same
/// `shortbread_v1` source `style::default::default_style()` uses — a style with the wrong tile
/// source renders nothing (source schema and style layers must agree), so silently keeping a
/// hardcoded template here would just reproduce that bug for the next style swap.
async fn resolve_style(parsed: style::parser::ParsedStyle) -> StyleSpec {
    let mut tiles_template = parsed.source.tiles_template;
    let mut min_zoom = parsed.source.min_zoom;
    let mut max_zoom = parsed.source.max_zoom;

    // A TileJSON fetch is only needed for whatever the inline source didn't already give us.
    if let Some(url) = parsed.source.tilejson_url
        && (tiles_template.is_none() || min_zoom.is_none() || max_zoom.is_none())
    {
        match fetch_text_cached(url.clone()).await {
            Ok(json) => match parse_tilejson(&json) {
                Ok(tj) => {
                    tiles_template = tiles_template.or(tj.tiles_template);
                    min_zoom = min_zoom.or(tj.min_zoom);
                    max_zoom = max_zoom.or(tj.max_zoom);
                }
                Err(err) => {
                    log::warn!("[style] TileJSON parse failed ({err}), using default source")
                }
            },
            Err(err) => log::warn!("[style] TileJSON fetch failed ({err:?}), using default source"),
        }
    }

    // Our own tiles, in the same OpenMapTiles schema, replace the style's source — in France,
    // which is all they cover: elsewhere the style's own (whole planet) source still draws.
    let (tile_url_template, fallback_tile_url_template) = match std::env::var(TILE_URL_ENV) {
        Ok(url) if url == "style" => (
            tiles_template.unwrap_or_else(|| {
                log::warn!("[style] no usable vector source, using default source");
                style::default::DEFAULT_TILE_URL_TEMPLATE.to_string()
            }),
            None,
        ),
        Ok(url) if !url.is_empty() => {
            log::info!("[style] tiles from {TILE_URL_ENV}: {url}");
            (url, None)
        }
        _ => {
            // Tagged with the tiles' build: a rebuilt map (new data, new layers) caches apart
            // from the old one instead of hiding behind it wherever the map was seen before.
            let template = match own_tiles_build().await {
                Some(build) => format!("{TILE_URL}?v={build}"),
                None => TILE_URL.to_string(),
            };
            prune_tile_builds(template.clone()).await;
            (template, tiles_template)
        }
    };

    StyleSpec {
        layers: parsed.layers,
        tile_url_template,
        fallback_tile_url_template,
        sprite_url: parsed.source.sprite_url,
        min_zoom: min_zoom
            .map(|z| z as f32)
            .unwrap_or(style::default::DEFAULT_MIN_ZOOM),
        max_real_zoom: max_zoom
            .map(|z| z as u32)
            .unwrap_or(style::default::DEFAULT_MAX_REAL_ZOOM),
        poi_filter: None,
        icon_min_zoom: crate::util::labels::ICON_MIN_ZOOM,
        pick_transit_lines: false,
    }
}

/// A short tag for the build of the app's own tiles, from their TileJSON (fresh when the server
/// answers, else the copy from the last time it did): the OSM data it was made from, the
/// layers it has, and the Planetiler that made it. `None` without any copy (first launch
/// offline).
async fn own_tiles_build() -> Option<String> {
    let json = fetch_text_fresh(TILEJSON_URL.to_string(), TILEJSON_TIMEOUT).await.ok()?;
    let tilejson: serde_json::Value = serde_json::from_str(&json).ok()?;
    let field = |key: &str| tilejson.get(key).map(|value| value.to_string()).unwrap_or_default();
    let mut layers: Vec<String> = tilejson
        .get("vector_layers")
        .and_then(serde_json::Value::as_array)
        .map(|layers| {
            layers
                .iter()
                .filter_map(|layer| Some(layer.get("id")?.as_str()?.to_string()))
                .collect()
        })
        .unwrap_or_default();
    layers.sort();
    let identity = [
        field("planetiler:osm:osmosisreplicationseq"),
        field("planetiler:osm:osmosisreplicationtime"),
        field("planetiler:githash"),
        field("version"),
        layers.join(","),
    ]
    .join("|");
    // FNV-1a: the same tag on every run and Rust version, unlike `DefaultHasher`.
    let hash = identity.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let build = format!("{:08x}", hash >> 32);
    log::info!("[style] own tiles build {build}");
    Some(build)
}

/// The [TileJSON spec](https://github.com/mapbox/tilejson-spec) fields this app needs — fixed
/// shape, unlike the style JSON's `layers` (see `style::parser`'s `StyleDocument` doc comment),
/// so a plain `Deserialize` struct fits directly.
#[derive(Deserialize, Default)]
struct TileJson {
    #[serde(default)]
    tiles: Vec<String>,
    minzoom: Option<f64>,
    maxzoom: Option<f64>,
}

struct ResolvedTileJson {
    tiles_template: Option<String>,
    min_zoom: Option<f64>,
    max_zoom: Option<f64>,
}

fn parse_tilejson(json: &str) -> Result<ResolvedTileJson, serde_json::Error> {
    let tj: TileJson = serde_json::from_str(json)?;
    Ok(ResolvedTileJson {
        tiles_template: tj.tiles.into_iter().next(),
        min_zoom: tj.minzoom,
        max_zoom: tj.maxzoom,
    })
}
