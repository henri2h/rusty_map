//! The settings page: the map's theme, the vehicle (for an electric car's charge on arrival),
//! trip recording and the trips recorded, about the app,
//! and the credits for every data source it shows — the attribution their licences ask for, in
//! one place, beyond the map's own corner credit.
//! Drawn over the map inside `HomePage`, like the favorites page.

use std::rc::Rc;

use crate::components::theme;
use bytes::Bytes;
use freya::{icons::lucide, prelude::*};

use crate::{
    components::{
        charging,
        navigation::maneuvers::distance_text,
        theme::MapTheme,
        transit::{self, duration_text},
        trips::{ShownTrip, TripShown},
        vehicle::{self, Engine, Vehicle},
    },
    mobile::{Haptic, TOUCH, haptic, is_back, tap_padding, text_size, use_screen},
    recording::{self, Trip},
};

const ACCENT: Color = Color::from_rgb(26, 115, 232);

/// Maximum width of the centred column holding the cards.
const COLUMN_WIDTH: f32 = 640.0;

/// A data source the app shows, and how it must be credited.
struct Source {
    name: &'static str,
    /// What the app takes from it.
    provides: &'static str,
    /// The licence, when one licence covers it (Transitous' feeds each have their own).
    licence: Option<&'static str>,
    url: &'static str,
}

const SOURCES: &[Source] = &[
    Source {
        name: "© OpenStreetMap contributors",
        provides: "Map data, places, addresses, transit lines",
        licence: Some("ODbL 1.0"),
        url: "https://www.openstreetmap.org/copyright",
    },
    Source {
        name: "© OpenMapTiles",
        provides: "Vector tile schema and the OSM Bright map style",
        licence: None,
        url: "https://openmaptiles.org/",
    },
    Source {
        name: "Photon by komoot",
        provides: "Place and address search",
        licence: None,
        url: "https://photon.komoot.io/",
    },
    Source {
        name: "Transitous",
        provides: "Departures, trips, journey planning; walks outside France",
        licence: Some("per feed, see its sources"),
        url: transit::SOURCES_URL,
    },
    Source {
        name: "QualiCharge",
        provides: "EV chargers and their live availability",
        licence: None,
        url: charging::api::SOURCE_URL,
    },
    Source {
        name: "Wikipedia, Wikimedia Commons",
        provides: "Place descriptions and photos",
        licence: Some("CC BY-SA 4.0"),
        url: "https://creativecommons.org/licenses/by-sa/4.0/",
    },
    Source {
        name: "Wikidata",
        provides: "Place facts",
        licence: Some("CC0 1.0"),
        url: "https://www.wikidata.org/wiki/Wikidata:Licensing",
    },
    Source {
        name: "IGN Géoplateforme",
        provides: "Walking routes and elevation profiles",
        licence: Some("Licence Ouverte 2.0"),
        url: crate::components::navigation::elevation::SOURCE_URL,
    },
    Source {
        name: "Lucide",
        provides: "Icons",
        licence: Some("ISC"),
        url: "https://lucide.dev/license",
    },
];

/// Whether the settings page is open, provided by the home page for the search box's settings
/// button to open it.
#[derive(Clone, Copy)]
pub struct SettingsOpen(pub State<bool>);

#[derive(PartialEq)]
pub struct SettingsPage {
    pub open: State<bool>,
}

impl Component for SettingsPage {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        // Hooks before the early return: their count must not change between renders.
        let insets = use_screen().insets;
        let theme = use_consume::<State<MapTheme>>();
        let vehicle = vehicle::use_vehicle();
        let mut open = self.open;
        // Read from their files again as they change — only while the page is open: recording,
        // that's every point kept.
        let changes = recording::use_changes();
        let trips = use_memo(move || {
            changes.read();
            if *open.read() {
                Rc::new(recording::trips())
            } else {
                Rc::new(Vec::new())
            }
        });
        let shown = use_consume::<ShownTrip>();
        // The trip whose delete was tapped once: a second tap deletes it.
        let deleting = use_state(|| None::<i64>);
        if !*open.read() {
            return rect().into_element();
        }
        // Started or stopped: the button flips even before the trip has a point to list.
        changes.read();

