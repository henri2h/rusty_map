//! How ways are told apart on the map, beyond what the OpenMapTiles styles do: osm-bright and
//! dark-matter draw a forest or farm track (`class=track`) and a private drive (`access=no`)
//! exactly like a village street, white and cased — a car (or a rider on a road bike) would
//! take them for roads. Patched into the style JSON before it's parsed:
//!
//! - tracks come out of the road layers and are drawn as OpenStreetMap's own map draws them:
//!   brown dashes (faded when private);
//! - private minor and service roads come out of them too: a thin grey dashed line;
//! - cycleways, otherwise the same beige dots as footpaths, are drawn blue;
//! - with rusty_map's own tiles, roads closed to motor vehicles by tags OpenMapTiles drops
//!   (`road_access`: `access=private`, `motor_vehicle=no`… see `tools/tiles`) get grey dashes
//!   along them, or brown ones when only farm or forestry vehicles may use them.
//!
//! The road layers are found by their filters (`["in", "class", …]` lists naming `track`,
//! `service` or `minor`), not their ids, so the patch fits both styles.

use serde_json::{Value, json};

/// The style JSON `json` with tracks, private roads and cycleways told apart; `night` picks
/// colours for a dark map. A style it can't read is returned as it was.
pub fn adapt(json: &str, night: bool) -> String {
    let Ok(mut style) = serde_json::from_str::<Value>(json) else {
        return json.to_string();
    };
    let Some(layers) = style.get_mut("layers").and_then(Value::as_array_mut) else {
        return json.to_string();
    };

    // The plain road layer tracks were drawn by: the new layers go just above it.
    let mut anchor = None;
    let mut source = None;
    for (index, layer) in layers.iter_mut().enumerate() {
        if layer.get("source-layer").and_then(Value::as_str) != Some("transportation")
            || layer.get("type").and_then(Value::as_str) != Some("line")
        {
            continue;
        }
        let id = layer.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let Some(filter) = layer.get_mut("filter") else {
            continue;
        };
        let classes = class_list(filter);
        let had_track = classes.contains(&"track".to_string());
        let minor_roads = classes.iter().any(|class| class == "minor" || class == "service");
        if had_track {
            remove_class(filter, "track");
        }
        if minor_roads {
            let original = filter.take();
            *filter = json!(["all", original, ["!=", "access", "no"]]);
        }
        if had_track && !["casing", "bridge", "tunnel"].iter().any(|word| id.contains(word)) {
            anchor = Some(index);
            source = layer.get("source").cloned();
        }
    }
    let (Some(anchor), Some(source)) = (anchor, source) else {
        return serde_json::to_string(&style).unwrap_or_else(|_| json.to_string());
    };

    let colors = if night { NIGHT } else { DAY };
    let line = |id: &str, filter: Value, color: &str, opacity: f64, width: Value, dashes: Value| {
        json!({
            "id": id,
            "type": "line",
            "source": source,
            "source-layer": "transportation",
            "minzoom": 12,
            "filter": filter,
            "layout": { "line-cap": "butt", "line-join": "round" },
            "paint": {
                "line-color": color,
                "line-opacity": opacity,
                "line-width": width,
                "line-dasharray": dashes,
            },
        })
    };
    let track_width = json!({ "base": 1.2, "stops": [[12, 0.8], [14, 1.4], [16, 2.2], [20, 5]] });
    let added = [
        line(
            "rusty-track",
            json!(["all", ["==", "$type", "LineString"], ["==", "class", "track"], ["!=", "access", "no"]]),
            colors.track,
            0.95,
            track_width.clone(),
            json!([3, 1.5]),
        ),
        line(
            "rusty-track-private",
            json!(["all", ["==", "$type", "LineString"], ["==", "class", "track"], ["==", "access", "no"]]),
            colors.track,
            0.45,
            track_width,
            json!([3, 1.5]),
        ),
        line(
            "rusty-private-road",
            json!([
                "all",
                ["==", "$type", "LineString"],
                ["in", "class", "minor", "service"],
                ["==", "access", "no"]
            ]),
            colors.private,
            0.9,
            json!({ "base": 1.2, "stops": [[14, 1], [16, 1.6], [20, 4]] }),
            json!([2, 2]),
        ),
        json!({
            "id": "rusty-road-access",
            "type": "line",
            "source": source,
            "source-layer": "road_access",
            "minzoom": 13,
            "filter": ["!in", "motor", "agricultural", "forestry"],
            "layout": { "line-cap": "butt", "line-join": "round" },
            "paint": {
                "line-color": colors.private,
                "line-width": { "base": 1.2, "stops": [[13, 0.8], [16, 1.6], [20, 4]] },
                "line-dasharray": [2, 2],
            },
        }),
        json!({
            "id": "rusty-road-access-farm",
            "type": "line",
            "source": source,
            "source-layer": "road_access",
            "minzoom": 13,
            "filter": ["in", "motor", "agricultural", "forestry"],
            "layout": { "line-cap": "butt", "line-join": "round" },
            "paint": {
                "line-color": colors.track,
                "line-width": { "base": 1.2, "stops": [[13, 0.8], [16, 1.6], [20, 4]] },
                "line-dasharray": [3, 1.5],
            },
        }),
        line(
            "rusty-cycleway",
            json!([
                "all",
                ["==", "$type", "LineString"],
                ["==", "class", "path"],
                ["==", "subclass", "cycleway"]
            ]),
            colors.cycleway,
            0.9,
            json!({ "base": 1.2, "stops": [[13, 1], [16, 2], [20, 5]] }),
            json!([2, 1]),
        ),
    ];
    for (offset, layer) in added.into_iter().enumerate() {
        layers.insert(anchor + 1 + offset, layer);
    }
    serde_json::to_string(&style).unwrap_or_else(|_| json.to_string())
}

struct Colors {
    track: &'static str,
    private: &'static str,
    cycleway: &'static str,
}

/// OpenStreetMap's own track brown, a grey a shade under the minor roads' casing, and a
/// cycleway blue.
const DAY: Colors = Colors {
    track: "#9c6a35",
    private: "#b8b2aa",
    cycleway: "#2f6fd6",
};

/// The same, dimmed for dark-matter's near-black streets.
const NIGHT: Colors = Colors {
    track: "#7a5a38",
    private: "#3a3a3a",
    cycleway: "#3c6fb8",
};

/// The classes an `["in", "class", …]` list anywhere in `filter` names.
fn class_list(filter: &Value) -> Vec<String> {
    let Some(items) = filter.as_array() else {
        return Vec::new();
    };
    if items.first().and_then(Value::as_str) == Some("in")
        && items.get(1).and_then(Value::as_str) == Some("class")
    {
        return items[2..].iter().filter_map(Value::as_str).map(str::to_string).collect();
    }
    items.iter().flat_map(class_list).collect()
}

/// `filter` with `class` taken out of its `["in", "class", …]` lists.
fn remove_class(filter: &mut Value, class: &str) {
    let Some(items) = filter.as_array_mut() else {
        return;
    };
    if items.first().and_then(Value::as_str) == Some("in")
        && items.get(1).and_then(Value::as_str) == Some("class")
    {
        // Past the operator and the key, the classes.
        let mut position = 0;
        items.retain(|item| {
            position += 1;
            position <= 2 || item.as_str() != Some(class)
        });
        return;
    }
    for item in items {
        remove_class(item, class);
    }
}
