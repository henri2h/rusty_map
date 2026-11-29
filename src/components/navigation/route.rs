//! Walking, cycling and driving routes.
//!
//! Driving: from the FOSSGIS Valhalla server, on OpenStreetMap — the only free router here that
//! says which lanes to take (OSRM-style output, each step's lanes at its first intersection).
//! Else IGN's, else Transitous'.
//!
//! Cycling: from the same Valhalla, with its bicycle costing — real instructions, alternatives,
//! and the rider's [`RouteOptions`] (bike type, e-bike, hills, busy roads). IGN has no bicycle
//! profile, so when Valhalla fails it's Transitous'.
//!
//! Walking: from IGN's Géoplateforme router (`bdtopo-valhalla`, pedestrian, shortest, as IGN's
//! own Cartes app asks it): real turn-by-turn instructions on BD TOPO, France only.
//!
//! Walks abroad or when IGN fails, and rides when Valhalla does, come from
//! Transitous' `plan`: with only
//! `directModes=WALK`, `BIKE` or `CAR` (and no transit modes, so it doesn't search connections), its `direct` answer is the trip alone — one leg whose steps carry street names
//! and their own paths but no turns (see `maneuvers`, which derives them from those paths).

use serde::Deserialize;

use map_component::util::tiles::FetchError;

use super::{
    cameras::DangerZone,
    geo::cumulative,
    maneuvers::{
        GivenStep, Lane, LaneDirection, Maneuver, ManeuverKind, RawStep, assemble, build,
        kind_from_instruction,
    },
    streets::pretty_street,
};
use crate::components::transit::{decode_polyline, get_json, on_background};

/// How a route is travelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Profile {
    Walk,
    Bike,
    Car,
}

impl Profile {
    /// IGN's `profile` and `optimization`; `None` for what IGN doesn't route (bicycles).
    fn ign(self) -> Option<(&'static str, &'static str)> {
        match self {
            // Shortest, as IGN's own app does for pedestrians.
            Self::Walk => Some(("pedestrian", "shortest")),
            Self::Bike => None,
            Self::Car => Some(("car", "fastest")),
        }
    }

    /// Transitous' `directModes`.
    fn transitous_mode(self) -> &'static str {
        match self {
            Self::Walk => "WALK",
            Self::Bike => "BIKE",
            Self::Car => "CAR",
        }
    }

    /// The longest trip asked for.
    fn max_duration_s(self) -> u32 {
        match self {
            Self::Walk => 3 * 3600,
            Self::Bike => 6 * 3600,
            Self::Car => 12 * 3600,
        }
    }
}

const IGN_API: &str = "https://data.geopf.fr/navigation/itineraire";
/// FOSSGIS' public Valhalla (fair use: one route per trip and re-route, identified).
const VALHALLA_API: &str = "https://valhalla1.openstreetmap.de/route";
/// Credited under Valhalla routes: the map data's licence.
pub const VALHALLA_SOURCE_URL: &str = "https://www.openstreetmap.org/copyright";
const IGN_USER_AGENT: &str = concat!("rusty_map/", env!("CARGO_PKG_VERSION"), " (map@carnot.cc)");
/// Credited under IGN routes.
pub const IGN_SOURCE_URL: &str =
    "https://geoservices.ign.fr/documentation/services/services-geoplateforme/itineraire";

/// Which router found a route, for its credit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteSource {
    Ign,
    Valhalla,
    Transitous,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub profile: Profile,
    /// `(lon, lat)` path.
    pub points: Vec<(f64, f64)>,
    /// Metres along the path at each point.
    pub along: Vec<f64>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub maneuvers: Vec<Maneuver>,
    pub source: RouteSource,
    /// Posted speed limits along the route (driving, from OpenStreetMap): from each entry's
    /// metres along it to the next's, km/h, `None` where unknown. Empty when not fetched.
    pub speed_limits: Vec<(f64, Option<u16>)>,
    /// Speed camera danger zones along the route (driving), in order. Empty when not fetched
    /// (see `cameras::with_danger_zones`).
    pub danger_zones: Vec<DangerZone>,
    /// Valhalla's encoded polyline of the route, for fetching its speed limits later (see
    /// [`with_speed_limits`]).
    pub geometry: Option<String>,
}