        let mut column: Vec<Element> = vec![
            section_title(lucide::map(), "Map"),
            card(vec![
                label()
                    .text("Theme")
                    .font_size(text_size(15.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text())
                    .into_element(),
                label()
                    .text("Auto turns the map dark after sunset, and light again at dawn.")
                    .font_size(text_size(13.0))
                    .color(theme::text_muted())
                    .into_element(),
                theme_picker(theme),
            ]),
            section_title(lucide::car(), "Vehicle"),
            card(vehicle_card(vehicle)),
            section_title(lucide::route(), "Trips"),
            card(trips_card(&trips.read(), shown, open, deleting)),
            section_title(lucide::info(), "About"),
            card(vec![
                label()
                    .text("Rusty Map")
                    .font_size(text_size(15.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text())
                    .into_element(),
                label()
                    .text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .font_size(text_size(13.0))
                    .color(theme::text_muted())
                    .into_element(),
            ]),
            section_title(lucide::database(), "Data & attribution"),
        ];
        let rows = SOURCES
            .iter()
            .enumerate()
            .flat_map(|(index, source)| {
                let divider = (index > 0).then(|| {
                    rect()
                        .width(Size::fill())
                        .height(Size::px(1.0))
                        .background(theme::divider())
                        .into_element()
                });
                divider.into_iter().chain([source_row(source)])
            })
            .collect();
        column.push(card(rows));

        rect()
            .position(Position::new_absolute().top(0.).left(0.))
            .width(Size::percent(100.))
            .height(Size::percent(100.))
            // As the favorites page; the two are never open together.
            .layer(Layer::OverlayLevel(3))
            .background(theme::page())
            .vertical()
            .on_global_key_down(move |e: Event<KeyboardEventData>| {
                if is_back(&e.key) {
                    open.set(false);
                }
            })
            .child(
                rect()
                    .width(Size::fill())
                    .horizontal()
                    .cross_align(Alignment::Center)
                    .spacing(10.0)
                    .padding((14.0 + insets.top, 16.0, 14.0, 16.0))
                    .background(theme::surface())
                    .border(
                        Border::new()
                            .fill(theme::divider())
                            .width(1.0)
                            .alignment(BorderAlignment::Inner),
                    )
                    .child(
                        Button::new()
                            .flat()
                            .maybe(!TOUCH, |button| button.compact())
                            .on_press(move |_: Event<PressEventData>| open.set(false))
                            .child(icon(lucide::arrow_left(), theme::text_muted(), 18.0)),
                    )
                    .child(icon(lucide::settings(), theme::text_muted(), 18.0))
                    .child(
                        label()
                            .text("Settings")
                            .font_size(text_size(18.0))
                            .font_weight(FontWeight::BOLD)
                            .color(theme::text()),
                    ),
            )
            .child(
                ScrollView::new()
                    .width(Size::fill())
                    .height(Size::fill())
                    .direction(Direction::vertical())
                    .child(
                        rect()
                            .width(Size::fill())
                            .main_align(Alignment::Center)
                            .horizontal()
                            .child(
                                rect()
                                    .width(Size::fill())
                                    .max_width(Size::px(COLUMN_WIDTH))
                                    .padding((8.0, 16.0, 24.0 + insets.bottom, 16.0))
                                    .vertical()
                                    .children(column),
                            ),
                    ),
            )
            .into_element()
    }
}

/// One source: its name and what it provides, its licence; a tap opens its credits page.
fn source_row(source: &Source) -> Element {
    let url = source.url;
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .cross_align(Alignment::Center)
        .spacing(12.0)
        .padding((tap_padding(10.0), 0.0))
        .cursor(CursorIcon::Pointer)
        .on_press(move |_: Event<PressEventData>| {
            haptic(Haptic::Press);
            crate::mobile::open_url(url);
        })
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .spacing(2.0)
                .child(
                    label()
                        .text(source.name)
                        .font_size(text_size(14.0))
                        .font_weight(FontWeight::BOLD)
                        .color(theme::text()),
                )
                .child(
                    label()
                        .text(source.provides)
                        .font_size(text_size(12.0))
                        .color(theme::text_muted()),
                )
                .maybe_child(source.licence.map(|licence| {
                    label()
                        .text(licence)
                        .font_size(text_size(12.0))
                        .color(ACCENT)
                        .into_element()
                })),
        )
        .child(icon(lucide::external_link(), theme::text_muted(), 16.0))
        .into_element()
}

