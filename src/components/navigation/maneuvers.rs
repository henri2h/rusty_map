//! Walking instructions from a route's steps. MOTIS' foot router names each step's street but
//! gives no turns (`relativeDirection` is only ever `CONTINUE` or `STAIRS`), so turns come from
//! the geometry: the change of heading where one step meets the next, each heading taken over a
//! few metres so that tiny kinks and GPS-scale wiggles don't count. Consecutive steps that run
//! straight on along the same street make a single instruction.

use bytes::Bytes;
use freya::icons::lucide;

use super::geo::{bearing, cumulative, distance_m, point_at, turn_angle};

/// Headings either side of a step join are taken over this distance.
const HEADING_SPAN_M: f64 = 15.0;
/// Two turns closer than this make one (a short dog-leg through a crossing).
const MERGE_TURNS_M: f64 = 12.0;

/// One step of a route as the router gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct RawStep {
    /// `relativeDirection`: `CONTINUE`, `STAIRS`, …
    pub direction: String,
    pub street: String,
    /// `(lon, lat)` path.
    pub points: Vec<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManeuverKind {
    Depart,
    /// Straight on, onto a differently named street.
    Continue,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    UTurn,
    /// Round a roundabout, leaving by `Maneuver::exit`.
    Roundabout,
    Stairs,
    /// At a fork, the left or right branch (driving: a motorway split).
    KeepLeft,
    KeepRight,
    /// Onto a slip road joining a motorway or expressway.
    RampLeft,
    RampRight,
    /// Off a motorway or expressway by its exit.
    ExitLeft,
    ExitRight,
    /// Into the traffic of the road being joined.
    Merge,
    /// At a stop on the way (`Maneuver::street` names it): the trip goes on from there.
    Waypoint,
    /// Bike-share: where the bike is picked up (`Maneuver::street` says which, e.g. "Vélib'
    /// e-bike at Arcole") — walking there, riding on.
    PickUp,
    /// Bike-share: where it's left (`Maneuver::street` names the station, when it must go back
    /// to one) — walking on from there.
    DropOff,
    /// Leaving a roundabout, as routers report it: never an instruction of its own — it marks
    /// the [`ManeuverKind::Roundabout`]'s exit (see [`Maneuver::exit_at`]).
    RoundaboutExit,
    Arrive,
}

impl ManeuverKind {
    fn is_turn(self) -> bool {
        matches!(
            self,
            Self::SlightLeft
                | Self::Left
                | Self::SharpLeft
                | Self::SlightRight
                | Self::Right
                | Self::SharpRight
                | Self::UTurn
        )
    }
}

/// A turn of `angle` degrees (positive right), or `None` when it's straight on.
pub fn classify_turn(angle: f64) -> Option<ManeuverKind> {
    let size = angle.abs();
    let right = angle > 0.0;
    let kind = if size < 30.0 {
        return None;
    } else if size < 60.0 {
        if right {
            ManeuverKind::SlightRight
        } else {
            ManeuverKind::SlightLeft
        }
    } else if size < 135.0 {
        if right {
            ManeuverKind::Right
        } else {
            ManeuverKind::Left
        }
    } else if size < 165.0 {
        if right {
            ManeuverKind::SharpRight
        } else {
            ManeuverKind::SharpLeft
        }
    } else {
        ManeuverKind::UTurn
    };
    Some(kind)
}

/// Where a lane leads, as a lane's markings say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneDirection {
    Straight,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    UTurn,
}

impl LaneDirection {
    /// An OSRM lane indication (`"slight left"`, …); `None` for `"none"` or unknown ones.
    pub fn from_indication(indication: &str) -> Option<Self> {
        Some(match indication {
            "straight" => Self::Straight,
            "slight left" => Self::SlightLeft,
            "left" => Self::Left,
            "sharp left" => Self::SharpLeft,
            "slight right" => Self::SlightRight,
            "right" => Self::Right,
            "sharp right" => Self::SharpRight,
            "uturn" => Self::UTurn,
            _ => return None,
        })
    }
}

