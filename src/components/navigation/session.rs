//! Following a route as fixes arrive: where on it the traveller is, the next instruction and
//! how far it is, whether they've left the route or arrived, and when to warn of the next turn.
//! Distances scale with the profile: a car covers 25 m between two fixes on a main road, a
//! bike 5 m, a walker 1.4 m.

use super::{
    geo::{bearing, distance_m, point_at, project_on_segment},
    route::{Profile, Route},
};

/// The distances and delays following a route uses, by how it's travelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Within this of the next instruction, it's done: the one after shows.
    pub advance_m: f64,
    /// Further than this from the route is off it…
    pub off_route_m: f64,
    /// …for this many fixes in a row, or this long.
    pub off_route_fixes: u32,
    pub off_route_s: f64,
    /// Within this of the end is there.
    pub arrive_m: f64,
    /// Moving further than this along the route since the last fix costs a candidate match: a
    /// route passing close to itself (out and back along a street) would otherwise let a fix
    /// snap to the wrong pass, metres away along the route but centimetres closer.
    pub free_jump_m: f64,
    /// Metres of distance from the route charged per metre jumped beyond `free_jump_m`.
    pub jump_cost: f64,
    /// At most one re-route this often (seconds): the routers are shared services.
    pub reroute_every_s: f64,
    /// Distances before an instruction at which it's announced, farthest first (beyond the
    /// moment the instruction becomes the next one).
    pub warnings_m: &'static [f64],
    /// Off course by direction too (see [`Progress::update_with_course`]): after this many
    /// fixes in a row heading the wrong way, or away from the route; 0 for distance only (on
    /// foot, where the course is too noisy to judge by).
    pub astray_fixes: u32,
}

/// Moving against the route by more than this is going the wrong way along it…
const WRONG_WAY_DEG: f32 = 110.0;
/// …and by more than this, already [`ASTRAY_FROM_M`] off it, heading away from it.
const ASTRAY_DEG: f32 = 45.0;
const ASTRAY_FROM_M: f64 = 12.0;
/// The direction is only judged moving at least this fast (m/s), and not within
/// [`TURN_SPAN_M`] of an instruction, where the course swings round before the matched point.
const COURSE_MIN_SPEED: f64 = 3.0;
const TURN_SPAN_M: f64 = 40.0;

/// `to - from` in degrees, the short way round: within ±180.
fn angle_diff(from: f32, to: f32) -> f32 {
    (to - from + 540.0).rem_euclid(360.0) - 180.0
}

impl Tuning {
    pub const fn of(profile: Profile) -> Self {
        match profile {
            Profile::Walk => Self {
                advance_m: 10.0,
                off_route_m: 35.0,
                off_route_fixes: 2,
                off_route_s: 15.0,
                arrive_m: 20.0,
                free_jump_m: 50.0,
                jump_cost: 0.2,
                reroute_every_s: 30.0,
                warnings_m: &[],
                astray_fixes: 0,
            },
            Profile::Bike => Self {
                advance_m: 15.0,
                off_route_m: 40.0,
                off_route_fixes: 2,
                off_route_s: 10.0,
                arrive_m: 25.0,
                free_jump_m: 70.0,
                jump_cost: 0.2,
                reroute_every_s: 20.0,
                warnings_m: &[150.0, 40.0],
                astray_fixes: 3,
            },
            Profile::Car => Self {
                advance_m: 30.0,
                off_route_m: 50.0,
                off_route_fixes: 2,
                off_route_s: 6.0,
                arrive_m: 40.0,
                // Up to ~45 m/s between fixes a second apart, with margin.
                free_jump_m: 120.0,
                jump_cost: 0.2,
                reroute_every_s: 10.0,
                warnings_m: &[1000.0, 300.0, 60.0],
                astray_fixes: 3,
            },
        }
    }
}

/// Speeds are smoothed over about this many fixes.
const SPEED_SMOOTHING: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    OnRoute,
    OffRoute,
    Arrived,
}

/// Where the walker is, after a fix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Update {
    pub status: Status,
    /// Index in the route's maneuvers of the next instruction to follow.
    pub maneuver: usize,
    /// The next instruction changed with this fix.
    pub advanced: bool,
    pub to_next_m: f64,
    pub remaining_m: f64,
    pub remaining_s: f64,
    /// Metres along the route of the matched point.
    pub along_m: f64,
    /// Smoothed speed along the route, metres per second; 0 until two fixes are in.
    pub speed_mps: f64,
    /// The next instruction is to be announced now: it's within one of its warning distances
    /// for the first time (see [`Tuning::warnings_m`]).
    pub warn: bool,
}

/// Matching state carried from fix to fix.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// Segment (from point `segment` to `segment + 1`) last matched; `None` before the first fix.
    segment: Option<usize>,
    /// Metres along the route last matched.
    along: f64,
    maneuver: usize,
    off_fixes: u32,
    /// When (seconds, any clock) the walker was first seen off the route.
    off_since: Option<f64>,
    /// The previous fix on the route: when, and metres along it — for the speed.
    last_on_route: Option<(f64, f64)>,
    speed_mps: f64,
    /// The instruction warnings were counted for, and how many of its warning distances are
    /// announced (or were already passed when it became the next one).
    warned: Option<(usize, usize)>,
    /// Fixes in a row heading the wrong way or away from the route.
    astray: u32,
}

impl Progress {
    /// A fix has matched the route since it began: the traveller has been on it.
    pub fn joined(&self) -> bool {
        self.segment.is_some()
    }

