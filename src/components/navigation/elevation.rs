//! Elevation along a walk or a ride, from the IGN Géoplateforme altimetry service (`elevationLine`):
//! heights sampled along a line, RGE ALTI in France, a world model elsewhere. Transitous'
//! router has no elevation data (its steps report 0 m up and down even up Montmartre).

use serde::Deserialize;

use map_component::util::tiles::{FetchError, client};

use super::{
    geo::{cumulative, distance_m, point_at},
    route::{Profile as RouteProfile, Route},
};
use crate::components::transit::on_background;

const API: &str = "https://data.geopf.fr/altimetrie/1.0/calcul/alti/rest/elevationLine.json";
const USER_AGENT: &str = concat!("rusty_map/", env!("CARGO_PKG_VERSION"), " (map@carnot.cc)");
/// Credited wherever this data is shown.
pub const SOURCE_URL: &str =
    "https://geoservices.ign.fr/documentation/services/services-geoplateforme/altimetrie";

/// Most points of the route sent in one request (the IGN Cartes app's own limit); a longer path
/// is resampled evenly down to this.
const MAX_LINE_POINTS: usize = 1500;
/// Heights asked for along it (as the IGN Cartes app does).
const SAMPLES: usize = 200;
/// The service's "no data" height.
const NO_DATA: f64 = -99_999.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// `(metres along the route, metres above sea level)`.
    pub samples: Vec<(f64, f64)>,
    pub climb_m: f64,
    pub descent_m: f64,
    pub min_m: f64,
    pub max_m: f64,
}

/// A sustained climb along a route: from a low point to the top, dips of less than
/// [`CLIMB_DIP_M`] on the way not breaking it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Climb {
    /// Metres along the route where it starts and tops out.
    pub start_m: f64,
    pub end_m: f64,
    /// Metres gained, bottom to top.
    pub gain_m: f64,
    /// The steepest [`GRADE_SPAN_M`] of it, as a fraction (0.08 is 8 %).
    pub max_grade: f64,
}

impl Climb {
    pub fn length_m(&self) -> f64 {
        self.end_m - self.start_m
    }

    /// Its average grade, as a fraction.
    pub fn grade(&self) -> f64 {
        self.gain_m / self.length_m().max(1.0)
    }

    /// Worth telling a rider about as it comes: steep enough to change gear for, long enough
    /// not to be a ramp — or a bridge, which the terrain model sees as the river below it.
    pub fn notable(&self) -> bool {
        self.gain_m >= 15.0 && self.grade() >= 0.04 && self.length_m() >= 200.0
    }
}

/// Grades are read over this many metres: the samples are 20–80 m apart and the terrain model
/// has bumps (bridges, cuttings) a rider never feels.
pub const GRADE_SPAN_M: f64 = 100.0;
/// Climbs are found on heights this far apart…
const CLIMB_STEP_M: f64 = 25.0;
/// …and a drop of more than this from the highest point so far ends one.
const CLIMB_DIP_M: f64 = 8.0;
/// Shallower or smaller rises aren't climbs.
const CLIMB_MIN_GAIN_M: f64 = 10.0;
const CLIMB_MIN_GRADE: f64 = 0.03;

impl Profile {
    /// The grade `along` metres in, as a fraction (positive uphill): over [`GRADE_SPAN_M`]
    /// around it.
    pub fn grade_at(&self, along: f64) -> f64 {
        let half = GRADE_SPAN_M / 2.0;
        let end = self.samples.last().map_or(0.0, |(at, _)| *at);
        let (from, to) = ((along - half).max(0.0), (along + half).min(end));
        if to - from < 1.0 {
            return 0.0;
        }
        (self.height_at(to) - self.height_at(from)) / (to - from)
    }

    /// The route's climbs, in order.
    pub fn climbs(&self) -> Vec<Climb> {
        let end = self.samples.last().map_or(0.0, |(at, _)| *at);
        if end < CLIMB_STEP_M * 2.0 {
            return Vec::new();
        }
        // Heights every step, each averaged over the grade span (smoothing the model's bumps).
        let steps = (end / CLIMB_STEP_M) as usize;
        let half = (GRADE_SPAN_M / 2.0 / CLIMB_STEP_M).round() as i64;
        let raw: Vec<f64> = (0..=steps)
            .map(|i| self.height_at(i as f64 * CLIMB_STEP_M))
            .collect();
        let heights: Vec<f64> = (0..raw.len() as i64)
            .map(|i| {
                let window = (i - half).max(0) as usize..=((i + half) as usize).min(raw.len() - 1);
                let count = window.clone().count() as f64;
                raw[window].iter().sum::<f64>() / count
            })
            .collect();
        let at = |index: usize| (index as f64 * CLIMB_STEP_M).min(end);

        let mut climbs = Vec::new();
        let span = (GRADE_SPAN_M / CLIMB_STEP_M).round().max(1.0) as usize;
        let mut close = |mut start: usize, mut top: usize| {
            // Not the flat run-up or the plateau: from where the next span climbs, to where
            // the last one did.
            let rises = |from: usize, to: usize| {
                (heights[to] - heights[from]) / (at(to) - at(from)).max(1.0) >= CLIMB_MIN_GRADE
            };
            while start + span <= top && !rises(start, start + span) {
                start += 1;
            }
            while top >= start + span && !rises(top - span, top) {
                top -= 1;
            }
            let gain = heights[top] - heights[start];
            let length = at(top) - at(start);
            if gain >= CLIMB_MIN_GAIN_M && length > 0.0 && gain / length >= CLIMB_MIN_GRADE {
                let max_grade = (start..=top)
                    .map(|index| self.grade_at(at(index)))
                    .fold(0.0, f64::max);
                climbs.push(Climb {
                    start_m: at(start),
                    end_m: at(top),
                    gain_m: gain,
                    max_grade,
                });
            }
        };
        let (mut start, mut top) = (0, 0);
        for index in 1..heights.len() {
            if heights[index] > heights[top] {
                top = index;
            } else if heights[top] - heights[index] > CLIMB_DIP_M {
                close(start, top);
                (start, top) = (index, index);
            }
            // Still lower than where it started: the climb starts from here.
            if heights[index] < heights[start] {
                (start, top) = (index, index);
            }
        }
        close(start, top);
        climbs
    }