/// One lane of the road where an instruction applies.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    /// Where it leads (several for a shared lane); empty when unmarked.
    pub directions: Vec<LaneDirection>,
    /// The route can take it.
    pub valid: bool,
    /// The direction it's taken in, when `valid`.
    pub taken: Option<LaneDirection>,
}

/// One instruction.
#[derive(Clone, Debug, PartialEq)]
pub struct Maneuver {
    pub kind: ManeuverKind,
    /// The street it leads onto, when named.
    pub street: Option<String>,
    /// Index in the route's points where it happens.
    pub at: usize,
    /// Metres from here to the next instruction.
    pub distance_m: f64,
    /// For `Depart`: the heading to set off in.
    pub heading: f64,
    /// For `Roundabout`: which exit (1 = the first).
    pub exit: Option<u32>,
    /// The lanes where it applies, left to right, when the router knows them (driving).
    pub lanes: Vec<Lane>,
    /// What the signposts there say (see `route::signpost`), driving.
    pub towards: Option<String>,
    /// For an exit off a motorway: its number, as signed.
    pub exit_number: Option<String>,
    /// For a roundabout: the point (index in the route's points) where it's left, and the
    /// turn that makes, degrees (positive right, ±180 back the way it came) — for its icon and
    /// for keeping the map zoomed in until it's left.
    pub exit_at: Option<usize>,
    pub exit_angle: Option<f64>,
    /// The numbers of the road it leads onto ("A6b", "E15"), as on the signs (driving).
    pub roads: Vec<String>,
}

/// A step with its instruction already known, as IGN's router gives them: the instruction
/// applies where the step starts, its street and path are what follows.
#[derive(Clone, Debug, PartialEq)]
pub struct GivenStep {
    pub kind: ManeuverKind,
    pub street: Option<String>,
    pub exit: Option<u32>,
    /// See [`Maneuver::lanes`].
    pub lanes: Vec<Lane>,
    pub towards: Option<String>,
    pub exit_number: Option<String>,
    /// See [`Maneuver::roads`].
    pub roads: Vec<String>,
    /// `(lon, lat)` path.
    pub points: Vec<(f64, f64)>,
}

/// An OSRM-style instruction (`type`, `modifier`), as IGN's router gives it. Valhalla also
/// says "continue" or "end of road" with a side: the side decides. Driving routes add forks,
/// ramps on and off motorways and merges, each with a side.
pub fn kind_from_instruction(kind: &str, modifier: Option<&str>) -> ManeuverKind {
    let left = modifier.is_some_and(|modifier| modifier.contains("left"));
    match kind {
        "depart" => return ManeuverKind::Depart,
        "arrive" => return ManeuverKind::Arrive,
        "roundabout" | "rotary" | "roundabout turn" => return ManeuverKind::Roundabout,
        "exit roundabout" | "exit rotary" => return ManeuverKind::RoundaboutExit,
        "fork" if left => return ManeuverKind::KeepLeft,
        "fork" if modifier.is_some_and(|modifier| modifier.contains("right")) => {
            return ManeuverKind::KeepRight;
        }
        "on ramp" if left => return ManeuverKind::RampLeft,
        "on ramp" => return ManeuverKind::RampRight,
        // Exits are on the right, unless said otherwise.
        "off ramp" if left => return ManeuverKind::ExitLeft,
        "off ramp" => return ManeuverKind::ExitRight,
        "merge" => return ManeuverKind::Merge,
        _ => {}
    }
    match modifier {
        Some("slight left") => ManeuverKind::SlightLeft,
        Some("left") => ManeuverKind::Left,
        Some("sharp left") => ManeuverKind::SharpLeft,
        Some("slight right") => ManeuverKind::SlightRight,
        Some("right") => ManeuverKind::Right,
        Some("sharp right") => ManeuverKind::SharpRight,
        Some("uturn") => ManeuverKind::UTurn,
        _ => ManeuverKind::Continue,
    }
}

