//! Walking, cycling and driving routes. First from IGN's Géoplateforme router
//! (`bdtopo-valhalla`, as IGN's own Cartes app asks it: pedestrian shortest, car fastest): real
//! turn-by-turn instructions on BD TOPO, France only. IGN has no bicycle profile, so bike routes,
//! like the others abroad or when IGN fails, come from Transitous' `plan`: with only
//! `directModes=WALK`, `BIKE` or `CAR` (and no transit modes, so it doesn't search connections), its `direct` answer is the trip alone — one leg whose steps carry street names
//! and their own paths but no turns (see `maneuvers`, which derives them from those paths).

use serde::Deserialize;

use map_component::util::tiles::FetchError;

use super::{
    geo::cumulative,
    maneuvers::{GivenStep, Maneuver, RawStep, assemble, build, kind_from_instruction},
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
const IGN_USER_AGENT: &str = concat!("rusty_map/", env!("CARGO_PKG_VERSION"), " (map@carnot.cc)");
/// Credited under IGN routes.
pub const IGN_SOURCE_URL: &str =
    "https://geoservices.ign.fr/documentation/services/services-geoplateforme/itineraire";

/// Which router found a route, for its credit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteSource {
    Ign,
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
}

/// The `profile` route from `from` to `to`, both `(lat, lon)`: IGN's, else Transitous'.
pub async fn fetch_route(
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::navigation::maneuvers::ManeuverKind;

    fn ign(file: &str, profile: Profile) -> Route {
        let json: IgnRouteJson = serde_json::from_str(file).expect("IGN fixture parses");
        parse_ign(json, profile).expect("IGN fixture has a route")
    }

    /// Paris → Versailles by car, as IGN answered it: the motorway's ramp and exit come out as
    /// such, not as slight turns.
    #[test]
    fn car_route_has_ramps_and_exits() {
        let route = ign(include_str!("testdata/ign_car.json"), Profile::Car);
        assert_eq!(route.profile, Profile::Car);
        assert!(route.distance_m > 25_000.0);
        let kinds: Vec<ManeuverKind> = route.maneuvers.iter().map(|m| m.kind).collect();
        assert_eq!(kinds.first(), Some(&ManeuverKind::Depart));
        assert_eq!(kinds.last(), Some(&ManeuverKind::Arrive));
        assert!(kinds.contains(&ManeuverKind::RampLeft), "{kinds:?}");
        assert!(kinds.contains(&ManeuverKind::ExitRight), "{kinds:?}");
        assert!(kinds.contains(&ManeuverKind::KeepLeft), "{kinds:?}");
        // Instructions sit in order along the path.
        assert!(route.maneuvers.windows(2).all(|pair| pair[0].at <= pair[1].at));
    }

    #[test]
    fn walk_fixture_still_parses() {
        let route = ign(include_str!("testdata/ign_walk.json"), Profile::Walk);
        assert!(route.maneuvers.len() > 2);
    }

    #[test]
    fn bike_skips_ign() {
        assert_eq!(Profile::Bike.ign(), None);
        assert_eq!(Profile::Bike.transitous_mode(), "BIKE");
    }
}