/// What kind of bike a ride is planned for: which surfaces suit it and how fast it goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum BikeType {
    /// Upright, hybrid: tarmac and good gravel, ~18 km/h.
    #[default]
    City,
    /// Thin tyres: tarmac only, ~25 km/h.
    Road,
    /// Anything, slower on the road, ~16 km/h.
    Mountain,
}

impl BikeType {
    pub fn label(self) -> &'static str {
        match self {
            Self::City => "City",
            Self::Road => "Road",
            Self::Mountain => "Mountain",
        }
    }

    /// Valhalla's `bicycle_type`.
    fn valhalla(self) -> &'static str {
        match self {
            Self::City => "Hybrid",
            Self::Road => "Road",
            Self::Mountain => "Mountain",
        }
    }
}

/// An e-bike's assist cuts out at 25 km/h (EU): it cruises near this, km/h, whatever the bike.
const EBIKE_SPEED_KMH: f64 = 22.0;

/// What a drive should keep off, and what a ride is planned for. Remembered between trips (see
/// [`RouteOptions::load`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RouteOptions {
    #[serde(default)]
    pub avoid_tolls: bool,
    #[serde(default)]
    pub avoid_motorways: bool,
    #[serde(default)]
    pub avoid_ferries: bool,
    #[serde(default)]
    pub bike: BikeType,
    /// Riding with assist: faster, and climbs matter less.
    #[serde(default)]
    pub ebike: bool,
    #[serde(default)]
    pub avoid_hills: bool,
    /// Keep to cycle paths and quiet streets, even at a detour.
    #[serde(default)]
    pub avoid_busy_roads: bool,
}

impl RouteOptions {
    const FILE: &str = "route_options.json";

    fn path() -> Option<std::path::PathBuf> {
        dirs::data_dir().map(|dir| dir.join("rusty_map").join(Self::FILE))
    }

    /// As last saved; the defaults when never saved or unreadable.
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(self)
            && let Err(err) = std::fs::write(&path, text)
        {
            log::warn!("[navigation] couldn't save route options: {err}");
        }
    }

    /// Valhalla's `costing_options` for a car: tolls excluded outright (a toll road is easy to
    /// avoid and the detour is the point), motorways and ferries only shunned (the only way
    /// across some rivers, or out of some valleys).
    fn valhalla_costing(&self) -> serde_json::Value {
        let mut auto = serde_json::Map::new();
        if self.avoid_tolls {
            auto.insert("exclude_tolls".into(), true.into());
        }
        if self.avoid_motorways {
            auto.insert("use_highways".into(), 0.0.into());
        }
        if self.avoid_ferries {
            auto.insert("use_ferry".into(), 0.0.into());
        }
        serde_json::json!({ "auto": auto })
    }

    /// Valhalla's `costing_options` for a bike. Its defaults are 0.5 for hills and roads, and
    /// the bike type's own speed.
    fn valhalla_bicycle(&self) -> serde_json::Value {
        let mut bicycle = serde_json::Map::new();
        bicycle.insert("bicycle_type".into(), self.bike.valhalla().into());
        let use_hills = match (self.avoid_hills, self.ebike) {
            (true, _) => 0.1,
            // The motor does the climbing: no long way round a hill.
            (false, true) => 0.9,
            (false, false) => 0.5,
        };
        bicycle.insert("use_hills".into(), use_hills.into());
        if self.avoid_busy_roads {
            bicycle.insert("use_roads".into(), 0.1.into());
        }
        if self.ebike {
            // A road bike's own 25 km/h is already above what the assist adds.
            let own = match self.bike {
                BikeType::Road => 25.0,
                BikeType::City => 18.0,
                BikeType::Mountain => 16.0,
            };
            bicycle.insert("cycling_speed".into(), f64::max(own, EBIKE_SPEED_KMH).into());
        }
        serde_json::json!({ "bicycle": bicycle })
    }
}

impl Route {
    /// Average speed the router assumed, metres per second.
    pub fn pace(&self) -> f64 {
        if self.duration_s > 0.0 {
            self.distance_m / self.duration_s
        } else {
            match self.profile {
                Profile::Walk => 1.3,
                Profile::Bike => 4.5,
                Profile::Car => 13.0,
            }
        }
    }

    /// Metres along the path at `maneuver`.
    pub fn along_at(&self, maneuver: &Maneuver) -> f64 {
        self.along[maneuver.at.min(self.along.len() - 1)]
    }

