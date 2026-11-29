//! Speed cameras on a driving route, as danger zones: the Ministère de l'Intérieur's list of
//! fixed cameras (data.gouv.fr, "Liste des radars fixes en France", Licence Ouverte), turned into
//! stretches of the route each holding a camera somewhere inside.
//!
//! Zones, not points: French law (Code de la route R413-15, since the January 2012 decree) treats
//! warning a driver of a camera's exact spot like a radar detector. Legal assistants announce a
//! zone instead — about 4 km on motorways, 2 km on other roads, 300 m in town — whose ends don't
//! give the camera away. The cameras' own points are never shown.

use std::sync::{Arc, OnceLock};

use serde::Deserialize;

use map_component::util::tiles::{FetchError, client, fetch_bytes_cached};

use super::{geo::project_on_segment, route::Route};
use crate::components::transit::on_background;

/// A stretch of the route with a camera somewhere in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DangerZone {
    /// Metres along the route.
    pub start_m: f64,
    pub end_m: f64,
    /// The cameras' limit, km/h, when the list gives it (the lowest, for merged zones).
    pub limit_kmh: Option<u16>,
}

/// A fixed speed camera.
#[derive(Clone, Copy, Debug)]
struct Camera {
    /// A hash of the list's camera number (some aren't numeric: `FE389501`).
    id: u32,
    lat: f64,
    lon: f64,
    limit_kmh: Option<u16>,
    /// How far off its coordinates may be (metres): some are rounded to 3 decimals, ~55 m.
    rounding_m: f64,
}

const DATASET_API: &str =
    "https://www.data.gouv.fr/api/1/datasets/liste-des-radars-fixes-en-france/";
/// The list's speed cameras; red-light (ETFR) and level-crossing (ETPN) ones aren't about speed.
const SPEED_TYPES: &[&str] = &["ETF", "ETD", "ETT", "ETU", "ETVM"];
/// A camera this close to the route (metres) is on it. No direction in the list: one on the
/// other carriageway counts too, as with every zone-based assistant.
const ON_ROUTE_M: f64 = 30.0;
/// Coordinates with fewer decimals than this (~550 m or worse) can't place a camera on a road.
const MIN_DECIMALS: usize = 3;

/// The list, once loaded.
static CAMERAS: OnceLock<Arc<Vec<Camera>>> = OnceLock::new();

/// `route` with its danger zones (driving). A bonus like speed limits: failing leaves it as it
/// was.
pub async fn with_danger_zones(mut route: Route) -> Route {
    if route.profile != super::route::Profile::Car || !route.danger_zones.is_empty() {
        return route;
    }
    let cameras = match cameras().await {
        Ok(cameras) => cameras,
        Err(err) => {
            log::info!("[navigation] no speed cameras ({err:?})");
            return route;
        }
    };
    let points = route.points.clone();
    let along = route.along.clone();
    let limits = route.speed_limits.clone();
    match on_background(async move { Ok(danger_zones(&points, &along, &limits, &cameras)) }).await {
        Ok(zones) => {
            log::info!("[navigation] {} danger zones", zones.len());
            route.danger_zones = zones;
        }
        Err(err) => log::info!("[navigation] danger zones failed ({err:?})"),
    }
    route
}

/// The camera list: from memory, else the newest file the dataset lists (cached on disk under
/// its dated URL), else the last one that worked when data.gouv.fr can't be reached.
async fn cameras() -> Result<Arc<Vec<Camera>>, FetchError> {
    if let Some(cameras) = CAMERAS.get() {
        return Ok(cameras.clone());
    }
    let url = match on_background(newest_csv_url()).await {
        Ok(url) => {
            remember_url(&url);
            url
        }
        Err(err) => remembered_url().ok_or(err)?,
    };
    let bytes = fetch_bytes_cached(url).await?;
    let cameras = Arc::new(parse(&bytes));
    if cameras.is_empty() {
        return Err(FetchError::InvalidData);
    }
    Ok(CAMERAS.get_or_init(|| cameras).clone())
}

#[derive(Deserialize)]
struct DatasetJson {
    resources: Vec<ResourceJson>,
}

#[derive(Deserialize)]
struct ResourceJson {
    format: String,
    url: String,
    #[serde(default)]
    last_modified: String,
}

/// The newest CSV the dataset lists.
async fn newest_csv_url() -> Result<String, FetchError> {
    let response = client()
        .get(DATASET_API)
        .send()
        .await
        .map_err(FetchError::Network)?;
    if !response.status().is_success() {
        return Err(FetchError::Http(response.status().as_u16()));
    }
    let text = response.text().await.map_err(FetchError::Network)?;
    let dataset: DatasetJson = serde_json::from_str(&text).map_err(|_| FetchError::InvalidData)?;
    dataset
        .resources
        .into_iter()
        .filter(|resource| resource.format.eq_ignore_ascii_case("csv"))
        .max_by(|a, b| a.last_modified.cmp(&b.last_modified))
        .map(|resource| resource.url)
        .ok_or(FetchError::InvalidData)
}

