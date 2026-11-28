//! What a driver may want on the way, from the route ahead: fuel stations with their prices
//! (the government's live feed, `prix-carburants`; their brands from OpenStreetMap through
//! Photon), EV chargers
//! (QualiCharge, as the charger layer), and near the destination, car parks (OpenStreetMap,
//! through Photon). Stations come with the time going by them adds to the trip (Valhalla's
//! time matrix, see [`add_delays`]).

use std::rc::Rc;

use serde::{Deserialize, Serialize};

use map_component::util::tiles::{FetchError, client};

use super::{
    geo::{distance_m, point_at, project_on_segment},
    route::Route,
};
use crate::components::{
    charging::api::fetch_chargers, search::util::search, transit::on_background,
};

/// What the "along your route" panel lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlongKind {
    /// Any place, searched for or picked on the map.
    Place,
    Fuel,
    Charging,
    /// Car parks around the destination.
    Parking,
}

/// A fuel, as the price feed names it. Remembered between trips (see [`Fuel::load`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fuel {
    #[default]
    Gazole,
    E10,
    Sp95,
    Sp98,
    E85,
    Gpl,
}

impl Fuel {
    pub const ALL: [Fuel; 6] = [
        Fuel::Gazole,
        Fuel::E10,
        Fuel::Sp95,
        Fuel::Sp98,
        Fuel::E85,
        Fuel::Gpl,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Gazole => "Diesel",
            Self::E10 => "E10",
            Self::Sp95 => "SP95",
            Self::Sp98 => "SP98",
            Self::E85 => "E85",
            Self::Gpl => "LPG",
        }
    }

    /// The feed's price field for it.
    pub(crate) fn field(self) -> &'static str {
        match self {
            Self::Gazole => "gazole_prix",
            Self::E10 => "e10_prix",
            Self::Sp95 => "sp95_prix",
            Self::Sp98 => "sp98_prix",
            Self::E85 => "e85_prix",
            Self::Gpl => "gplc_prix",
        }
    }

    const FILE: &str = "fuel.json";

    fn path() -> Option<std::path::PathBuf> {
        dirs::data_dir().map(|dir| dir.join("rusty_map").join(Self::FILE))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(&self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// One place on the way, ready to list.
#[derive(Clone, Debug, PartialEq)]
pub struct AlongPlace {
    pub name: String,
    /// Who runs it: a fuel brand (TotalEnergies, Shell…), a charging network.
    pub brand: Option<String>,
    /// How much longer the trip gets going by it, seconds (see [`add_delays`]); `None` until
    /// known, or too far ahead to tell.
    pub delay_s: Option<f64>,
    /// What sets it apart: a price, a charger's power and free points, a car park's kind.
    pub detail: String,
    /// Fuel: €/L, for sorting and highlighting the cheapest.
    pub price: Option<f64>,
    pub lat: f64,
    pub lon: f64,
    /// Metres ahead along the route (from the destination, for car parks).
    pub ahead_m: f64,
    /// Metres off the route (or from the destination).
    pub off_m: f64,
}

/// Places further than this off the route aren't "on the way".
const OFF_ROUTE_MAX_M: f64 = 1_000.0;
/// Fuel: looked for this far ahead…
const FUEL_AHEAD_M: f64 = 50_000.0;
/// …in circles this far apart and this wide along the route.
const FUEL_SAMPLE_EVERY_M: f64 = 3_000.0;
const FUEL_RADIUS_KM: f64 = 1.5;
/// Chargers: looked for this far ahead (they're further apart than fuel stations).
const CHARGERS_AHEAD_M: f64 = 150_000.0;
/// Car parks within this of the destination.
const PARKING_RADIUS_M: f64 = 700.0;

pub(crate) const FUEL_API: &str = "https://data.economie.gouv.fr/api/explore/v2.1/catalog/datasets/prix-des-carburants-en-france-flux-instantane-v2/records";
/// Credited under fuel prices.
pub const FUEL_SOURCE_URL: &str = "https://www.prix-carburants.gouv.fr/";

/// Where `(lon, lat)` lies against `route` between `from_m` and `to_m` metres along it: metres
/// along, and off it. `None` when it's further off than [`OFF_ROUTE_MAX_M`].
fn place_on_route(route: &Route, point: (f64, f64), from_m: f64, to_m: f64) -> Option<(f64, f64)> {
    let first = route.along.partition_point(|along| *along < from_m).saturating_sub(1);
    let last = route.along.partition_point(|along| *along <= to_m).min(route.points.len() - 1);
    let mut best: Option<(f64, f64)> = None;
    for index in first..last {
        let (a, b) = (route.points[index], route.points[index + 1]);
        let (off, t) = project_on_segment(point, a, b);
        if best.is_none_or(|(_, best_off)| off < best_off) {
            let along = route.along[index] + (route.along[index + 1] - route.along[index]) * t;
            best = Some((along, off));
        }
    }
    best.filter(|(along, off)| *off <= OFF_ROUTE_MAX_M && *along >= from_m)
}

#[derive(Deserialize)]
struct FuelPage {
    #[serde(default)]
    results: Vec<serde_json::Value>,
}

/// Fuel stations selling `fuel` within reach of `route` ahead of `along` metres, nearest
/// first, with their price.
pub async fn fuel_along(route: Rc<Route>, along: f64, fuel: Fuel) -> Result<Vec<AlongPlace>, FetchError> {
    let total = *route.along.last().unwrap_or(&0.0);
    let end = (along + FUEL_AHEAD_M).min(total);
    // Circles along the route ahead, one query.
    let mut circles = Vec::new();
    let mut at = along;
    while at <= end {
        let (lon, lat) = super::geo::point_at(&route.points, &route.along, at);
        circles.push(format!(
            "within_distance(geom, geom'POINT({lon} {lat})', {FUEL_RADIUS_KM}km)"
        ));
        at += FUEL_SAMPLE_EVERY_M;
    }
    let filter = format!("({}) AND {} IS NOT NULL", circles.join(" OR "), fuel.field());
    let page: FuelPage = on_background(async move {
        let response = client()
            .get(FUEL_API)
            .query(&[("where", filter), ("limit", "100".to_string())])
            .send()
            .await
            .map_err(FetchError::Network)?;
        if !response.status().is_success() {
            return Err(FetchError::Http(response.status().as_u16()));
        }
        let text = response.text().await.map_err(FetchError::Network)?;
        serde_json::from_str::<FuelPage>(&text).map_err(|err| {
            log::warn!("[along] unexpected fuel prices: {err}");
            FetchError::InvalidData
        })
    })
    .await?;
    let mut places: Vec<AlongPlace> = page
        .results
        .iter()
        .filter_map(|station| {
            let lon = station["geom"]["lon"].as_f64()?;
            let lat = station["geom"]["lat"].as_f64()?;
            let price = station[fuel.field()].as_f64()?;
            let (ahead, off) = place_on_route(&route, (lon, lat), along, end + 2_000.0)?;
            let street = station["adresse"].as_str().unwrap_or_default();
            let town = station["ville"].as_str().unwrap_or_default();
            Some(AlongPlace {
                brand: None,
                delay_s: None,
                name: [street, town]
                    .iter()
                    .filter(|part| !part.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", "),
                detail: format!("{} {price:.3} €/L", fuel.label()),
                price: Some(price),
                lat,
                lon,
                ahead_m: ahead - along,
                off_m: off,
            })
        })
        .collect();
    places.sort_by(|a, b| a.ahead_m.total_cmp(&b.ahead_m));
    Ok(places)
}

/// Fast chargers within reach of `route` ahead of `along` metres, nearest first.
pub async fn chargers_along(route: Rc<Route>, along: f64) -> Result<Vec<AlongPlace>, FetchError> {
    let Some((chargers, _)) = fetch_chargers(None).await? else {
        return Ok(Vec::new());
    };
    let end = along + CHARGERS_AHEAD_M;
    let mut places: Vec<AlongPlace> = chargers
        .into_iter()
        .filter_map(|charger| {
            let (ahead, off) = place_on_route(&route, (charger.lon, charger.lat), along, end)?;
            let availability = &charger.availability;
            let free = if availability.reporting > 0 {
                format!(" · {} of {} free", availability.free, charger.points)
            } else {
                format!(" · {} points", charger.points)
            };
            Some(AlongPlace {
                brand: charger.operator.clone().filter(|operator| !operator.is_empty()),
                delay_s: None,
                name: charger.name.clone(),
                detail: format!("up to {:.0} kW{free}", charger.max_kw),
                price: None,
                lat: charger.lat,
                lon: charger.lon,
                ahead_m: ahead - along,
                off_m: off,
            })
        })
        .collect();
    places.sort_by(|a, b| a.ahead_m.total_cmp(&b.ahead_m));
    Ok(places)
}

/// Car parks around `(lat, lon)` (the destination), nearest first.
pub async fn parking_near(lat: f64, lon: f64) -> Result<Vec<AlongPlace>, FetchError> {
    // ~700 m either way.
    let (dlat, dlon) = (0.0065, 0.0065 / lat.to_radians().cos());
    let bounds = ((lon - dlon, lat - dlat), (lon + dlon, lat + dlat));
    let results = search::search_category(&["amenity.parking"], bounds, (lon, lat)).await?;
    let mut places: Vec<AlongPlace> = results
        .into_iter()
        .filter_map(|result| {
            let off = distance_m((lon, lat), (result.lon, result.lat));
            (off <= PARKING_RADIUS_M).then(|| AlongPlace {
                brand: None,
                delay_s: None,
                name: if result.name.is_empty() {
                    "Car park".to_string()
                } else {
                    result.name.clone()
                },
                detail: result.display_name.clone(),
                price: None,
                lat: result.lat,
                lon: result.lon,
                ahead_m: 0.0,
                off_m: off,
            })
        })
        .collect();
    places.sort_by(|a, b| a.off_m.total_cmp(&b.off_m));
    Ok(places)
}

/// A station and its OpenStreetMap entry are the same place within this.
const SAME_STATION_M: f64 = 150.0;
/// Stations looked up together, in one search around them.
const BRAND_BATCH: usize = 6;

/// Fills in the brands of fuel `stations`, from the OpenStreetMap fuel stations around them
/// (their names: "TotalEnergies", "Esso", "E.Leclerc"…), found with the place search (Photon) —
/// a few stations at a time, by area. Leaves them unbranded where nothing matches.
pub async fn add_fuel_brands(stations: &mut [AlongPlace]) {
    for batch in stations.chunks_mut(BRAND_BATCH) {
        let pad = 0.004;
        let (south, west, north, east) = batch.iter().fold(
            (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
            |(s, w, n, e), place| (s.min(place.lat), w.min(place.lon), n.max(place.lat), e.max(place.lon)),
        );
        let bounds = ((west - pad, south - pad), (east + pad, north + pad));
        let center = ((west + east) / 2.0, (south + north) / 2.0);
        let Ok(found) = search::search_category(&["amenity.fuel"], bounds, center).await else {
            log::info!("[along] no fuel brands for a batch");
            continue;
        };
        for station in batch.iter_mut() {
            station.brand = found
                .iter()
                .filter(|result| !result.name.is_empty())
                .map(|result| (distance_m((result.lon, result.lat), (station.lon, station.lat)), result))
                .filter(|(distance, _)| *distance <= SAME_STATION_M)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, result)| result.name.clone());
        }
    }
}

const VALHALLA_MATRIX: &str = "https://valhalla1.openstreetmap.de/sources_to_targets";
/// The public matrix answers for up to ~70 km: stations further ahead get no delay.
const DELAY_AHEAD_M: f64 = 65_000.0;
/// The route is rejoined this far past the furthest station measured.
const REJOIN_AFTER_M: f64 = 3_000.0;

/// Fills in how much longer the trip gets going by each place (within [`DELAY_AHEAD_M`]): from
/// `position` (`(lat, lon)`) to it and on to a point of `route` past them all, against straight
/// there along the route — two calls to Valhalla's time matrix for the lot.
pub async fn add_delays(places: &mut [AlongPlace], route: Rc<Route>, along: f64, position: (f64, f64)) {
    let measured: Vec<usize> = places
        .iter()
        .enumerate()
        .filter(|(_, place)| place.ahead_m <= DELAY_AHEAD_M)
        .map(|(index, _)| index)
        .take(25)
        .collect();
    if measured.is_empty() {
        return;
    }
    let furthest = measured
        .iter()
        .map(|&index| places[index].ahead_m)
        .fold(0.0, f64::max);
    let total = *route.along.last().unwrap_or(&0.0);
    let rejoin_at = (along + furthest + REJOIN_AFTER_M).min(total);
    let (rejoin_lon, rejoin_lat) = point_at(&route.points, &route.along, rejoin_at);
    let at = |lat: f64, lon: f64| serde_json::json!({ "lat": lat, "lon": lon });
    let stops: Vec<serde_json::Value> = measured
        .iter()
        .map(|&index| at(places[index].lat, places[index].lon))
        .collect();
    let mut targets = stops.clone();
    targets.push(at(rejoin_lat, rejoin_lon));
    let first = serde_json::json!({
        "sources": [at(position.0, position.1)],
        "targets": targets,
        "costing": "auto",
    });
    let second = serde_json::json!({
        "sources": stops,
        "targets": [at(rejoin_lat, rejoin_lon)],
        "costing": "auto",
    });
    let times = |request: serde_json::Value| async move {
        on_background(async move {
            let response = client()
                .post(VALHALLA_MATRIX)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(request.to_string())
                .send()
                .await
                .map_err(FetchError::Network)?;
            if !response.status().is_success() {
                return Err(FetchError::Http(response.status().as_u16()));
            }
            let text = response.text().await.map_err(FetchError::Network)?;
            let json: serde_json::Value =
                serde_json::from_str(&text).map_err(|_| FetchError::InvalidData)?;
            // Row per source, in target order.
            Ok(json["sources_to_targets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    row.as_array()
                        .into_iter()
                        .flatten()
                        .map(|cell| cell["time"].as_f64())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>())
        })
        .await
    };
    let (Ok(from_here), Ok(to_rejoin)) = (times(first).await, times(second).await) else {
        log::info!("[along] no delays");
        return;
    };
    let Some(row) = from_here.first() else {
        return;
    };
    let Some(Some(direct)) = row.get(measured.len()).copied() else {
        return;
    };
    for (slot, &index) in measured.iter().enumerate() {
        let there = row.get(slot).copied().flatten();
        let on = to_rejoin.get(slot).and_then(|row| row.first().copied()).flatten();
        if let (Some(there), Some(on)) = (there, on) {
            places[index].delay_s = Some((there + on - direct).max(0.0));
        }
    }
}

/// Any place matching `query`, nearest `(lat, lon)` first.
pub async fn search_places(query: String, lat: f64, lon: f64) -> Result<Vec<AlongPlace>, FetchError> {
    let results = search::search_address(query, Some((lon, lat))).await?;
    let mut places: Vec<AlongPlace> = results
        .into_iter()
        .map(|result| AlongPlace {
            name: result.title().to_string(),
            brand: None,
            delay_s: None,
            detail: result.display_name.clone(),
            price: None,
            lat: result.lat,
            lon: result.lon,
            ahead_m: 0.0,
            off_m: distance_m((lon, lat), (result.lon, result.lat)),
        })
        .collect();
    places.sort_by(|a, b| a.off_m.total_cmp(&b.off_m));
    Ok(places)
}