    /// Metres along the path where `maneuver` is done with: a roundabout's exit (see
    /// `Maneuver::exit_at`), else where it is.
    pub fn done_at(&self, maneuver: &Maneuver) -> f64 {
        match maneuver.exit_at {
            Some(exit) => self.along[exit.min(self.along.len() - 1)],
            None => self.along_at(maneuver),
        }
    }

    /// The road being travelled `along` metres along the route: the last one an instruction up
    /// to there named.
    pub fn road_at(&self, along: f64) -> Option<&str> {
        self.maneuvers
            .iter()
            .take_while(|maneuver| self.along_at(maneuver) <= along + 1.0)
            // A stop's name isn't a road's.
            .filter(|maneuver| maneuver.kind != ManeuverKind::Waypoint)
            .filter_map(|maneuver| maneuver.street.as_deref())
            .last()
    }

    /// The speed limit (km/h) `along` metres along the route, when known.
    pub fn speed_limit_at(&self, along: f64) -> Option<u16> {
        let index = self
            .speed_limits
            .partition_point(|(start, _)| *start <= along)
            .checked_sub(1)?;
        self.speed_limits[index].1
    }
}

/// Where a route goes: its start, the stops on the way, its end — each `(lat, lon)` — and the
/// stops' names, for their instructions.
#[derive(Clone, Debug, PartialEq)]
pub struct Waypoints {
    pub places: Vec<(f64, f64)>,
    pub stop_names: Vec<String>,
}

impl Waypoints {
    /// From `from` to `to`, by `stops` (`(name, (lat, lon))`) in order.
    pub fn new(from: (f64, f64), stops: &[(String, (f64, f64))], to: (f64, f64)) -> Self {
        Self {
            places: std::iter::once(from)
                .chain(stops.iter().map(|(_, place)| *place))
                .chain(std::iter::once(to))
                .collect(),
            stop_names: stops.iter().map(|(name, _)| name.clone()).collect(),
        }
    }
}

/// The `profile` route through `waypoints`: driving, Valhalla's (else IGN's); cycling,
/// Valhalla's; walking IGN's; else (and as the last resort) Transitous'.
pub async fn fetch_route(
    profile: Profile,
    waypoints: Waypoints,
    options: RouteOptions,
) -> Result<Route, FetchError> {
    let mut routes = fetch_routes(profile, waypoints, options, false).await?;
    Ok(routes.remove(0))
}

/// [`fetch_route`], with up to two alternatives after the best route when `alternatives`
/// (driving or cycling, from Valhalla, without stops). Never empty.
pub async fn fetch_routes(
    profile: Profile,
    waypoints: Waypoints,
    options: RouteOptions,
    alternatives: bool,
) -> Result<Vec<Route>, FetchError> {
    if waypoints.places.len() < 2 {
        return Err(FetchError::InvalidData);
    }
    if profile != Profile::Walk {
        let alternatives = alternatives && waypoints.places.len() == 2;
        match fetch_valhalla(profile, &waypoints, options, alternatives).await {
            Ok(routes) if !routes.is_empty() => return Ok(routes),
            Ok(_) => log::info!("[navigation] Valhalla found no {profile:?} route, asking further"),
            Err(err) => {
                log::info!("[navigation] Valhalla {profile:?} route unavailable ({err:?}), asking further")
            }
        }
    }
    // Leg by leg, then joined: neither IGN nor Transitous takes stops.
    let mut legs = Vec::with_capacity(waypoints.places.len() - 1);
    for pair in waypoints.places.windows(2) {
        legs.push(fetch_single(profile, pair[0], pair[1]).await?);
    }
    join_routes(legs, &waypoints.stop_names)
        .map(|route| vec![route])
        .ok_or(FetchError::InvalidData)
}