/// Start (or stop) recording a trip, then the trips recorded, newest first.
fn trips_card(
    trips: &[Trip],
    shown: ShownTrip,
    open: State<bool>,
    deleting: State<Option<i64>>,
) -> Vec<Element> {
    let mut rows = vec![
        rect()
            .horizontal()
            .content(Content::flex())
            .width(Size::fill())
            .cross_align(Alignment::Center)
            .spacing(12.0)
            .child(
                rect()
                    .vertical()
                    .width(Size::flex(1.0))
                    .spacing(2.0)
                    .child(
                        label()
                            .text("Record a trip")
                            .font_size(text_size(15.0))
                            .font_weight(FontWeight::BOLD)
                            .color(theme::text()),
                    )
                    .child(
                        label()
                            .text(
                                "Keeps where you go, in the background too, until you stop it \
                                 (here, or from the map).",
                            )
                            .font_size(text_size(13.0))
                            .color(theme::text_muted()),
                    ),
            )
            .child(record_button())
            .into_element(),
    ];
    if trips.is_empty() {
        rows.push(
            label()
                .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
                .text("No trips recorded yet.")
                .font_size(text_size(13.0))
                .color(theme::text_muted())
                .into_element(),
        );
    }
    for (index, trip) in trips.iter().take(30).enumerate() {
        let ongoing = trip.under_way();
        rows.push(
            rect()
                .width(Size::fill())
                .height(Size::px(1.0))
                .margin((if index == 0 { 8.0f32 } else { 0.0f32 }, 0.0f32, 0.0f32, 0.0f32))
                .background(theme::divider())
                .into_element(),
        );
        rows.push(trip_row(trip.clone(), ongoing, shown, open, deleting));
    }
    rows
}

/// Start recording a trip, or stop the one under way.
fn record_button() -> Element {
    let recording = recording::recording();
    let (text, background, svg) = if recording {
        ("Stop", Color::from_rgb(217, 48, 37), lucide::square())
    } else {
        ("Start", ACCENT, lucide::circle())
    };
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(6.0)
        .padding((tap_padding(8.0), 14.0))
        .corner_radius(18.0f32)
        .background(background)
        .cursor(CursorIcon::Pointer)
        .on_press(move |_: Event<PressEventData>| {
            haptic(Haptic::Toggle);
            if recording {
                recording::stop();
            } else {
                recording::start();
            }
        })
        .child(icon(svg, Color::WHITE, 14.0))
        .child(
            label()
                .text(text)
                .font_size(text_size(14.0))
                .font_weight(FontWeight::BOLD)
                .color(Color::WHITE),
        )
        .into_element()
}