/// The route's path and instructions from steps whose instructions are known (see
/// [`GivenStep`]). Straight-on steps along the street already walked add nothing.
pub fn assemble(steps: &[GivenStep]) -> (Vec<(f64, f64)>, Vec<Maneuver>) {
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut maneuvers: Vec<Maneuver> = Vec::new();
    let mut street: Option<String> = None;
    for step in steps {
        let mut step_points = step.points.iter().copied();
        let start = match (points.last(), step.points.first()) {
            (Some(last), Some(first)) if distance_m(*last, *first) < 0.5 => {
                step_points.next();
                points.len() - 1
            }
            _ => points.len(),
        };
        points.extend(step_points);
        let same_street = step.street.is_some() && step.street == street;
        let redundant = match step.kind {
            ManeuverKind::Depart => !maneuvers.is_empty(),
            ManeuverKind::Arrive => false,
            ManeuverKind::Continue => same_street || step.street.is_none(),
            _ => false,
        };
        if step.street.is_some() {
            street = step.street.clone();
        }
        if redundant || step.kind == ManeuverKind::Arrive {
            continue;
        }
        // Leaving a roundabout: where its instruction ends, and the road it leads onto.
        if step.kind == ManeuverKind::RoundaboutExit {
            if let Some(roundabout) = maneuvers
                .last_mut()
                .filter(|last| last.kind == ManeuverKind::Roundabout)
            {
                roundabout.exit_at = Some(start.min(points.len().saturating_sub(1)));
                if step.street.is_some() {
                    roundabout.street = step.street.clone();
                }
                if !step.roads.is_empty() {
                    roundabout.roads = step.roads.clone();
                }
            }
            continue;
        }
        maneuvers.push(Maneuver {
            kind: step.kind,
            // A bend along the street already walked isn't "onto" it.
            street: if same_street {
                None
            } else {
                step.street.clone()
            },
            at: start.min(points.len().saturating_sub(1)),
            distance_m: 0.0,
            heading: 0.0,
            exit: step.exit,
            lanes: step.lanes.clone(),
            towards: step.towards.clone(),
            exit_number: step.exit_number.clone(),
            exit_at: None,
            exit_angle: None,
            roads: step.roads.clone(),
        });
    }
    if points.len() < 2 {
        return (points, Vec::new());
    }
    let along = cumulative(&points);
    // Each roundabout's turn: the way in against the way out.
    for roundabout in maneuvers.iter_mut().filter(|m| m.kind == ManeuverKind::Roundabout) {
        let Some(exit_at) = roundabout.exit_at else {
            continue;
        };
        let (entry, exit) = (along[roundabout.at.min(along.len() - 1)], along[exit_at.min(along.len() - 1)]);
        let way_in = bearing(point_at(&points, &along, entry - HEADING_SPAN_M), point_at(&points, &along, entry));
        let way_out = bearing(point_at(&points, &along, exit), point_at(&points, &along, exit + HEADING_SPAN_M));
        roundabout.exit_angle = Some(turn_angle(way_in, way_out));
    }
    match maneuvers.first_mut() {
        Some(first) if first.kind == ManeuverKind::Depart => first.at = 0,
        _ => maneuvers.insert(0, maneuver(ManeuverKind::Depart, None, 0)),
    }
    maneuvers[0].heading = bearing(points[0], point_at(&points, &along, HEADING_SPAN_M));
    maneuvers.push(maneuver(ManeuverKind::Arrive, None, points.len() - 1));
    for index in 0..maneuvers.len() - 1 {
        maneuvers[index].distance_m = along[maneuvers[index + 1].at] - along[maneuvers[index].at];
    }
    (points, maneuvers)
}

