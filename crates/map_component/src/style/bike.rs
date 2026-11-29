//! Cycling overlay for the OpenMapTiles schema: fades the road network and draws over it the
//! ways a bike can take off the roads, coloured by how hard they ride —
//!
//! - **easy** (green): cycleways, and paved tracks (farm and forest roads with tarmac);
//! - **gravel** (amber): unpaved tracks, or tracks of unknown surface — fine on a hybrid or a
//!   mountain bike, hard going on a road bike;
//! - **rough** (red): unpaved paths and bridleways — single track, for a mountain bike.
//!
//! Footways, pedestrian streets and steps aren't drawn (bikes are usually not allowed or must
//! be pushed), nor are private tracks (`access=no`).
//!
//! From OpenMapTiles' `transportation` alone, difficulty goes by class and surface. rusty_map's
//! own tiles add `bike_ways` (`tools/tiles`: `tracktype`, `mtb:scale`, smoothness, a finer
//! surface, cycle lanes on roads, bike access) and `bike_routes` (signed routes): drawn over
//! the coarse layers, they correct them where present — other tile sources lack them, and the
//! coarse layers show alone. Painted lanes and contraflow streets are green dashes; signed
//! routes are a purple band under it all, with their numbers along them.

use freya::engine::prelude::Color;

use super::{
    ColorExpr, Filter, LineCap, LineJoin, LineLayer, MatchValue, NumExpr, StyleLayer, StyleSpec,
    SymbolLayer, TextExpr, TextPlacement, TextTransform,
};

/// Opacity multiplier for the base style's own roads, so the cycling ways stand out.
const ROAD_FADE: f64 = 0.45;

pub const EASY: Color = Color::from_rgb(30, 150, 75);
pub const GRAVEL: Color = Color::from_rgb(222, 150, 20);
pub const ROUGH: Color = Color::from_rgb(205, 55, 50);
/// Signed cycle routes: a translucent band under the ways…
pub const ROUTE: Color = Color::from_argb(110, 130, 60, 200);
/// …and their numbers.
const ROUTE_TEXT: Color = Color::from_rgb(105, 40, 170);
const CASING: Color = Color::from_argb(230, 255, 255, 255);

