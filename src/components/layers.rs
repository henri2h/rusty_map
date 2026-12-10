//! The map's optional layers (public transport, EV chargers) behind one "Layers" control: it
//! opens a modal picking what the map shows — Normal (no overlay) or one of the layers, one tile
//! each, the shown one highlighted. A bottom sheet in the compact (phone) layout, a card under
//! the control otherwise.

use crate::components::theme;
use bytes::Bytes;
use freya::{icons::lucide, prelude::*};
use torin::{content::Content, position::Position};

use map_component::{MapController, util::sprites::PoiGroup};

use crate::mobile::{Haptic, Screen, haptic, is_back, use_screen};

const ACCENT: Color = Color::from_rgb(26, 115, 232);

/// One layer the map can show over the normal map.
#[derive(Clone, PartialEq)]
pub struct MapLayer {
    pub name: &'static str,
    pub icon: Bytes,
    /// Tile colour while the layer is on.
    pub color: Color,
    pub enabled: State<bool>,
}

/// The control opening [`LayersModal`]. `top`: its offset below [`Screen::controls_top`].
/// Two siblings rather than one component wrapping both: a wrapping element would sit in the
/// page's flow, under the full-height map, taking the absolutely positioned control off-screen.
#[derive(PartialEq)]
pub struct LayersButton {
    pub layers: Vec<MapLayer>,
    pub open: State<bool>,
    pub top: f32,
}

/// The layer tiles, while [`LayersButton`]'s `open` is set.
#[derive(PartialEq)]
pub struct LayersModal {
    pub layers: Vec<MapLayer>,
    pub open: State<bool>,
    /// Same as [`LayersButton::top`], to place the card under it.
    pub top: f32,
    /// The map whose places the "Places" chips filter.
    pub map: MapController,
}

impl Component for LayersModal {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        // Hooks before the early return: their count must not change between renders.
        let screen = use_screen();
        let pull = use_sheet_pull();
        let open = *self.open.read();
        // The sheet stays mounted to play its close animation.
        if !open && !screen.compact {
            return rect().into_element();
        }
        layers_modal(
            &self.layers,
            self.open,
            screen,
            self.top + screen.controls_top(),
            pull,
            self.map.clone(),
        )
    }
}

impl Component for LayersButton {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let top = self.top + screen.controls_top();
        let mut open = self.open;
        let any_on = self.layers.iter().any(|layer| *layer.enabled.read());
        let foreground = if any_on {
            ACCENT
        } else {
            theme::text_muted()
        };

        rect()
            .position(Position::new_absolute().top(top).right(12.))
            .layer(Layer::Overlay)
            .width(Size::px(crate::pages::homepage::MAP_BUTTON))
            .height(Size::px(crate::pages::homepage::MAP_BUTTON))
            .corner_radius(crate::pages::homepage::MAP_BUTTON / 2.0)
            .center()
            .background(theme::chip())
            .shadow((
                0.0f32,
                1.0f32,
                4.0f32,
                0.0f32,
                Color::from_argb(60, 0, 0, 0),
            ))
            .cursor(CursorIcon::Pointer)
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(6.0)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                open.toggle();
            })
            .a11y_alt("Layers")
            .child(
                SvgViewer::new(lucide::layers())
                    .width(Size::px(crate::pages::homepage::MAP_ICON))
                    .height(Size::px(crate::pages::homepage::MAP_ICON))
                    .color(foreground),
            )
    }
}