/// The route's whole path and its instructions, from `Depart` to `Arrive`.
pub fn build(steps: &[RawStep]) -> (Vec<(f64, f64)>, Vec<Maneuver>) {
    // One path, remembering where each step starts in it.
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut starts = Vec::with_capacity(steps.len());
    for step in steps {
        let mut step_points = step.points.iter().copied();
        // Steps usually share their joining point: keep it once, as this step's start.
        let start = match (points.last(), step.points.first()) {
            (Some(last), Some(first)) if distance_m(*last, *first) < 0.5 => {
                step_points.next();
                points.len() - 1
            }
            _ => points.len(),
        };
        starts.push(start);
        points.extend(step_points);
    }
    if points.len() < 2 {
        return (points, Vec::new());
    }
    let along = cumulative(&points);
    let heading_at = |at: f64, ahead: bool| {
        let (a, b) = if ahead {
            (at, at + HEADING_SPAN_M)
        } else {
            (at - HEADING_SPAN_M, at)
        };
        bearing(point_at(&points, &along, a), point_at(&points, &along, b))
    };

    // The street set off along: the first step's, else one named within the first few metres
    // (routes often start on an unnamed footway joining it).
    let depart_street = steps
        .iter()
        .zip(&starts)
        .take_while(|(_, start)| along[(**start).min(along.len() - 1)] < 30.0)
        .find(|(step, _)| !step.street.is_empty())
        .map(|(step, _)| step.street.clone());
    let mut maneuvers = vec![Maneuver {
        kind: ManeuverKind::Depart,
        street: depart_street,
        at: 0,
        distance_m: 0.0,
        heading: heading_at(0.0, true),
        exit: None,
        lanes: Vec::new(),
        towards: None,
        exit_number: None,
        exit_at: None,
        exit_angle: None,
        roads: Vec::new(),
    }];
    let mut street = steps
        .first()
        .map(|step| step.street.clone())
        .unwrap_or_default();

    for (index, step) in steps.iter().enumerate().skip(1) {
        let at = starts[index];
        let named = (!step.street.is_empty()).then(|| step.street.clone());
        if step.direction == "STAIRS" {
            if maneuvers
                .last()
                .is_none_or(|last| last.kind != ManeuverKind::Stairs)
            {
                maneuvers.push(maneuver(ManeuverKind::Stairs, named.clone(), at));
            }
        } else if let Some(kind) = classify_turn(turn_angle(
            heading_at(along[at], false),
            heading_at(along[at], true),
        )) {
            maneuvers.push(maneuver(kind, named.clone(), at));
        } else if let Some(name) = &named
            && *name != street
        {
            maneuvers.push(maneuver(ManeuverKind::Continue, named.clone(), at));
        }
        if let Some(name) = named {
            street = name;
        }
    }

    // A turn just after another is one manoeuvre through a crossing: keep the overall turn.
    let mut merged: Vec<Maneuver> = Vec::with_capacity(maneuvers.len());
    for next in maneuvers {
        if let Some(previous) = merged.last_mut()
            && previous.kind.is_turn()
            && next.kind.is_turn()
            && along[next.at] - along[previous.at] < MERGE_TURNS_M
        {
            let overall = turn_angle(
                heading_at(along[previous.at], false),
                heading_at(along[next.at], true),
            );
            match classify_turn(overall) {
                Some(kind) => {
                    previous.kind = kind;
                    previous.street = next.street.or(previous.street.take());
                }
                None => {
                    merged.pop();
                }
            }
            continue;
        }
        merged.push(next);
    }
    merged.push(maneuver(ManeuverKind::Arrive, None, points.len() - 1));

    for index in 0..merged.len() - 1 {
        merged[index].distance_m = along[merged[index + 1].at] - along[merged[index].at];
    }
    (points, merged)
}

fn maneuver(kind: ManeuverKind, street: Option<String>, at: usize) -> Maneuver {
    Maneuver {
        kind,
        street,
        at,
        distance_m: 0.0,
        heading: 0.0,
        exit: None,
        lanes: Vec::new(),
        towards: None,
        exit_number: None,
        exit_at: None,
        exit_angle: None,
        roads: Vec::new(),
    }
}

