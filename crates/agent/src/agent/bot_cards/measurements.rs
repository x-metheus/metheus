use metheus_daemon_core::cards::graph::DataScope;
use serde_json::{Map, Value};

// The catalog validates property types. Only the final data scope can tell us
// whether a binding (including an item-relative one) contains a measurement.
pub(super) fn validate(
    component: &str,
    properties: &Map<String, Value>,
    data: Option<DataScope<'_>>,
) -> Result<(), String> {
    // Rig's schema validator ignores `pattern`. Enforce the catalog's nonblank text here too.
    if matches!(component, "Chart" | "Progress") {
        for key in ["label", "unit", "period"] {
            if properties
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().is_empty())
            {
                return Err(format!("'{key}' must not be blank."));
            }
        }
    }
    match component {
        "Chart" => {
            let Some(data) = data else { return Ok(()) };
            let path = properties["points"]["@path"]
                .as_str()
                .expect("validated Chart binding");
            let Some(points) = data
                .pointer(path)
                .and_then(Value::as_array)
                .filter(|points| (1..=100).contains(&points.len()))
            else {
                return Err("Bind 'points' to an array of 1–100 observations.".into());
            };
            for (index, point) in points.iter().enumerate() {
                if point["label"]
                    .as_str()
                    .is_none_or(|label| label.trim().is_empty())
                    || !point
                        .get("value")
                        .is_some_and(|value| value.is_number() || value.is_null())
                {
                    return Err(format!(
                        "points[{index}] needs a nonblank label and a number or null for value."
                    ));
                }
            }
        }
        "Progress" => {
            let min = properties["min"].as_f64().expect("validated Progress min");
            let max = properties["max"].as_f64().expect("validated Progress max");
            if min >= max || !(max - min).is_finite() {
                return Err("Use a finite range with min less than max.".into());
            }
            let value = &properties["value"];
            let reading = match value["@path"].as_str() {
                Some(path) => data.and_then(|scope| scope.pointer(path)),
                None => Some(value),
            };
            if let Some(reading) = reading.filter(|reading| !reading.is_null())
                && !reading.as_f64().is_some_and(|n| (min..=max).contains(&n))
            {
                return Err("Use a numeric value within the inclusive min and max range.".into());
            }
        }
        _ => {}
    }
    Ok(())
}
