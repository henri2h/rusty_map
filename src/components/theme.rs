//! The map's theme: the day style, the dark night one, or whichever the hour calls for — a
//! setting (see the settings page), remembered between sessions — and the UI's colours, which
//! follow it (see [`use_theme`] and the palette functions).

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use freya::prelude::*;
use map_component::{
    MapController,
    util::{tiles::background_delay, viewport::center_to_lonlat},
};
use serde::{Deserialize, Serialize};

use crate::{components::navigation::sun, location};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MapTheme {
    /// Dark once the sun is down where the device (else the map) is, light again at dawn.
    #[default]
    Auto,
    Day,
    Night,
}

impl MapTheme {
    pub const ALL: [MapTheme; 3] = [MapTheme::Auto, MapTheme::Day, MapTheme::Night];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Day => "Day",
            Self::Night => "Night",
        }
    }

    const FILE: &str = "map_theme.json";

    fn path() -> Option<std::path::PathBuf> {
        dirs::data_dir().map(|dir| dir.join("rusty_map").join(Self::FILE))
    }

    /// As last saved; [`MapTheme::Auto`] when never saved or unreadable.
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(&self)
            && let Err(err) = std::fs::write(&path, text)
        {
            log::warn!("[theme] couldn't save: {err}");
        }
    }
}

/// Auto checks the sun this often.
const AUTO_EVERY: Duration = Duration::from_secs(60);

/// Whether the UI is dark: mirrors the map's night mode (see [`use_map_theme`]), for the
/// palette functions below — plain functions, so any helper can call them.
static NIGHT: AtomicBool = AtomicBool::new(false);

/// The UI is dark, re-rendering the caller when that changes: call it at the top of every
/// component that draws with the palette (helpers called from its render then see the change).
#[derive(Clone, Copy, PartialEq)]
struct Dark(State<bool>);

pub fn use_theme() -> bool {
    match try_consume_context::<Dark>() {
        Some(Dark(dark)) => *dark.read(),
        None => NIGHT.load(Ordering::Relaxed),
    }
}

fn pick(day: Color, night: Color) -> Color {
    if NIGHT.load(Ordering::Relaxed) { night } else { day }
}

/// Sheets, cards, floating controls.
pub fn surface() -> Color {
    pick(Color::WHITE, Color::from_rgb(32, 33, 36))
}
/// Floating controls over the map: a touch see-through.
pub fn chip() -> Color {
    pick(Color::from_argb(245, 255, 255, 255), Color::from_argb(245, 41, 42, 46))
}
/// Raised spots on a surface: chips, inactive tabs, round buttons.
pub fn surface_alt() -> Color {
    pick(Color::from_rgb(244, 246, 248), Color::from_rgb(48, 49, 52))
}
/// A full page's background, behind its cards.
pub fn page() -> Color {
    pick(Color::from_rgb(246, 247, 249), Color::from_rgb(24, 25, 27))
}
pub fn text() -> Color {
    pick(Color::from_rgb(32, 33, 36), Color::from_rgb(232, 234, 237))
}
pub fn text_muted() -> Color {
    pick(Color::from_rgb(95, 99, 104), Color::from_rgb(170, 174, 180))
}
pub fn text_faint() -> Color {
    pick(Color::from_rgb(140, 144, 150), Color::from_rgb(128, 134, 139))
}
pub fn divider() -> Color {
    pick(Color::from_rgb(232, 234, 237), Color::from_rgb(60, 64, 67))
}
/// Links and highlights: a lighter blue on dark, to stay readable.
pub fn accent() -> Color {
    pick(Color::from_rgb(26, 115, 232), Color::from_rgb(138, 180, 248))
}
/// Behind a place's kind icon (dark glyphs): a tint by day, a mid grey by night, where a dark
/// tint would swallow the glyph.
pub fn icon_disc() -> Color {
    pick(Color::from_rgb(232, 240, 254), Color::from_rgb(154, 160, 166))
}

/// Behind an accented icon or chosen item.
pub fn accent_tint() -> Color {
    pick(Color::from_rgb(232, 240, 254), Color::from_rgb(40, 53, 74))
}

/// The theme setting, provided to the page (the settings page changes it), applied to `map`
/// and the UI: at once when it changes, and every minute on Auto, as the sun goes down or
/// comes up.
pub fn use_map_theme(map: &MapController) -> State<MapTheme> {
    let theme = use_state(MapTheme::load);
    use_provide_context(move || theme);
    let mut dark = use_state(|| false);
    use_provide_context(move || Dark(dark));
    // freya's own components (inputs, buttons, scroll bars) follow through its theme.
    let mut widgets = use_init_theme(light_theme);
    // The UI follows the map's night mode, whoever set it.
    use_side_effect({
        let night = map.night;
        move || {
            let night = *night.read();
            NIGHT.store(night, Ordering::Relaxed);
            if *dark.peek() != night {
                widgets.set(if night { dark_theme() } else { light_theme() });
                dark.set(night);
            }
        }
    });
    let apply = {
        let mut map = map.clone();
        move |theme: MapTheme| {
            let night = match theme {
                MapTheme::Day => false,
                MapTheme::Night => true,
                MapTheme::Auto => {
                    let (lat, lon) = location::current_fix().map_or_else(
                        || {
                            let (lon, lat) = center_to_lonlat(*map.center.peek());
                            (lat, lon)
                        },
                        |fix| (fix.lat, fix.lon),
                    );
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |elapsed| elapsed.as_secs_f64());
                    sun::is_night(lat, lon, now)
                }
            };
            map.set_night(night);
        }
    };
    use_side_effect({
        let mut apply = apply.clone();
        move || apply(*theme.read())
    });
    use_hook(move || {
        let mut apply = apply;
        spawn(async move {
            loop {
                background_delay(AUTO_EVERY).await;
                if *theme.peek() == MapTheme::Auto {
                    apply(MapTheme::Auto);
                }
            }
        });
    });
    theme
}