    /// Takes the fix at `position` (`(lon, lat)`), seen at `now` seconds.
    pub fn update(&mut self, route: &Route, position: (f64, f64), now: f64) -> Update {
        self.update_with_course(route, position, now, None)
    }

    /// [`Self::update`], also judging the direction of travel: `course` is the fix's heading
    /// (degrees from north) and speed (m/s). Driving or riding the wrong way along the route,
    /// or turning off it onto a road running close by, puts the traveller off course before
    /// they're far enough to tell by distance.
    pub fn update_with_course(
        &mut self,
        route: &Route,
        position: (f64, f64),
        now: f64,
        course: Option<(f32, f64)>,
    ) -> Update {
        let tuning = Tuning::of(route.profile);
        let (segment, distance, along) = self.match_position(route, &tuning, position);

        let judged = course.filter(|(_, speed)| {
            tuning.astray_fixes > 0
                && *speed >= COURSE_MIN_SPEED
                && !route
                    .maneuvers
                    .iter()
                    .any(|maneuver| (route.along_at(maneuver) - along).abs() < TURN_SPAN_M)
        });
        // Too slow, or turning: no verdict either way.
        if let Some((heading, _)) = judged {
            let route_heading = bearing(
                point_at(&route.points, &route.along, along - 15.0),
                point_at(&route.points, &route.along, along + 15.0),
            ) as f32;
            let off_by = angle_diff(route_heading, heading).abs();
            let astray_now =
                off_by > WRONG_WAY_DEG || (distance > ASTRAY_FROM_M && off_by > ASTRAY_DEG);
            self.astray = if astray_now { self.astray + 1 } else { 0 };
        }
        let astray = tuning.astray_fixes > 0 && self.astray >= tuning.astray_fixes;

        let off = distance > tuning.off_route_m || astray;
        if off {
            self.off_fixes += 1;
            self.off_since.get_or_insert(now);
        } else {
            self.off_fixes = 0;
            self.off_since = None;
            self.segment = Some(segment);
            self.along = along;
            if let Some((then, along_then)) = self.last_on_route {
                let elapsed = now - then;
                if elapsed > 0.0 {
                    let speed = ((along - along_then) / elapsed).max(0.0);
                    self.speed_mps += (speed - self.speed_mps) / SPEED_SMOOTHING;
                }
            }
            self.last_on_route = Some((now, along));
        }
        let off_route = astray
            || off
                && (self.off_fixes >= tuning.off_route_fixes
                || self
                    .off_since
                    .is_some_and(|since| now - since >= tuning.off_route_s));

        // While off it, the last point matched on the route stands.
        let along = if off { self.along } else { along };
        let previous = self.maneuver;
        // The next instruction: the first ahead of the walker by more than the advance margin.
        self.maneuver = route
            .maneuvers
            .iter()
            .enumerate()
            .skip(1)
            // A roundabout stays the instruction until it's left, not just entered.
            .find(|(_, maneuver)| route.done_at(maneuver) > along + tuning.advance_m)
            .map_or(route.maneuvers.len().saturating_sub(1), |(index, _)| index)
            .max(previous);

        let total = *route.along.last().unwrap_or(&0.0);
        let remaining_m = (total - along).max(0.0);
        let at_end =
            distance_m(position, *route.points.last().unwrap_or(&position)) < tuning.arrive_m;
        let status = if at_end || (!off && remaining_m < tuning.arrive_m) {
            Status::Arrived
        } else if off_route {
            Status::OffRoute
        } else {
            Status::OnRoute
        };
        let to_next_m = route
            .maneuvers
            .get(self.maneuver)
            .map_or(0.0, |maneuver| (route.along_at(maneuver) - along).max(0.0));

        // Warned of anew for each instruction, from the first distance not already passed when
        // it became the next one: a turn 200 m after the last isn't announced at 1 km.
        let advanced = self.maneuver != previous;
        let due = tuning
            .warnings_m
            .iter()
            .take_while(|warning| to_next_m <= **warning)
            .count();
        let warned = match self.warned {
            Some((maneuver, warned)) if maneuver == self.maneuver => warned,
            _ => due,
        };
        let warn = !off && status == Status::OnRoute && due > warned;
        self.warned = Some((self.maneuver, warned.max(due)));

        Update {
            status,
            maneuver: self.maneuver,
            advanced,
            to_next_m,
            remaining_m,
            remaining_s: remaining_m / route.pace(),
            along_m: along,
            speed_mps: self.speed_mps,
            warn,
        }
    }

    /// The best match of `position` on the route: its segment, distance from it, and metres
    /// along the route. The closest point, except that after the first fix, a jump far ahead
    /// or back along the route costs extra (see [`Tuning::free_jump_m`]) — while on it; off it, the
    /// walker may rejoin anywhere.
    fn match_position(
        &self,
        route: &Route,
        tuning: &Tuning,
        position: (f64, f64),
    ) -> (usize, f64, f64) {
        let tracking = self.segment.is_some() && self.off_fixes == 0;
        let mut best = (0, f64::INFINITY, 0.0);
        let mut best_score = f64::INFINITY;
        for index in 0..route.points.len().saturating_sub(1) {
            let (a, b) = (route.points[index], route.points[index + 1]);
            let (distance, t) = project_on_segment(position, a, b);
            let along = route.along[index] + (route.along[index + 1] - route.along[index]) * t;
            let jump = (along - self.along).abs() - tuning.free_jump_m;
            let score = if tracking && jump > 0.0 {
                distance + jump * tuning.jump_cost
            } else {
                distance
            };
            if score < best_score {
                best_score = score;
                best = (index, distance, along);
            }
        }
        best
    }
}