/// One route of `legs` end to end, each leg's arrival (but the last) becoming the
/// [`ManeuverKind::Waypoint`] of the stop it reaches, named from `stop_names`.
fn join_routes(legs: Vec<Route>, stop_names: &[String]) -> Option<Route> {
    let mut legs = legs.into_iter();
    let mut joined = legs.next()?;
    for (index, leg) in legs.enumerate() {
        if let Some(last) = joined.maneuvers.last_mut()
            && last.kind == ManeuverKind::Arrive
        {
            last.kind = ManeuverKind::Waypoint;
            last.street = stop_names.get(index).cloned();
        }
        let offset = joined.points.len().saturating_sub(1);
        let distance_before = joined.distance_m;
        joined.points.extend(leg.points.iter().skip(1).copied());
        joined.maneuvers.extend(
            leg.maneuvers
                .into_iter()
                .filter(|maneuver| maneuver.kind != ManeuverKind::Depart)
                .map(|mut maneuver| {
                    maneuver.at += offset;
                    maneuver
                }),
        );
        joined.speed_limits.extend(
            leg.speed_limits
                .into_iter()
                .map(|(start, limit)| (start + distance_before, limit)),
        );
        joined.danger_zones.extend(leg.danger_zones.into_iter().map(|zone| DangerZone {
            start_m: zone.start_m + distance_before,
            end_m: zone.end_m + distance_before,
            ..zone
        }));
        joined.distance_m += leg.distance_m;
        joined.duration_s += leg.duration_s;
        joined.geometry = None;
    }
    joined.along = cumulative(&joined.points);
    let along = &joined.along;
    for index in 0..joined.maneuvers.len().saturating_sub(1) {
        let (at, next) = (joined.maneuvers[index].at, joined.maneuvers[index + 1].at);
        joined.maneuvers[index].distance_m = along[next.min(along.len() - 1)] - along[at.min(along.len() - 1)];
    }
    Some(joined)
}

/// IGN's route, else Transitous'. Neither takes [`RouteOptions`].
async fn fetch_single(
    profile: Profile,
    from: (f64, f64),
    to: (f64, f64),
) -> Result<Route, FetchError> {
    let Some(ign) = profile.ign() else {
        return fetch_transitous(profile, from, to).await;
    };
    match fetch_ign(ign, profile, from, to).await {
        Ok(route) => Ok(route),
        Err(err) => {
            log::info!("[navigation] IGN route unavailable ({err:?}), asking Transitous");
            fetch_transitous(profile, from, to).await
        }
    }
}

/// `(ign_profile, optimization)`: see [`Profile::ign`].
async fn fetch_ign(
    (ign_profile, optimization): (&'static str, &'static str),
    profile: Profile,
    from: (f64, f64),
    to: (f64, f64),
) -> Result<Route, FetchError> {
    on_background(async move {
        let response = map_component::util::tiles::client()
            .get(IGN_API)
            .query(&[
                ("resource", "bdtopo-valhalla".to_string()),
                ("profile", ign_profile.to_string()),
                ("optimization", optimization.to_string()),
                ("start", format!("{},{}", from.1, from.0)),
                ("end", format!("{},{}", to.1, to.0)),
                ("geometryFormat", "geojson".to_string()),
                ("getSteps", "true".to_string()),
                ("crs", "EPSG:4326".to_string()),
                ("distanceUnit", "meter".to_string()),
                ("timeUnit", "second".to_string()),
            ])
            .header(reqwest::header::USER_AGENT, IGN_USER_AGENT)
            .send()
            .await
            .map_err(FetchError::Network)?;
        if !response.status().is_success() {
            return Err(FetchError::Http(response.status().as_u16()));
        }
        let text = response.text().await.map_err(FetchError::Network)?;
        let json: IgnRouteJson = serde_json::from_str(&text).map_err(|err| {
            log::warn!("[navigation] unexpected IGN response: {err}");
            FetchError::InvalidData
        })?;
        parse_ign(json, profile).ok_or(FetchError::InvalidData)
    })
    .await
}

#[derive(Deserialize)]
struct IgnRouteJson {
    distance: f64,
    duration: f64,
    #[serde(default)]
    portions: Vec<IgnPortionJson>,
}

#[derive(Deserialize)]
struct IgnPortionJson {
    #[serde(default)]
    steps: Vec<IgnStepJson>,
}

#[derive(Deserialize)]
struct IgnStepJson {
    instruction: IgnInstructionJson,
    geometry: IgnGeometryJson,
    #[serde(default)]
    attributes: IgnAttributesJson,
}

#[derive(Deserialize)]
struct IgnInstructionJson {
    #[serde(rename = "type")]
    kind: String,
    modifier: Option<String>,
    exit: Option<u32>,
}

