//! What a driver may want on the way, from the route ahead: fuel stations with their prices
//! (the government's live feed, `prix-carburants`; their brands from OpenStreetMap through
//! Photon), EV chargers
//! (QualiCharge, as the charger layer), and near the destination, car parks (OpenStreetMap,
//! through Photon). Stations come with the time going by them adds to the trip, estimated on
//! the phone from how far off the route they lie (see [`add_delays`]); the offer of a stop then
//! routes it for the exact figure.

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
    /// Already one of the trip's stops (see [`add_delays`]): going by it costs nothing more.
    pub on_trip: bool,
    /// Found along the route ahead (fuel, chargers, a kind of stop): listed by how far on and
    /// what it adds, rather than by how far away.
    pub along_route: bool,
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
        let (lon, lat) = point_at(&route.points, &route.along, at);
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
                on_trip: false,
                along_route: true,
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
                on_trip: false,
                along_route: true,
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
                on_trip: false,
                along_route: false,
            })
        })
        .collect();
    places.sort_by(|a, b| a.off_m.total_cmp(&b.off_m));
    Ok(places)
}

/// Kinds of stop (rest areas, toilets, food): looked for this far ahead…
const CATEGORY_AHEAD_M: f64 = 40_000.0;
/// …a box per stretch this long: the place search returns a few dozen at most per query, and
/// one box over the lot would let far places crowd out near ones.
const CATEGORY_BOX_M: f64 = 10_000.0;
/// Each box reaches this far either side of its stretch, degrees of latitude (≈ 1 km, as
/// [`OFF_ROUTE_MAX_M`]).
const CATEGORY_PAD_DEG: f64 = 0.01;

/// Places of a search category (`tags`: rest areas, toilets, restaurants…) by the route ahead
/// of `along` metres, nearest ahead first.
pub async fn category_along(
    route: Rc<Route>,
    along: f64,
    tags: &'static [&'static str],
) -> Result<Vec<AlongPlace>, FetchError> {
    let total = *route.along.last().unwrap_or(&0.0);
    let end = (along + CATEGORY_AHEAD_M).min(total);
    let mut places: Vec<AlongPlace> = Vec::new();
    let mut from = along;
    while from < end {
        let to = (from + CATEGORY_BOX_M).min(end);
        // The stretch's points, its ends included.
        let first = route.along.partition_point(|at| *at < from);
        let last = route.along.partition_point(|at| *at <= to);
        let points = [point_at(&route.points, &route.along, from), point_at(&route.points, &route.along, to)]
            .into_iter()
            .chain(route.points[first..last].iter().copied());
        let (west, south, east, north) = points.fold(
            (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
            |(w, s, e, n), (lon, lat)| (w.min(lon), s.min(lat), e.max(lon), n.max(lat)),
        );
        let pad_lon = CATEGORY_PAD_DEG / ((south + north) / 2.0).to_radians().cos();
        let bounds = ((west - pad_lon, south - CATEGORY_PAD_DEG), (east + pad_lon, north + CATEGORY_PAD_DEG));
        let center = ((west + east) / 2.0, (south + north) / 2.0);
        for result in search::search_category(tags, bounds, center).await? {
            let Some((ahead, off)) = place_on_route(&route, (result.lon, result.lat), from, to) else {
                continue;
            };
            // Boxes overlap at their ends: a place found twice is listed once.
            if places.iter().any(|place| place.lat == result.lat && place.lon == result.lon) {
                continue;
            }
            places.push(AlongPlace {
                name: result.title().to_string(),
                brand: None,
                delay_s: None,
                detail: crate::components::place::humanize(&result.category),
                price: None,
                lat: result.lat,
                lon: result.lon,
                ahead_m: ahead - along,
                off_m: off,
                on_trip: false,
                along_route: true,
            });
        }
        from = to;
    }
    places.sort_by(|a, b| a.ahead_m.total_cmp(&b.ahead_m));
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

/// Roads to a place off the route wind: this much longer than the straight line, each way.
const DETOUR_WINDING: f64 = 1.4;
/// The pace on the roads off the route to a place, m/s (35 km/h: town streets, slip roads).
const DETOUR_PACE: f64 = 35.0 / 3.6;
/// Leaving the route and joining it again (slowing down, turning, waiting to pull out), s.
const LEAVE_AND_REJOIN_S: f64 = 45.0;
/// A motorway's limit is this or more (where the limits are known; else its "A" number).
const MOTORWAY_KMH: u16 = 110;
/// Off a motorway, a place this close is on a service area, its slip road the detour…
const SERVICE_AREA_M: f64 = 250.0;
const SERVICE_AREA_S: f64 = 60.0;
/// …and one further off means taking an exit, town roads, and the way back on (≈ 8 min seen
/// for a station 1 km off the A51), s.
const MOTORWAY_EXIT_S: f64 = 360.0;
/// A place this close to one of the trip's stops is that stop.
const SAME_STOP_M: f64 = 150.0;

/// Fills in how much longer the trip gets going by each place: there and back from the route
/// at town pace, plus leaving and rejoining it. Worked out on the phone, so the lists come at
/// once and offline, for any number of places; it can't know one-way streets or a
/// motorway's next exit, which the offer's own route then shows (see
/// `NavigationController::offer_stop`). A place that is already one of the trip's stops is
/// marked [`AlongPlace::on_trip`] instead.
pub fn add_delays(places: &mut [AlongPlace], route: &Route, along: f64) {
    let stops: Vec<(f64, f64)> = route
        .maneuvers
        .iter()
        .filter(|maneuver| maneuver.kind == super::maneuvers::ManeuverKind::Waypoint)
        .filter_map(|maneuver| route.points.get(maneuver.at).copied())
        .collect();
    for place in places.iter_mut() {
        if stops
            .iter()
            .any(|&stop| distance_m(stop, (place.lon, place.lat)) <= SAME_STOP_M)
        {
            place.on_trip = true;
            place.delay_s = Some(0.0);
            continue;
        }
        let leave = match on_motorway(route, along + place.ahead_m) {
            true if place.off_m <= SERVICE_AREA_M => SERVICE_AREA_S,
            true => MOTORWAY_EXIT_S,
            false => LEAVE_AND_REJOIN_S,
        };
        place.delay_s = Some(2.0 * place.off_m * DETOUR_WINDING / DETOUR_PACE + leave);
    }
}

/// Whether `route` runs on a motorway `at` metres along it: its speed limit there when known,
/// else the road its last instruction before leads onto (French motorways are "A" and a
/// number: A6, A51).
fn on_motorway(route: &Route, at: f64) -> bool {
    if let Some(limit) = route.speed_limit_at(at) {
        return limit >= MOTORWAY_KMH;
    }
    route
        .maneuvers
        .iter()
        .take_while(|maneuver| route.along_at(maneuver) <= at)
        .filter(|maneuver| !maneuver.roads.is_empty())
        .last()
        .is_some_and(|maneuver| {
            maneuver.roads.iter().any(|road| {
                road.strip_prefix('A')
                    .is_some_and(|number| number.chars().next().is_some_and(|c| c.is_ascii_digit()))
            })
        })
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
            on_trip: false,
            along_route: false,
        })
        .collect();
    places.sort_by(|a, b| a.off_m.total_cmp(&b.off_m));
    Ok(places)
}
