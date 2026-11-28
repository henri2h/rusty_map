//! The settings page: about the app, and the credits for every data source it shows — the
//! attribution their licences ask for, in one place, beyond the map's own corner credit.
//! Drawn over the map inside `HomePage`, like the favorites page.

use crate::components::theme;
use bytes::Bytes;
use freya::{icons::lucide, prelude::*};

use crate::{
    components::{
        charging,
        theme::MapTheme,
        transit,
    },
    mobile::{Haptic, TOUCH, haptic, is_back, tap_padding, text_size, use_screen},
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
        let mut open = self.open;
        if !*open.read() {
            return rect().into_element();
        }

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
