//! On the map, for trip recording (see `crate::recording`): while a trip records, a chip with how
//! far and how long, and Stop; a recorded trip picked in Settings, drawn — its line, its start
//! and end, framed — with a chip naming it that takes it off again.

use std::rc::Rc;

use freya::{icons::lucide, prelude::*};
use map_component::{IconGlyph, Insets, MapController, MapItem, MapLayer, util::viewport::lonlat_to_world};
use torin::position::Position;

use crate::{
    components::{
        navigation::{NavigationController, maneuvers::distance_text},
        theme,
        transit::{TransitController, duration_text, when::now_unix},
    },
    mobile::{Haptic, haptic, tap_padding, text_size, use_screen},
    recording,
};

/// Below the search box, left: where the recording chip sits (and a shown trip's chip, under
/// it when both show).
fn chip_top(screen_top: f32, below_recording: bool) -> f32 {
    screen_top + 12.0 + if below_recording { 48.0 } else { 0.0 }
}

/// While a trip records (and no guidance takes the screen): a red dot, how far and how long,
/// and Stop.
#[derive(PartialEq)]
pub struct RecordingChip {}

impl Component for RecordingChip {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        // Each point kept moves the figures on.
        recording::use_changes().read();
        let nav = use_consume::<NavigationController>();
        let Some((start, distance_m)) = recording::under_way() else {
            return rect().into_element();
        };
        if nav.is_active() {
            return rect().into_element();
        }
        rect()
            .position(
                Position::new_absolute()
                    .top(chip_top(screen.controls_top(), false))
                    .left(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(8.0)
            .padding((4.0f32, 4.0f32, 4.0f32, 12.0f32))
            .corner_radius(18.0f32)
            .background(theme::chip())
            .shadow((0.0f32, 1.0f32, 4.0f32, 0.0f32, Color::from_argb(60, 0, 0, 0)))
            .child(
                rect()
                    .width(Size::px(10.0))
                    .height(Size::px(10.0))
                    .corner_radius(5.0f32)
                    .background(STOP_RED),
            )
            .child(
                label()
                    .text({
                        let elapsed = now_unix() - start;
                        let time = if elapsed < 60 {
                            "<1 min".to_string()
                        } else {
                            duration_text(elapsed)
                        };
                        format!("Recording · {} · {time}", distance_text(distance_m))
                    })
                    .font_size(text_size(13.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text()),
            )
            .child(
                rect()
                    .padding((tap_padding(6.0), 12.0))
                    .corner_radius(14.0f32)
                    .background(STOP_RED)
                    .cursor(CursorIcon::Pointer)
                    .on_press(|_: Event<PressEventData>| {
                        haptic(Haptic::Toggle);
                        recording::stop();
                    })
                    .child(
                        label()
                            .text("Stop")
                            .font_size(text_size(13.0))
                            .font_weight(FontWeight::BOLD)
                            .color(Color::WHITE),
                    ),
            )
            .into_element()
    }
}

const STOP_RED: Color = Color::from_rgb(217, 48, 37);

/// While a trip is parked (the planner pulled down, see `TransitController::park_planner`): a
/// chip naming its destination that reopens the planner; its ✕ forgets the trip.
#[derive(PartialEq)]
pub struct ParkedTripChip {
    pub transit: TransitController,
}

impl Component for ParkedTripChip {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let ShownTrip(shown) = use_consume::<ShownTrip>();
        recording::use_changes().read();
        let nav = use_consume::<NavigationController>();
        let Some(trip) = self.transit.parked.read().clone() else {
            return rect().into_element();
        };
        if nav.is_active() {
            return rect().into_element();
        }
        // Under the recording chip and the shown trip's, one row each.
        let rows = usize::from(recording::recording()) + usize::from(shown.read().is_some());
        let mut open = self.transit.clone();
        let mut forget = self.transit.clone();
        rect()
            .position(
                Position::new_absolute()
                    .top(chip_top(screen.controls_top(), false) + 48.0 * rows as f32)
                    .left(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(8.0)
            .padding((tap_padding(6.0), 8.0, tap_padding(6.0), 12.0))
            .corner_radius(18.0f32)
            .background(theme::chip())
            .shadow((0.0f32, 1.0f32, 4.0f32, 0.0f32, Color::from_argb(60, 0, 0, 0)))
            // Keeps a long name on one line, clear of the buttons on the right.
            .max_width(Size::px(260.0))
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                open.unpark_planner();
            })
            .child(
                SvgViewer::new(lucide::route())
                    .width(Size::px(16.0))
                    .height(Size::px(16.0))
                    .color(TRIP_COLOR),
            )
            .child(
                label()
                    .text(format!("Trip to {}", trip.to.name))
                    .max_lines(1)
                    .text_overflow(TextOverflow::Ellipsis)
                    .font_size(text_size(13.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text()),
            )
            .child(
                rect()
                    .padding(4.0f32)
                    .cursor(CursorIcon::Pointer)
                    .a11y_alt("Forget the trip")
                    .on_press(move |e: Event<PressEventData>| {
                        // Not also a tap on the chip, which would reopen the trip.
                        e.stop_propagation();
                        haptic(Haptic::Press);
                        forget.parked.set(None);
                    })
                    .child(
                        SvgViewer::new(lucide::x())
                            .width(Size::px(16.0))
                            .height(Size::px(16.0))
                            .color(theme::text_muted()),
                    ),
            )
            .into_element()
    }
}

/// The layer a shown trip is drawn in.
const TRIP_LAYER: u64 = 0x7472_6970; // "trip"
const TRIP_COLOR: Color = Color::from_rgb(214, 48, 120);
const START_COLOR: Color = Color::from_rgb(52, 168, 83);

/// A trip to show: its name and its line, `(lon, lat)`.
#[derive(Clone, PartialEq)]
pub struct TripShown {
    pub title: String,
    pub line: Rc<Vec<(f64, f64)>>,
}

/// The trip on the map, if any: provided by the home page, set from Settings.
#[derive(Clone, Copy)]
pub struct ShownTrip(pub State<Option<TripShown>>);

/// Draws [`ShownTrip`]'s trip, framed below the search box; the chip's ✕ takes it off.
#[derive(PartialEq)]
pub struct TripOnMap {
    pub map: MapController,
}

impl Component for TripOnMap {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let ShownTrip(mut shown) = use_consume::<ShownTrip>();
        use_side_effect({
            let mut map = self.map.clone();
            move || {
                let Some(trip) = shown.read().clone() else {
                    map.remove_layer(TRIP_LAYER);
                    return;
                };
                let (Some(&first), Some(&last)) = (trip.line.first(), trip.line.last()) else {
                    return;
                };
                map.set_layer(MapLayer::new(
                    TRIP_LAYER,
                    vec![
                        MapItem::polyline_lonlat(&trip.line, TRIP_COLOR, 5.0, false),
                        MapItem::icon_lonlat(0, first.0, first.1, IconGlyph::Dot, 0.0, START_COLOR, 20.0),
                        MapItem::icon_lonlat(1, last.0, last.1, IconGlyph::Dot, 0.0, TRIP_COLOR, 20.0),
                    ],
                ));
                let bounds = trip.line.iter().fold(None, |bounds, &(lon, lat)| {
                    let (x, y) = lonlat_to_world(lon, lat);
                    Some(match bounds {
                        None => ((x, y), (x, y)),
                        Some(((min_x, min_y), (max_x, max_y))) => {
                            ((x.min(min_x), y.min(min_y)), (x.max(max_x), y.max(max_y)))
                        }
                    })
                });
                if let Some(bounds) = bounds {
                    let insets = screen.insets;
                    map.fit_world_bounds(
                        bounds,
                        Insets {
                            // Below the search box and the chip, above the scale bar.
                            top: insets.top + 120.0,
                            bottom: insets.bottom + 48.0,
                            left: 24.0,
                            right: 24.0,
                        },
                        17.0,
                    );
                }
            }
        });
        recording::use_changes().read();
        let Some(trip) = shown.read().clone() else {
            return rect().into_element();
        };
        let below_recording = recording::recording();
        rect()
            .position(
                Position::new_absolute()
                    .top(chip_top(screen.controls_top(), below_recording))
                    .left(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(8.0)
            .padding((tap_padding(6.0), 8.0, tap_padding(6.0), 12.0))
            .corner_radius(18.0f32)
            .background(theme::chip())
            .shadow((0.0f32, 1.0f32, 4.0f32, 0.0f32, Color::from_argb(60, 0, 0, 0)))
            .child(
                SvgViewer::new(lucide::route())
                    .width(Size::px(16.0))
                    .height(Size::px(16.0))
                    .color(TRIP_COLOR),
            )
            .child(
                label()
                    .text(format!("Trip · {}", trip.title))
                    .font_size(text_size(13.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text()),
            )
            .child(
                rect()
                    .padding(4.0f32)
                    .cursor(CursorIcon::Pointer)
                    .a11y_alt("Hide the trip")
                    .on_press(move |_: Event<PressEventData>| {
                        haptic(Haptic::Press);
                        shown.set(None);
                    })
                    .child(
                        SvgViewer::new(lucide::x())
                            .width(Size::px(16.0))
                            .height(Size::px(16.0))
                            .color(theme::text_muted()),
                    ),
            )
            .into_element()
    }
}