#[derive(Deserialize)]
struct IgnGeometryJson {
    coordinates: Vec<(f64, f64)>,
}

#[derive(Deserialize, Default)]
struct IgnAttributesJson {
    #[serde(default, deserialize_with = "ign_name")]
    name: IgnNameJson,
}

#[derive(Deserialize, Default)]
struct IgnNameJson {
    #[serde(default)]
    nom_1_droite: String,
    #[serde(default)]
    nom_1_gauche: String,
    /// The road's number ("A13", "D906"): what a driver reads on the signs, and often all
    /// there is of a motorway's name.
    #[serde(default)]
    cpx_numero: String,
}

/// A step's road names: normally an object, but IGN also sends them as a string holding a
/// fragment of that object's JSON, cut off at either end (seen for long walks) — which
/// failed the whole route. Names are dug out of such a fragment when it has them; none
/// otherwise (the step still counts, unnamed).
fn ign_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<IgnNameJson, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(fragment) => {
            let field = |key: &str| {
                let start = fragment.find(&format!("{key}\": \""))? + key.len() + 4;
                let end = fragment[start..].find('"')?;
                Some(fragment[start..start + end].to_string())
            };
            IgnNameJson {
                nom_1_droite: field("nom_1_droite").unwrap_or_default(),
                nom_1_gauche: field("nom_1_gauche").unwrap_or_default(),
                cpx_numero: field("cpx_numero").unwrap_or_default(),
            }
        }
        value => serde_json::from_value(value).unwrap_or_default(),
    })
}

fn parse_ign(json: IgnRouteJson, profile: Profile) -> Option<Route> {
    let steps: Vec<GivenStep> = json
        .portions
        .into_iter()
        .flat_map(|portion| portion.steps)
        .map(|step| {
            let name = &step.attributes.name;
            // The right-hand name, as IGN's app shows; the left one when only it is set.
            let raw = if name.nom_1_droite.is_empty() {
                &name.nom_1_gauche
            } else {
                &name.nom_1_droite
            };
            // Driving: the road number for an unnamed road (a motorway, a ramp onto it).
            let street = pretty_street(raw).or_else(|| {
                let number = name.cpx_numero.trim();
                (profile == Profile::Car && !number.is_empty()).then(|| number.to_string())
            });
            GivenStep {
                kind: kind_from_instruction(
                    &step.instruction.kind,
                    step.instruction.modifier.as_deref(),
                ),
                street,
                exit: step.instruction.exit,
                lanes: Vec::new(),
                towards: None,
                exit_number: None,
                roads: (profile == Profile::Car)
                    .then(|| road_number(&name.cpx_numero))
                    .flatten()
                    .into_iter()
                    .collect(),
                points: step.geometry.coordinates,
            }
        })
        .collect();
    let (points, maneuvers) = assemble(&steps);
    if points.len() < 2 {
        return None;
    }
    let along = cumulative(&points);
    let distance_m = if json.distance > 0.0 {
        json.distance
    } else {
        *along.last()?
    };
    Some(Route {
        profile,
        points,
        along,
        distance_m,
        duration_s: json.duration,
        maneuvers,
        source: RouteSource::Ign,
        speed_limits: Vec::new(),
        danger_zones: Vec::new(),
        geometry: None,
    })
}

/// `profile`: driving or cycling.
async fn fetch_valhalla(
    profile: Profile,
    waypoints: &Waypoints,
    options: RouteOptions,
    alternatives: bool,
) -> Result<Vec<Route>, FetchError> {
    let locations: Vec<serde_json::Value> = waypoints
        .places
        .iter()
        .map(|(lat, lon)| serde_json::json!({ "lat": lat, "lon": lon }))
        .collect();
    let stop_names = waypoints.stop_names.clone();
    let (costing, costing_options) = match profile {
        Profile::Bike => ("bicycle", options.valhalla_bicycle()),
        _ => ("auto", options.valhalla_costing()),
    };
    let mut request = serde_json::json!({
        "locations": locations,
        "costing": costing,
        "costing_options": costing_options,
        "format": "osrm",
        "units": "kilometers",
    });
    if alternatives {
        request["alternates"] = 2.into();
    }
    on_background(async move {
        let response = map_component::util::tiles::client()
            .get(VALHALLA_API)
            .query(&[("json", request.to_string())])
            .header(reqwest::header::USER_AGENT, IGN_USER_AGENT)
            .send()
            .await
            .map_err(FetchError::Network)?;
        if !response.status().is_success() {
            return Err(FetchError::Http(response.status().as_u16()));
        }
        let text = response.text().await.map_err(FetchError::Network)?;
        let json: OsrmJson = serde_json::from_str(&text).map_err(|err| {
            log::warn!("[navigation] unexpected Valhalla response: {err}");
            FetchError::InvalidData
        })?;
        Ok(parse_valhalla(json, profile, &stop_names))
    })
    .await
}