fn layers_modal(
    layers: &[MapLayer],
    mut open: State<bool>,
    screen: Screen,
    top: f32,
    pull: SheetPull,
    map: MapController,
) -> Element {
    // Picking one tile switches every layer to match: on for its own, off for the rest.
    let show_only = |shown: Option<usize>| {
        let layers = layers.to_vec();
        move || {
            for (index, layer) in layers.iter().enumerate() {
                let mut enabled = layer.enabled;
                if *enabled.peek() != (Some(index) == shown) {
                    enabled.set(Some(index) == shown);
                }
            }
        }
    };
    let normal = layers.iter().all(|layer| !*layer.enabled.read());
    // The sheet's width shared out (five tiles of 80 don't fit a phone), else fixed tiles.
    let tile_width = if screen.compact { Size::flex(1.0) } else { Size::px(80.) };
    let tiles = rect()
        .horizontal()
        .spacing(if screen.compact { 6.0 } else { 12.0 })
        .maybe(screen.compact, |tiles| tiles.width(Size::fill()).content(Content::flex()))
        .child(layer_tile(
            "Normal",
            tile_width.clone(),
            lucide::map(),
            ACCENT,
            normal,
            show_only(None),
        ))
        .children(layers.iter().enumerate().map(|(index, layer)| {
            layer_tile(
                layer.name,
                tile_width.clone(),
                layer.icon.clone(),
                layer.color,
                *layer.enabled.read(),
                show_only(Some(index)),
            )
        }));

    let header = label()
        .text("Map layers")
        .font_size(16.0)
        .font_weight(FontWeight::BOLD)
        .color(theme::text())
        .margin((0.0f32, 0.0f32, 12.0f32, 0.0f32));

    let places = places_chips(map);

    // Compact: a bottom sheet, pulled down anywhere to close (so do its grab bar, a press
    // outside and back).
    if screen.compact {
        let shown = *open.read();
        return BottomSheet::new()
            .on_close_request(move |_| {
                haptic(Haptic::Press);
                open.set(false);
            })
            .pull(pull)
            .layer(Layer::OverlayLevel(4))
            .bottom_inset(screen.insets.bottom)
            .padding((0.0, 20.0, 20.0, 20.0))
            .background(theme::surface())
            .color(theme::text())
            .handle_color(theme::divider())
            .backdrop(Color::from_argb(70, 0, 0, 0))
            .shadow(Color::from_argb(70, 0, 0, 0))
            .maybe(shown, |sheet| sheet.child(header).child(tiles).child(places))
            .into_element();
    }

    // Over the whole window: a press outside the card closes it, and the map under it can't be
    // panned meanwhile.
    rect()
        .position(Position::new_absolute().top(0.).left(0.))
        .width(Size::window_percent(100.))
        .height(Size::window_percent(100.))
        .layer(Layer::OverlayLevel(4))
        .on_press(move |_: Event<PressEventData>| open.set(false))
        .on_global_key_down(move |e: Event<KeyboardEventData>| {
            if is_back(&e.key) {
                open.set(false);
            }
        })
        .child(
            rect()
                .position(Position::new_absolute().top(top + 40.).right(12.))
                .padding(16.0f32)
                .corner_radius(12.0f32)
                .background(theme::surface())
                .shadow((
                    0.0f32,
                    2.0f32,
                    12.0f32,
                    0.0f32,
                    Color::from_argb(70, 0, 0, 0),
                ))
                .vertical()
                // A press inside the card must not reach the scrim, which closes the modal.
                .on_press(|e: Event<PressEventData>| e.stop_propagation())
                .child(header)
                .child(tiles)
                .child(places),
        )
        .into_element()
}

/// Where the chosen kind of place is remembered between launches.
fn poi_group_path() -> Option<std::path::PathBuf> {
    dirs::data_dir().map(|dir| dir.join("rusty_map").join("map_poi_group.json"))
}

/// The kind of place last chosen in the layers sheet; `None` (all of them) when never saved.
/// Stored by its name, so reordering [`PoiGroup`] never changes what a saved choice means.
pub fn load_poi_group() -> Option<PoiGroup> {
    let text = std::fs::read_to_string(poi_group_path()?).ok()?;
    let name: String = serde_json::from_str(&text).ok()?;
    PoiGroup::ALL.into_iter().find(|group| group.label() == name)
}

fn save_poi_group(group: Option<PoiGroup>) {
    let Some(path) = poi_group_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let name = group.map_or("All", PoiGroup::label);
    if let Ok(text) = serde_json::to_string(name)
        && let Err(err) = std::fs::write(&path, text)
    {
        log::warn!("[layers] couldn't save the places choice: {err}");
    }
}

/// The "Places" row: chips picking which kind of place's icons the map shows (see
/// `MapController::poi_group`), each with its pin colour as a dot.
fn places_chips(map: MapController) -> Element {
    let dark = *map.night.read();
    let chosen = *map.poi_group.read();
    let chip = |name: &'static str, dot: Option<Color>, group: Option<PoiGroup>| {
        let selected = chosen == group;
        let mut map = map.clone();
        rect()
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(6.0)
            .padding((6.0f32, 12.0f32))
            .corner_radius(16.0f32)
            .background(if selected {
                theme::accent_tint()
            } else {
                theme::surface_alt()
            })
            .border(
                Border::new()
                    .fill(if selected { ACCENT } else { theme::divider() })
                    .width(1.5)
                    .alignment(BorderAlignment::Inner),
            )
            .cursor(CursorIcon::Pointer)
            .on_press(move |e: Event<PressEventData>| {
                e.stop_propagation();
                haptic(Haptic::Toggle);
                map.set_poi_group(group);
                save_poi_group(group);
            })
            .maybe_child(dot.map(|color| {
                rect()
                    .width(Size::px(10.))
                    .height(Size::px(10.))
                    .corner_radius(5.0f32)
                    .background(color)
            }))
            .child(
                label()
                    .text(name)
                    .font_size(13.0)
                    .color(if selected { theme::text() } else { theme::text_muted() }),
            )
    };
    let dot = |group: PoiGroup| {
        let color = group.color(dark);
        Color::from_rgb(color.r(), color.g(), color.b())
    };
    rect()
        .vertical()
        .spacing(8.0)
        .margin((16.0f32, 0.0f32, 0.0f32, 0.0f32))
        .child(
            label()
                .text("Places")
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .color(theme::text()),
        )
        // Two rows of four rather than a wrapping row: torin measures a wrapped child in what is
        // left of its row, so the chip at the end of the first row ("Transport" on the phone) was
        // squeezed to a column of letters instead of moving to the next row.
        .children(
            std::iter::once(chip("All", None, None))
                .chain(
                    PoiGroup::ALL
                        .into_iter()
                        .map(|group| chip(group.label(), Some(dot(group)), Some(group))),
                )
                .collect::<Vec<_>>()
                .chunks(4)
                .map(|row| {
                    rect()
                        .horizontal()
                        .width(Size::fill())
                        .spacing(8.0)
                        .children(row.iter().cloned().map(|chip| chip.into_element()))
                        .into_element()
                })
                .collect::<Vec<_>>(),
        )
        .into_element()
}