fn url_file() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("rusty_map").join("speed_cameras_url.txt"))
}

fn remember_url(url: &str) {
    if let Some(path) = url_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, url);
    }
}

fn remembered_url() -> Option<String> {
    url_file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
}

/// The list's rows: Latin-1, `;`-separated — number; type; in service since; limit (or `NA`);
/// latitude; longitude (`+45.361`).
fn parse(bytes: &[u8]) -> Vec<Camera> {
    // Latin-1: each byte is its own code point.
    let text: String = bytes.iter().map(|&byte| byte as char).collect();
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(';').map(str::trim).collect();
            let [id, kind, _, limit, lat, lon, ..] = fields[..] else {
                return None;
            };
            if !SPEED_TYPES.contains(&kind) {
                return None;
            }
            let decimals =
                |coordinate: &str| coordinate.split_once('.').map_or(0, |(_, d)| d.len());
            let decimals = decimals(lat).min(decimals(lon));
            if decimals < MIN_DECIMALS {
                return None;
            }
            // Half the last digit, in metres (a degree of latitude, the larger of the two).
            let rounding_m = 0.5 * 10f64.powi(-(decimals as i32)) * 111_320.0;
            let (lat, lon) = (lat.parse::<f64>().ok()?, lon.parse::<f64>().ok()?);
            (lat.is_finite() && lon.is_finite()).then_some(Camera {
                // FNV-1a.
                id: id.bytes().fold(2_166_136_261u32, |hash, byte| {
                    (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
                }),
                lat,
                lon,
                limit_kmh: limit.parse().ok().filter(|kmh| (1..=200).contains(kmh)),
                rounding_m,
            })
        })
        .collect()
}

/// The zones along a route (`points`, `(lon, lat)`, `along` metres at each, its speed limits as
/// in `Route::speed_limits`), in order, overlapping ones merged.
fn danger_zones(
    points: &[(f64, f64)],
    along: &[f64],
    limits: &[(f64, Option<u16>)],
    cameras: &[Camera],
) -> Vec<DangerZone> {
    let total = *along.last().unwrap_or(&0.0);
    if points.len() < 2 || total <= 0.0 {
        return Vec::new();
    }
    // Only cameras within the route's box (and ~150 m around) are worth projecting.
    let margin = 0.002;
    let (min_lon, min_lat, max_lon, max_lat) = points.iter().fold(
        (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
        |(a, b, c, d), &(lon, lat)| (a.min(lon), b.min(lat), c.max(lon), d.max(lat)),
    );
    let limit_at = |at: f64| {
        let index = limits
            .partition_point(|(start, _)| *start <= at)
            .checked_sub(1)?;
        limits[index].1
    };

    let mut zones: Vec<DangerZone> = cameras
        .iter()
        .filter(|camera| {
            (min_lon - margin..=max_lon + margin).contains(&camera.lon)
                && (min_lat - margin..=max_lat + margin).contains(&camera.lat)
        })
        .filter_map(|camera| {
            let position = (camera.lon, camera.lat);
            let (distance, at) = points
                .windows(2)
                .enumerate()
                .map(|(index, pair)| {
                    let (distance, t) = project_on_segment(position, pair[0], pair[1]);
                    (
                        distance,
                        along[index] + (along[index + 1] - along[index]) * t,
                    )
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))?;
            if distance > ON_ROUTE_M + camera.rounding_m {
                return None;
            }
            let length = zone_length(camera.limit_kmh.or_else(|| limit_at(at)));
            // Where in the zone the camera sits: fixed per camera (the same on every route),
            // never near an end.
            let share = 0.2 + 0.6 * f64::from(camera.id % 1000) / 1000.0;
            let start = at - share * length;
            Some(DangerZone {
                start_m: start.max(0.0),
                end_m: (start + length).min(total),
                limit_kmh: camera.limit_kmh,
            })
        })
        .collect();
    zones.sort_by(|a, b| a.start_m.total_cmp(&b.start_m));

    let mut merged: Vec<DangerZone> = Vec::with_capacity(zones.len());
    for zone in zones {
        match merged.last_mut() {
            Some(last) if zone.start_m <= last.end_m => {
                last.end_m = last.end_m.max(zone.end_m);
                last.limit_kmh = match (last.limit_kmh, zone.limit_kmh) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            _ => merged.push(zone),
        }
    }
    merged
}

/// How long a zone is (metres), by the road's limit: motorway, other roads, town.
fn zone_length(limit_kmh: Option<u16>) -> f64 {
    match limit_kmh {
        Some(110..) => 4000.0,
        Some(..=50) => 300.0,
        _ => 2000.0,
    }
}