/// The instruction, as shown: "Turn left onto Rue de Rivoli". `destination` names `Arrive`.
pub fn instruction_text(maneuver: &Maneuver, destination: &str) -> String {
    let onto = |verb: &str| match &maneuver.street {
        Some(street) => format!("{verb} onto {street}"),
        None => verb.to_string(),
    };
    match maneuver.kind {
        ManeuverKind::Depart => {
            let direction = compass_word(maneuver.heading);
            match &maneuver.street {
                Some(street) => format!("Head {direction} on {street}"),
                None => format!("Head {direction}"),
            }
        }
        ManeuverKind::Continue => onto("Continue"),
        ManeuverKind::SlightLeft => onto("Turn slightly left"),
        ManeuverKind::Left => onto("Turn left"),
        ManeuverKind::SharpLeft => onto("Turn sharp left"),
        ManeuverKind::SlightRight => onto("Turn slightly right"),
        ManeuverKind::Right => onto("Turn right"),
        ManeuverKind::SharpRight => onto("Turn sharp right"),
        ManeuverKind::UTurn => "Make a U-turn".to_string(),
        ManeuverKind::Roundabout => match maneuver.exit {
            Some(exit) => onto(&format!(
                "At the roundabout, take the {} exit",
                ordinal(exit)
            )),
            None => onto("Go round the roundabout"),
        },
        ManeuverKind::Stairs => "Take the stairs".to_string(),
        ManeuverKind::KeepLeft => onto("Keep left"),
        ManeuverKind::KeepRight => onto("Keep right"),
        ManeuverKind::RampLeft => onto("Take the ramp on the left"),
        ManeuverKind::RampRight => onto("Take the ramp on the right"),
        ManeuverKind::ExitLeft | ManeuverKind::ExitRight => {
            let side = if maneuver.kind == ManeuverKind::ExitLeft {
                "left"
            } else {
                "right"
            };
            match &maneuver.exit_number {
                Some(number) => onto(&format!("Take exit {number} on the {side}")),
                None => onto(&format!("Take the exit on the {side}")),
            }
        }
        ManeuverKind::Merge => onto("Merge"),
        ManeuverKind::RoundaboutExit => onto("Leave the roundabout"),
        ManeuverKind::Waypoint => match &maneuver.street {
            Some(stop) => format!("Arrive at {stop}"),
            None => "Arrive at your stop".to_string(),
        },
        ManeuverKind::PickUp => match &maneuver.street {
            Some(bike) => format!("Pick up a {bike}"),
            None => "Pick up the bike".to_string(),
        },
        ManeuverKind::DropOff => match &maneuver.street {
            Some(station) => format!("Leave the bike at {station}"),
            None => "Leave the bike".to_string(),
        },
        ManeuverKind::Arrive if destination.is_empty() => "Arrive".to_string(),
        ManeuverKind::Arrive => format!("Arrive at {destination}"),
    }
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn compass_word(heading: f64) -> &'static str {
    const WORDS: [&str; 8] = [
        "north",
        "northeast",
        "east",
        "southeast",
        "south",
        "southwest",
        "west",
        "northwest",
    ];
    WORDS[((heading.rem_euclid(360.0) + 22.5) / 45.0) as usize % 8]
}

/// The arrow a lane strip shows for `direction`.
pub fn lane_icon(direction: LaneDirection) -> Bytes {
    match direction {
        LaneDirection::Straight => lucide::arrow_up(),
        LaneDirection::SlightLeft => lucide::arrow_up_left(),
        LaneDirection::Left | LaneDirection::SharpLeft => lucide::corner_up_left(),
        LaneDirection::SlightRight => lucide::arrow_up_right(),
        LaneDirection::Right | LaneDirection::SharpRight => lucide::corner_up_right(),
        LaneDirection::UTurn => lucide::undo_2(),
    }
}

/// `maneuver`'s icon: for a roundabout whose exit is known, one drawn for that exit (see
/// [`roundabout_icon`]); else its kind's.
pub fn icon_for(maneuver: &Maneuver) -> Bytes {
    match (maneuver.kind, maneuver.exit_angle) {
        (ManeuverKind::Roundabout, Some(angle)) => roundabout_icon(angle),
        (kind, _) => maneuver_icon(kind),
    }
}