    /// The height `along` metres into the walk, between the samples either side.
    pub fn height_at(&self, along: f64) -> f64 {
        let index = self.samples.partition_point(|(at, _)| *at < along);
        match (
            index.checked_sub(1).map(|i| self.samples[i]),
            self.samples.get(index).copied(),
        ) {
            (Some((a, za)), Some((b, zb))) if b > a => za + (zb - za) * (along - a) / (b - a),
            (_, Some((_, z))) | (Some((_, z)), None) => z,
            (None, None) => 0.0,
        }
    }
}

/// `route` with its climbs, when it's a ride without them yet: from its elevation profile. A
/// bonus: failing leaves the route as it was.
pub async fn with_climbs(mut route: Route) -> Route {
    if route.profile != RouteProfile::Bike || !route.climbs.is_empty() {
        return route;
    }
    match fetch_profile(route.points.clone()).await {
        Ok(profile) => {
            route.climbs = profile.climbs();
            log::debug!("[elevation] climbs along the ride: {:?}", route.climbs);
        }
        Err(err) => log::info!("[elevation] no climbs along the ride ({err:?})"),
    }
    route
}

/// The profile of `points` (`(lon, lat)`, the route's path).
pub async fn fetch_profile(points: Vec<(f64, f64)>) -> Result<Profile, FetchError> {
    on_background(async move {
        let along = cumulative(&points);
        let length = *along.last().ok_or(FetchError::InvalidData)?;
        // The path itself, so the heights follow its streets; resampled evenly when too long.
        let line: Vec<(f64, f64)> = if points.len() <= MAX_LINE_POINTS {
            points.clone()
        } else {
            (0..MAX_LINE_POINTS)
                .map(|i| {
                    point_at(
                        &points,
                        &along,
                        length * i as f64 / (MAX_LINE_POINTS - 1) as f64,
                    )
                })
                .collect()
        };
        let join = |pick: fn(&(f64, f64)) -> f64| {
            line.iter()
                .map(|point| format!("{:.6}", pick(point)))
                .collect::<Vec<_>>()
                .join("|")
        };
        // POST with a JSON body, as the IGN Cartes app does: no URL length limit.
        let body = serde_json::json!({
            "lon": join(|point| point.0),
            "lat": join(|point| point.1),
            "resource": "ign_rge_alti_wld",
            "delimiter": "|",
            "indent": "false",
            "measures": "false",
            "zonly": "false",
            "profile_mode": "simple",
            "sampling": SAMPLES,
        });
        let response = client()
            .post(API)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(FetchError::Network)?;
        if !response.status().is_success() {
            return Err(FetchError::Http(response.status().as_u16()));
        }
        let text = response.text().await.map_err(FetchError::Network)?;
        let json: LineJson = serde_json::from_str(&text).map_err(|err| {
            log::warn!("[elevation] unexpected response: {err}");
            FetchError::InvalidData
        })?;
        parse(json, length).ok_or(FetchError::InvalidData)
    })
    .await
}

#[derive(Deserialize)]
struct LineJson {
    elevations: Vec<PointJson>,
    height_differences: Option<DifferencesJson>,
}

#[derive(Deserialize)]
struct PointJson {
    lon: f64,
    lat: f64,
    z: f64,
}

#[derive(Deserialize)]
struct DifferencesJson {
    positive: f64,
    negative: f64,
}

/// Samples placed along the route: their own spacing, scaled to the route's `length` (they
/// follow the simplified line sent, a little shorter than the route itself).
fn parse(json: LineJson, length: f64) -> Option<Profile> {
    let points: Vec<(f64, f64, f64)> = json
        .elevations
        .iter()
        .map(|point| (point.lon, point.lat, point.z))
        .collect();
    let mut sampled = vec![0.0];
    for pair in points.windows(2) {
        let step = distance_m((pair[0].0, pair[0].1), (pair[1].0, pair[1].1));
        sampled.push(sampled.last().unwrap() + step);
    }
    let scale = match sampled.last() {
        Some(total) if *total > 0.0 => length / total,
        _ => 1.0,
    };
    let samples: Vec<(f64, f64)> = points
        .iter()
        .zip(&sampled)
        .filter(|((_, _, z), _)| *z > NO_DATA + 1.0)
        .map(|((_, _, z), at)| (at * scale, *z))
        .collect();
    if samples.len() < 2 {
        return None;
    }
    let (climb_m, descent_m) = match json.height_differences {
        Some(differences) => (differences.positive, differences.negative),
        None => samples.windows(2).fold((0.0, 0.0), |(up, down), pair| {
            let change = pair[1].1 - pair[0].1;
            (up + change.max(0.0), down + (-change).max(0.0))
        }),
    };
    let (min_m, max_m) = samples
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), (_, z)| {
            (lo.min(*z), hi.max(*z))
        });
    Some(Profile {
        samples,
        climb_m,
        descent_m,
        min_m,
        max_m,
    })
}