/// One trip: when, how far and how long; a tap shows it on the map. Share sends it as GPX;
/// delete asks for a second tap.
fn trip_row(
    trip: Trip,
    ongoing: bool,
    ShownTrip(mut shown): ShownTrip,
    mut open: State<bool>,
    mut deleting: State<Option<i64>>,
) -> Element {
    let title = trip.title();
    let elapsed = trip.end - trip.start;
    let mut detail = format!(
        "{} · {}",
        distance_text(trip.distance_m),
        if elapsed < 60 { "<1 min".to_string() } else { duration_text(elapsed) }
    );
    if ongoing {
        detail.push_str(" · recording");
    }
    let confirming = *deleting.read() == Some(trip.start);
    let button = |svg: Bytes, color: Color, alt: &'static str| {
        rect()
            .padding(tap_padding(8.0))
            .cursor(CursorIcon::Pointer)
            .a11y_alt(alt)
            .child(icon(svg, color, 18.0))
    };
    let (share, remove) = (trip.clone(), trip.clone());
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .cross_align(Alignment::Center)
        .spacing(4.0)
        .padding((tap_padding(6.0), 0.0))
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .spacing(2.0)
                .cursor(CursorIcon::Pointer)
                .on_press({
                    let title = title.clone();
                    move |_: Event<PressEventData>| {
                        haptic(Haptic::Select);
                        shown.set(Some(TripShown {
                            title: title.clone(),
                            line: Rc::new(trip.line()),
                        }));
                        open.set(false);
                    }
                })
                .child(
                    label()
                        .text(title)
                        .font_size(text_size(14.0))
                        .font_weight(FontWeight::BOLD)
                        .color(theme::text()),
                )
                .child(
                    label()
                        .text(detail)
                        .font_size(text_size(12.0))
                        .color(if ongoing { ACCENT } else { theme::text_muted() }),
                ),
        )
        .child(
            button(lucide::share_2(), theme::text_muted(), "Share as GPX").on_press(
                move |_: Event<PressEventData>| {
                    haptic(Haptic::Press);
                    if let Some(path) = share.share()
                        && !cfg!(target_os = "android")
                    {
                        log::info!("[recording] saved {}", path.display());
                    }
                },
            ),
        )
        .child(
            button(
                lucide::trash_2(),
                if confirming { Color::from_rgb(217, 48, 37) } else { theme::text_muted() },
                if confirming { "Tap again to delete" } else { "Delete" },
            )
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                if confirming {
                    remove.delete();
                    deleting.set(None);
                } else {
                    deleting.set(Some(remove.start));
                }
            }),
        )
        .into_element()
}

fn card(children: Vec<Element>) -> Element {
    rect()
        .vertical()
        .width(Size::fill())
        .spacing(4.0)
        .padding((12.0f32, 16.0f32))
        .corner_radius(12.0f32)
        .background(theme::surface())
        .border(
            Border::new()
                .fill(theme::divider())
                .width(1.0)
                .alignment(BorderAlignment::Inner),
        )
        .children(children)
        .into_element()
}

fn section_title(svg: Bytes, text: &'static str) -> Element {
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(8.0)
        .margin((12.0f32, 4.0f32, 8.0f32, 4.0f32))
        .child(icon(svg, theme::text_muted(), 15.0))
        .child(
            label()
                .text(text)
                .font_size(text_size(13.0))
                .font_weight(FontWeight::BOLD)
                .color(theme::text_muted()),
        )
        .into_element()
}

fn icon(svg: Bytes, color: Color, size: f32) -> SvgViewer {
    SvgViewer::new(svg)
        .width(Size::px(size))
        .height(Size::px(size))
        .color(color)
}

/// Auto / Day / Night, side by side, the current one filled.
fn theme_picker(mut theme: State<MapTheme>) -> Element {
    let current = *theme.read();
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .spacing(8.0)
        .margin((6.0f32, 0.0f32, 0.0f32, 0.0f32))
        .children(MapTheme::ALL.into_iter().map(|option| {
            let selected = option == current;
            let (background, foreground) = if selected {
                (ACCENT, Color::WHITE)
            } else {
                (theme::surface_alt(), theme::text())
            };
            rect()
                .width(Size::flex(1.0))
                .padding((tap_padding(6.0), 8.0))
                .corner_radius(18.0f32)
                .background(background)
                .center()
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| {
                    if !selected {
                        haptic(Haptic::Toggle);
                        option.save();
                        theme.set(option);
                    }
                })
                .child(
                    label()
                        .text(option.label())
                        .font_size(text_size(13.0))
                        .font_weight(FontWeight::BOLD)
                        .color(foreground),
                )
                .into_element()
        }))
        .into_element()
}