/// A roundabout seen from above, entered from the bottom and driven round anticlockwise (as on
/// the right of the road): the way round drawn thick, out at `angle` degrees off the way in
/// (positive right) with an arrow — at a glance, which way out. Same style as the Lucide icons
/// (24 px, stroked in `currentColor`).
pub fn roundabout_icon(angle: f64) -> Bytes {
    let (cx, cy, ring, reach) = (12.0, 11.0, 4.0, 10.5);
    // Screen angle of the exit, clockwise from up; the way in is straight up from the bottom.
    let exit = angle.clamp(-179.0, 179.0);
    let at = |degrees: f64, radius: f64| {
        let radians = degrees.to_radians();
        (cx + radius * radians.sin(), cy - radius * radians.cos())
    };
    let (sx, sy) = at(180.0, ring);
    let (ex, ey) = at(exit, ring);
    let (ox, oy) = at(exit, reach);
    // Anticlockwise on screen from the bottom: up the right side first. The span covered is
    // 180° − exit: past half the ring for an exit on the left.
    let span = 180.0 - exit;
    let large = u8::from(span > 180.0);
    // The arrow's head at the outer end, along the way out.
    let back = |side: f64| at(exit + side, reach - 2.6);
    let ((lx, ly), (rx, ry)) = (back(-11.0), back(11.0));
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"><circle cx="{cx}" cy="{cy}" r="{ring}" stroke-width="1" stroke-opacity="0.5"/><path d="M12 23 L{sx:.2} {sy:.2} A{ring} {ring} 0 {large} 0 {ex:.2} {ey:.2} L{ox:.2} {oy:.2}" stroke-width="2.4"/><path d="M{lx:.2} {ly:.2} L{ox:.2} {oy:.2} L{rx:.2} {ry:.2}" stroke-width="2.4"/></svg>"#
    );
    Bytes::from(svg)
}

pub fn maneuver_icon(kind: ManeuverKind) -> Bytes {
    match kind {
        ManeuverKind::Depart => lucide::navigation(),
        ManeuverKind::Continue => lucide::arrow_up(),
        ManeuverKind::SlightLeft => lucide::arrow_up_left(),
        ManeuverKind::Left | ManeuverKind::SharpLeft => lucide::corner_up_left(),
        ManeuverKind::SlightRight => lucide::arrow_up_right(),
        ManeuverKind::Right | ManeuverKind::SharpRight => lucide::corner_up_right(),
        ManeuverKind::UTurn => lucide::undo_2(),
        ManeuverKind::Roundabout => lucide::rotate_cw(),
        ManeuverKind::Stairs => lucide::footprints(),
        ManeuverKind::KeepLeft | ManeuverKind::RampLeft | ManeuverKind::ExitLeft => {
            lucide::arrow_up_left()
        }
        ManeuverKind::KeepRight | ManeuverKind::RampRight | ManeuverKind::ExitRight => {
            lucide::arrow_up_right()
        }
        ManeuverKind::Merge => lucide::merge(),
        ManeuverKind::Waypoint => lucide::map_pin(),
        ManeuverKind::PickUp => lucide::bike(),
        ManeuverKind::DropOff => lucide::lock(),
        ManeuverKind::RoundaboutExit => lucide::rotate_ccw(),
        ManeuverKind::Arrive => lucide::flag(),
    }
}

/// `"120 m"`, `"1.4 km"`, `"23 km"`, rounded the way distances are read.
pub fn distance_text(metres: f64) -> String {
    if metres < 50.0 {
        format!("{} m", (metres / 5.0).round() as i64 * 5)
    } else if metres < 1000.0 {
        format!("{} m", (metres / 10.0).round() as i64 * 10)
    } else if metres < 10_000.0 {
        format!("{:.1} km", metres / 1000.0)
    } else {
        format!("{} km", (metres / 1000.0).round() as i64)
    }
}