/// A square tile per choice: its icon, coloured and outlined while `selected`.
fn layer_tile(
    name: &'static str,
    width: Size,
    icon: Bytes,
    color: Color,
    selected: bool,
    mut on_select: impl FnMut() + 'static,
) -> Element {
    let (background, foreground) = if selected {
        (color, Color::WHITE)
    } else {
        (theme::surface_alt(), theme::text_muted())
    };

    rect()
        .vertical()
        .cross_align(Alignment::Center)
        .spacing(6.0)
        .width(width)
        .cursor(CursorIcon::Pointer)
        .on_press(move |e: Event<PressEventData>| {
            e.stop_propagation();
            haptic(Haptic::Toggle);
            on_select();
        })
        .child(
            rect()
                .width(Size::px(64.))
                .height(Size::px(64.))
                .center()
                .corner_radius(14.0f32)
                .background(background)
                .border(
                    Border::new()
                        .fill(if selected { color } else { theme::divider() })
                        .width(2.0)
                        .alignment(BorderAlignment::Inner),
                )
                .child(
                    SvgViewer::new(icon)
                        .width(Size::px(26.))
                        .height(Size::px(26.))
                        .color(foreground),
                ),
        )
        .child(
            label()
                .text(name)
                // Full tile width: centred within an auto-sized label, the text was laid out
                // against the tile's width and drawn shifted right of the icon.
                .width(Size::fill())
                .font_size(12.0)
                .text_align(TextAlign::Center)
                .color(if selected { theme::text() } else { theme::text_muted() }),
        )
        .into_element()
}

/// While the cycling layer is on: what its colours mean (see `style::bike`), top-left under the
/// search field, clear of the map controls on the right.
#[derive(PartialEq)]
pub struct BikeLegend {
    pub enabled: State<bool>,
}

impl Component for BikeLegend {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        if !*self.enabled.read() {
            return rect().into_element();
        }
        use map_component::style::bike::{EASY, GRAVEL, ROUGH, ROUTE};
        let row = |color: freya::engine::prelude::Color, dashed: bool, text: &'static str| {
            let color = Color::from_argb(color.a(), color.r(), color.g(), color.b());
            let dash = |width: f32| {
                rect()
                    .width(Size::px(width))
                    .height(Size::px(4.0))
                    .corner_radius(2.0f32)
                    .background(color)
            };
            rect()
                .horizontal()
                .cross_align(Alignment::Center)
                .spacing(6.0)
                .child(if dashed {
                    rect()
                        .horizontal()
                        .width(Size::px(14.0))
                        .spacing(2.0)
                        .child(dash(6.0))
                        .child(dash(6.0))
                } else {
                    dash(14.0)
                })
                .child(
                    label()
                        .text(text)
                        .font_size(crate::mobile::text_size(12.0))
                        .color(theme::text()),
                )
                .into_element()
        };
        rect()
            .position(Position::new_absolute().top(screen.controls_top() + 12.0).left(12.))
            .layer(Layer::Overlay)
            .vertical()
            .spacing(4.0)
            .padding((8.0f32, 10.0f32))
            .corner_radius(10.0f32)
            .background(theme::chip())
            .shadow((0.0f32, 1.0f32, 4.0f32, 0.0f32, Color::from_argb(60, 0, 0, 0)))
            .child(row(EASY, false, "Easy: cycleways, paved tracks"))
            .child(row(EASY, true, "Cycle lane on a road"))
            .child(row(GRAVEL, false, "Gravel: unpaved tracks"))
            .child(row(ROUGH, false, "Rough: rough tracks, trails"))
            .child(row(ROUTE, false, "Signed cycle route"))
            .into_element()
    }
}