/// `route` with its speed limits, when it's a Valhalla driving route without them yet. A bonus:
/// a route without them still guides, so failing leaves it as it was.
pub async fn with_speed_limits(mut route: Route) -> Route {
    let Some(geometry) = route.geometry.clone().filter(|geometry| {
        route.profile == Profile::Car && !geometry.is_empty() && route.speed_limits.is_empty()
    })
    else {
        return route;
    };
    match on_background(async move { fetch_speed_limits(&geometry).await }).await {
        Ok(edges) => route.speed_limits = speed_limits_along(&edges, route.distance_m),
        Err(err) => log::info!("[navigation] no speed limits ({err:?})"),
    }
    route
}

const VALHALLA_TRACE_API: &str = "https://valhalla1.openstreetmap.de/trace_attributes";

/// The road stretches (edges) under a Valhalla route's `geometry`, with their speed limits:
/// `trace_attributes` walking the route's own shape (`edge_walk`: it is already on the roads).
async fn fetch_speed_limits(geometry: &str) -> Result<Vec<TraceEdgeJson>, FetchError> {
    let request = serde_json::json!({
        "encoded_polyline": geometry,
        "costing": "auto",
        "shape_match": "edge_walk",
        "filters": {
            "attributes": ["edge.speed_limit", "edge.length"],
            "action": "include",
        },
    });
    let response = map_component::util::tiles::client()
        .post(VALHALLA_TRACE_API)
        .header(reqwest::header::USER_AGENT, IGN_USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(request.to_string())
        .send()
        .await
        .map_err(FetchError::Network)?;
    if !response.status().is_success() {
        return Err(FetchError::Http(response.status().as_u16()));
    }
    let text = response.text().await.map_err(FetchError::Network)?;
    let json: TraceJson = serde_json::from_str(&text).map_err(|err| {
        log::warn!("[navigation] unexpected trace_attributes response: {err}");
        FetchError::InvalidData
    })?;
    Ok(json.edges)
}

#[derive(Deserialize)]
struct TraceJson {
    #[serde(default)]
    edges: Vec<TraceEdgeJson>,
}

#[derive(Deserialize)]
struct TraceEdgeJson {
    /// Kilometres.
    #[serde(default)]
    length: f64,
    /// km/h; absent where unknown (Valhalla may also send 0, or 255 for "none").
    speed_limit: Option<serde_json::Value>,
}

/// The edges' limits as [`Route::speed_limits`]: each from where the edges before it add up
/// to, scaled onto the route's `distance_m` (the two measure the same roads slightly apart).
fn speed_limits_along(edges: &[TraceEdgeJson], distance_m: f64) -> Vec<(f64, Option<u16>)> {
    let total_km: f64 = edges.iter().map(|edge| edge.length).sum();
    if total_km <= 0.0 {
        return Vec::new();
    }
    let scale = distance_m / (total_km * 1000.0);
    let mut start = 0.0;
    let mut limits: Vec<(f64, Option<u16>)> = Vec::with_capacity(edges.len());
    for edge in edges {
        let limit = edge
            .speed_limit
            .as_ref()
            .and_then(serde_json::Value::as_u64)
            .filter(|kmh| (1..=200).contains(kmh))
            .map(|kmh| kmh as u16);
        // One entry per change, not per edge.
        if limits.last().is_none_or(|(_, last)| *last != limit) {
            limits.push((start, limit));
        }
        start += edge.length * 1000.0 * scale;
    }
    limits
}

#[derive(Deserialize)]
struct OsrmJson {
    #[serde(default)]
    routes: Vec<OsrmRouteJson>,
}

#[derive(Deserialize)]
struct OsrmRouteJson {
    distance: f64,
    duration: f64,
    /// The whole route's encoded polyline (six decimals), for its speed limits.
    #[serde(default)]
    geometry: String,
    #[serde(default)]
    legs: Vec<OsrmLegJson>,
}

#[derive(Deserialize)]
struct OsrmLegJson {
    #[serde(default)]
    steps: Vec<OsrmStepJson>,
}

#[derive(Deserialize)]
struct OsrmStepJson {
    maneuver: OsrmManeuverJson,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    /// Encoded polyline, six decimals.
    geometry: String,
    #[serde(default)]
    intersections: Vec<OsrmIntersectionJson>,
    /// The signposts' destinations: `"D 446: Versailles-centre, Jouy en Josas"`.
    destinations: Option<String>,
    /// The exit's number(s), `;`-separated.
    exits: Option<String>,
}

#[derive(Deserialize)]
struct OsrmManeuverJson {
    #[serde(rename = "type")]
    kind: String,
    modifier: Option<String>,
    exit: Option<u32>,
}

#[derive(Deserialize)]
struct OsrmIntersectionJson {
    #[serde(default)]
    lanes: Vec<OsrmLaneJson>,
}

#[derive(Deserialize)]
struct OsrmLaneJson {
    #[serde(default)]
    indications: Vec<String>,
    #[serde(default)]
    valid: bool,
    valid_indication: Option<String>,
}

/// A road number as signs show it: the first of several (`"A 6b; E 15"` → `"A6b"`).
fn road_number(reference: &str) -> Option<String> {
    let first = reference.split(';').next()?.trim();
    (!first.is_empty()).then(|| first.replace(' ', ""))
}

/// What a signpost says, as one line: its roads, then its first places — `"D 446: Versailles,
/// Jouy en Josas, Bièvres"` → `"D446 · Versailles, Jouy en Josas"`.
pub fn signpost(destinations: &str) -> Option<String> {
    let (roads, places) = match destinations.split_once(':') {
        Some((roads, places)) => (roads, places),
        // No roads part: all places, unless it's a road number alone.
        None if destinations.trim().chars().nth(1).is_some_and(|c| c == ' ' || c.is_ascii_digit()) => {
            (destinations, "")
        }
        None => ("", destinations),
    };
    let roads: Vec<String> = roads.split(',').filter_map(road_number).collect();
    let places: Vec<&str> = places
        .split(',')
        .map(str::trim)
        .filter(|place| !place.is_empty())
        .take(2)
        .collect();
    let parts: Vec<String> = [roads.join(", "), places.join(", ")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Every route in a Valhalla answer: the best, then its alternatives. `stop_names` name the
/// stops between its legs.
fn parse_valhalla(json: OsrmJson, profile: Profile, stop_names: &[String]) -> Vec<Route> {
    json.routes
        .into_iter()
        .filter_map(|route| parse_valhalla_route(route, profile, stop_names))
        .collect()
}

fn parse_valhalla_route(
    route: OsrmRouteJson,
    profile: Profile,
    stop_names: &[String],
) -> Option<Route> {
    // Lanes, signposts and exit numbers are for drivers: a bike keeps right and leaves no
    // motorway.
    let driving = profile == Profile::Car;
    let geometry = (!route.geometry.is_empty()).then(|| route.geometry.clone());
    let last_leg = route.legs.len().saturating_sub(1);
    let steps: Vec<GivenStep> = route
        .legs
        .into_iter()
        .enumerate()
        .flat_map(|(leg, json)| json.steps.into_iter().map(move |step| (leg, step)))
        .map(|(leg, step)| {
            // Arriving anywhere but at the end is reaching a stop.
            let at_stop = step.maneuver.kind == "arrive" && leg < last_leg;
            let street = pretty_street(&step.name)
                .or_else(|| step.reference.as_deref().and_then(road_number));
            // The lanes where this step's instruction applies: at its first intersection.
            let lanes = step
                .intersections
                .first()
                .filter(|_| driving)
                .map(|intersection| {
                    intersection
                        .lanes
                        .iter()
                        .map(|lane| Lane {
                            directions: lane
                                .indications
                                .iter()
                                .filter_map(|indication| LaneDirection::from_indication(indication))
                                .collect(),
                            valid: lane.valid,
                            taken: lane
                                .valid_indication
                                .as_deref()
                                .and_then(LaneDirection::from_indication),
                        })
                        .collect()
                })
                .unwrap_or_default();
            GivenStep {
                kind: if at_stop {
                    ManeuverKind::Waypoint
                } else {
                    kind_from_instruction(&step.maneuver.kind, step.maneuver.modifier.as_deref())
                },
                street: if at_stop {
                    stop_names.get(leg).cloned()
                } else {
                    street
                },
                exit: step.maneuver.exit,
                lanes,
                towards: step.destinations.as_deref().filter(|_| driving).and_then(signpost),
                exit_number: step
                    .exits
                    .as_deref()
                    .filter(|_| driving)
                    .and_then(|exits| exits.split(';').next())
                    .map(|exit| exit.trim().to_string())
                    .filter(|exit| !exit.is_empty()),
                roads: step
                    .reference
                    .as_deref()
                    .map(|refs| refs.split(';').filter_map(road_number).collect())
                    .unwrap_or_default(),
                points: decode_polyline(&step.geometry, 6),
            }
        })
        .collect();
    let (points, maneuvers) = assemble(&steps);
    if points.len() < 2 {
        return None;
    }
    let along = cumulative(&points);
    let distance_m = if route.distance > 0.0 {
        route.distance
    } else {
        *along.last()?
    };
    Some(Route {
        profile,
        points,
        along,
        distance_m,
        duration_s: route.duration,
        maneuvers,
        source: RouteSource::Valhalla,
        speed_limits: Vec::new(),
        danger_zones: Vec::new(),
        geometry,
    })
}

async fn fetch_transitous(
    profile: Profile,
    from: (f64, f64),
    to: (f64, f64),
) -> Result<Route, FetchError> {
    on_background(async move {
        let query = [
            ("fromPlace", format!("{},{}", from.0, from.1)),
            ("toPlace", format!("{},{}", to.0, to.1)),
            ("directModes", profile.transitous_mode().to_string()),
            ("transitModes", String::new()),
            ("maxDirectTime", profile.max_duration_s().to_string()),
            ("detailedLegs", "true".to_string()),
        ];
        let response: PlanJson = get_json("/v6/plan", &query).await?;
        parse(response, profile).ok_or(FetchError::InvalidData)
    })
    .await
}

#[derive(Deserialize)]
struct PlanJson {
    #[serde(default)]
    direct: Vec<ItineraryJson>,
}

#[derive(Deserialize)]
struct ItineraryJson {
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    legs: Vec<LegJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegJson {
    #[serde(default)]
    distance: f64,
    leg_geometry: Option<PolylineJson>,
    #[serde(default)]
    steps: Vec<StepJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StepJson {
    #[serde(default)]
    relative_direction: String,
    #[serde(default)]
    street_name: String,
    polyline: Option<PolylineJson>,
}

#[derive(Deserialize)]
struct PolylineJson {
    points: String,
    precision: u32,
}

fn parse(response: PlanJson, profile: Profile) -> Option<Route> {
    let itinerary = response.direct.into_iter().next()?;
    let mut steps = Vec::new();
    let mut fallback = Vec::new();
    let mut distance_m = 0.0;
    for leg in itinerary.legs {
        distance_m += leg.distance;
        if let Some(geometry) = &leg.leg_geometry {
            fallback.extend(decode_polyline(&geometry.points, geometry.precision));
        }
        steps.extend(leg.steps.into_iter().filter_map(|step| {
            let polyline = step.polyline?;
            Some(RawStep {
                direction: step.relative_direction,
                street: step.street_name,
                points: decode_polyline(&polyline.points, polyline.precision),
            })
        }));
    }
    // Without steps, the leg's whole path as one unnamed step: no turns, but still a route.
    if steps.iter().all(|step| step.points.len() < 2) {
        steps = vec![RawStep {
            direction: "CONTINUE".into(),
            street: String::new(),
            points: fallback,
        }];
    }
    let (points, maneuvers) = build(&steps);
    if points.len() < 2 {
        return None;
    }
    let along = cumulative(&points);
    if distance_m <= 0.0 {
        distance_m = *along.last()?;
    }
    Some(Route {
        profile,
        points,
        along,
        distance_m,
        duration_s: itinerary.duration,
        maneuvers,
        source: RouteSource::Transitous,
        speed_limits: Vec::new(),
        danger_zones: Vec::new(),
        geometry: None,
    })
}