/// `base` with the cycling overlay applied.
pub fn with_bikes(base: &StyleSpec) -> StyleSpec {
    let mut layers: Vec<StyleLayer> = base
        .layers
        .iter()
        .map(|layer| match layer {
            StyleLayer::Line(line) if line.source_layer == "transportation" => {
                let mut faded = line.clone();
                faded.opacity = line.opacity.scaled(ROAD_FADE);
                StyleLayer::Line(faded)
            }
            other => other.clone(),
        })
        .collect();

    let public = Filter::Neq("access".into(), text("no"));
    let unpaved = Filter::Eq("surface".into(), text("unpaved"));
    let paved = Filter::Eq("surface".into(), text("paved"));
    let track = Filter::Eq("class".into(), text("track"));
    let kinds = [
        (
            Filter::All(vec![
                Filter::Eq("class".into(), text("path")),
                Filter::Eq("subclass".into(), text("cycleway")),
                public.clone(),
            ]),
            EASY,
            11.0,
        ),
        (Filter::All(vec![track.clone(), paved.clone(), public.clone()]), EASY, 12.0),
        (
            Filter::All(vec![track, Filter::Not(Box::new(paved)), public.clone()]),
            GRAVEL,
            12.0,
        ),
        (
            Filter::All(vec![
                Filter::Eq("class".into(), text("path")),
                Filter::In("subclass".into(), vec![text("path"), text("bridleway")]),
                unpaved,
                public,
            ]),
            ROUGH,
            13.0,
        ),
    ];
    let widths = [(11.0, 1.2), (13.0, 2.0), (16.0, 3.5), (19.0, 6.0)];
    for (filter, color, min_zoom) in kinds {
        let casing = widths.map(|(zoom, width)| (zoom, width + 2.0));
        layers.push(line(filter.clone(), CASING, min_zoom, &casing));
        layers.push(line(filter, color, min_zoom, &widths));
    }

    // rusty_map's own tiles: signed routes under, then the precise ways over the coarse ones.
    let route_widths = [(5.0, 2.0), (10.0, 4.0), (14.0, 9.0), (19.0, 16.0)];
    layers.push(line_in("bike_routes", None, ROUTE, 5.0, &route_widths, None));
    let kind = |kinds: &[&str]| {
        Filter::In("kind".into(), kinds.iter().map(|kind| text(kind)).collect())
    };
    let any = |key: &str, values: &[&str]| {
        Filter::In(key.into(), values.iter().map(|value| text(value)).collect())
    };
    let off_road = kind(&["track", "path", "footway", "bridleway"]);
    let precise = [
        // Off the road, unless better known: gravel.
        (off_road.clone(), GRAVEL),
        (
            Filter::Any(vec![
                kind(&["cycleway"]),
                Filter::All(vec![
                    off_road.clone(),
                    Filter::Any(vec![any("surface", &["paved"]), any("tracktype", &["grade1"])]),
                ]),
            ]),
            EASY,
        ),
        (
            Filter::All(vec![
                off_road,
                Filter::Any(vec![
                    Filter::Gt("mtb_scale".into(), 0.0),
                    any("tracktype", &["grade4", "grade5"]),
                    any("smoothness", &["bad", "very_bad", "horrible", "very_horrible", "impassable"]),
                    Filter::All(vec![kind(&["path", "bridleway"]), any("surface", &["ground"])]),
                ]),
            ]),
            ROUGH,
        ),
    ];
    for (filter, color) in precise {
        let casing = widths.map(|(zoom, width)| (zoom, width + 2.0));
        layers.push(line_in("bike_ways", Some(filter.clone()), CASING, 11.0, &casing, None));
        layers.push(line_in("bike_ways", Some(filter), color, 11.0, &widths, None));
    }
    // Lanes painted on roads, and one-way streets open to bikes both ways: green dashes.
    let lane_widths = [(12.0, 1.0), (14.0, 1.8), (16.0, 3.0), (19.0, 5.0)];
    layers.push(line_in(
        "bike_ways",
        Some(kind(&["road"])),
        EASY,
        12.0,
        &lane_widths,
        Some(vec![2.0, 1.5]),
    ));
    layers.push(route_numbers());

    StyleSpec {
        layers,
        ..base.clone()
    }
}

/// The number of the most important route along a way ("EV6", "V50"), along it.
fn route_numbers() -> StyleLayer {
    StyleLayer::Symbol(SymbolLayer {
        source_layer: "bike_routes".into(),
        min_zoom: 10.0,
        max_zoom: 24.0,
        filter: Some(Filter::Has("route_1_ref".into())),
        text_field: Some(TextExpr::Get("route_1_ref".into())),
        text_size: NumExpr::ZoomInterp {
            base: 1.0,
            stops: vec![(10.0, 10.0), (16.0, 13.0)],
        },
        text_font_bold: true,
        text_transform: TextTransform::None,
        placement: TextPlacement::Line,
        sort_key: None,
        text_color: ColorExpr::Static(ROUTE_TEXT),
        halo_color: Color::WHITE,
        halo_width: 1.5,
    })
}

fn text(value: &str) -> MatchValue {
    MatchValue::Str(value.to_string())
}

fn line(filter: Filter, color: Color, min_zoom: f64, widths: &[(f64, f64)]) -> StyleLayer {
    line_in("transportation", Some(filter), color, min_zoom, widths, None)
}

fn line_in(
    source_layer: &str,
    filter: Option<Filter>,
    color: Color,
    min_zoom: f64,
    widths: &[(f64, f64)],
    dasharray: Option<Vec<f32>>,
) -> StyleLayer {
    StyleLayer::Line(LineLayer {
        source_layer: source_layer.into(),
        min_zoom,
        max_zoom: 24.0,
        filter,
        color: ColorExpr::Static(color),
        width: NumExpr::ZoomInterp {
            base: 1.4,
            stops: widths.to_vec(),
        },
        opacity: NumExpr::Static(1.0),
        dasharray,
        cap: LineCap::Round,
        join: LineJoin::Round,
    })
}
