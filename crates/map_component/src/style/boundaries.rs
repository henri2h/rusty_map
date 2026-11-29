//! Boundaries kept off the shore. In France the land boundaries of communes, départements and
//! régions run along the low-tide line, and OpenMapTiles marks those stretches (and the limits
//! out at sea) `maritime=1`. osm-bright leaves them out of its land boundary layers; dark-matter
//! doesn't, so at night thick grey dashes ran along every coast, round harbour walls and
//! breakwaters. Patched into the style JSON before it's parsed, like `style::ways`.

use serde_json::{Value, json};

/// The style JSON `json` with maritime stretches left out of every boundary layer whose filter
/// doesn't already decide on them. A style it can't read is returned as it was.
pub fn adapt(json: &str) -> String {
    let Ok(mut style) = serde_json::from_str::<Value>(json) else {
        return json.to_string();
    };
    let Some(layers) = style.get_mut("layers").and_then(Value::as_array_mut) else {
        return json.to_string();
    };
    for layer in layers {
        if layer.get("source-layer").and_then(Value::as_str) != Some("boundary") {
            continue;
        }
        let land_only = json!(["!=", "maritime", 1]);
        match layer.get_mut("filter") {
            // A layer that picks the maritime ones on purpose (osm-bright's `boundary-water`),
            // or leaves them out already, stays as it is.
            Some(filter) if filter.to_string().contains("\"maritime\"") => {}
            Some(filter) => {
                let original = filter.take();
                *filter = json!(["all", original, land_only]);
            }
            None => {
                if let Some(layer) = layer.as_object_mut() {
                    layer.insert("filter".to_string(), land_only);
                }
            }
        }
    }
    serde_json::to_string(&style).unwrap_or_else(|_| json.to_string())
}