/// The vehicle: fuel or electric, and for an electric car its battery, what it uses and the
/// reserve to keep, each with − and + (the planner and guidance work out the charge on arrival
/// from them).
fn vehicle_card(vehicle: State<Vehicle>) -> Vec<Element> {
    let current = *vehicle.read();
    let mut rows = vec![
        label()
            .text("Engine")
            .font_size(text_size(15.0))
            .font_weight(FontWeight::BOLD)
            .color(theme::text())
            .into_element(),
        label()
            .text("For an electric car, trips show the battery's charge on arrival at each stop.")
            .font_size(text_size(13.0))
            .color(theme::text_muted())
            .into_element(),
        choice_row(
            Engine::ALL.map(|engine| (engine.label(), engine == current.engine)),
            move |index| vehicle::update(vehicle, |v| v.engine = Engine::ALL[index]),
        ),
    ];
    if !current.is_electric() {
        return rows;
    }
    let clamp = |value: f64, (low, high): (f64, f64)| value.clamp(low, high);
    rows.push(stepper_row(
        "Battery",
        format!("{:.0} kWh", current.battery_kwh),
        move |step| {
            vehicle::update(vehicle, |v| {
                v.battery_kwh = clamp(v.battery_kwh + step * vehicle::BATTERY_STEP, vehicle::BATTERY_RANGE)
            })
        },
    ));
    rows.push(stepper_row(
        "Consumption",
        format!("{:.1} kWh/100 km", current.consumption),
        move |step| {
            vehicle::update(vehicle, |v| {
                v.consumption =
                    clamp(v.consumption + step * vehicle::CONSUMPTION_STEP, vehicle::CONSUMPTION_RANGE)
            })
        },
    ));
    rows.push(choice_row(
        vehicle::CONSUMPTION_PRESETS.map(|(name, value)| (name, (current.consumption - value).abs() < 0.05)),
        move |index| vehicle::update(vehicle, |v| v.consumption = vehicle::CONSUMPTION_PRESETS[index].1),
    ));
    rows.push(
        label()
            .text(
                "Your car's trip computer shows its own over a few weeks. Motorway speeds are \
                 added on top here.",
            )
            .font_size(text_size(12.0))
            .color(theme::text_muted())
            .into_element(),
    );
    rows.push(stepper_row(
        "Keep in reserve",
        format!("{:.0} %", current.reserve_pct),
        move |step| {
            vehicle::update(vehicle, |v| v.reserve_pct = (v.reserve_pct + step * 5.0).clamp(0.0, 40.0))
        },
    ));
    rows
}

/// Options side by side, the chosen one filled (as the theme's); `on_pick` gets the index.
fn choice_row<const N: usize>(
    options: [(&'static str, bool); N],
    on_pick: impl Fn(usize) + Clone + 'static,
) -> Element {
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .spacing(8.0)
        .margin((6.0f32, 0.0f32, 0.0f32, 0.0f32))
        .children(options.into_iter().enumerate().map(|(index, (name, selected))| {
            let (background, foreground) = if selected {
                (ACCENT, Color::WHITE)
            } else {
                (theme::surface_alt(), theme::text())
            };
            let on_pick = on_pick.clone();
            rect()
                .width(Size::flex(1.0))
                .padding((tap_padding(6.0), 8.0))
                .corner_radius(18.0f32)
                .background(background)
                .center()
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| {
                    if !selected {
                        haptic(Haptic::Toggle);
                        on_pick(index);
                    }
                })
                .child(
                    label()
                        .text(name)
                        .font_size(text_size(13.0))
                        .font_weight(FontWeight::BOLD)
                        .color(foreground),
                )
                .into_element()
        }))
        .into_element()
}

/// The − / + buttons' size: a thumb's width apart, as the map's round buttons.
const STEP_BUTTON: f32 = 40.0;

/// A setting's name, its value, and − / + buttons: `on_step` gets −1.0 or +1.0.
fn stepper_row(name: &'static str, value: String, on_step: impl Fn(f64) + Clone + 'static) -> Element {
    let button = |svg: Bytes, step: f64| {
        let on_step = on_step.clone();
        rect()
            .width(Size::px(STEP_BUTTON))
            .height(Size::px(STEP_BUTTON))
            .corner_radius(STEP_BUTTON / 2.0)
            .background(theme::surface_alt())
            .center()
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Select);
                on_step(step);
            })
            .child(icon(svg, theme::text(), 18.0))
            .into_element()
    };
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .cross_align(Alignment::Center)
        .spacing(8.0)
        .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .child(
                    label()
                        .text(name)
                        .font_size(text_size(14.0))
                        .color(theme::text()),
                )
                .child(
                    label()
                        .text(value)
                        .font_size(text_size(13.0))
                        .font_weight(FontWeight::BOLD)
                        .color(theme::text_muted()),
                ),
        )
        .child(button(lucide::minus(), -1.0))
        .child(button(lucide::plus(), 1.0))
        .into_element()
}
