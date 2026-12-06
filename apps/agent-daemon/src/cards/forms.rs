//! Form admission against the stored Bot Card and its initial data model.

mod checks;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};
use serde::Serialize;
use serde_json::{Value, json};

use super::actions::resolve_text;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FieldContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    option_labels: BTreeMap<String, String>,
}

#[derive(Default)]
pub(super) struct Provenance {
    pub(super) entered: BTreeMap<String, Value>,
    pub(super) prefilled: BTreeMap<String, Value>,
    pub(super) fields: BTreeMap<String, FieldContext>,
}

fn field_id(component: &Value) -> Option<&str> {
    match component["component"].as_str()? {
        "TextField" | "CheckBox" | "ChoicePicker" | "Slider" | "DateTimeInput" => {
            component["id"].as_str()
        }
        _ => None,
    }
}

fn binding(component: &Value) -> Option<&str> {
    component["value"]["@path"].as_str()
}

fn initial_value<'a>(component: &'a Value, data: &'a Value) -> Option<&'a Value> {
    match binding(component) {
        Some(path) => data.pointer(path),
        None => component.get("value"),
    }
}

fn choice_options(component: &Value) -> impl Iterator<Item = &Value> {
    component["options"].as_array().into_iter().flatten()
}

fn parent_and_key(path: &str) -> Option<(&str, String)> {
    let (parent, key) = path.rsplit_once('/')?;
    Some((parent, key.replace("~1", "/").replace("~0", "~")))
}

pub(crate) fn validate_card(components: &[Value], data: &Value) -> Result<(), String> {
    let mut paths = BTreeSet::new();
    for component in components {
        let result = (|| {
            checks::validate_definitions(component)?;
            if field_id(component).is_none() {
                return Ok(());
            }
            if let Some(path) = binding(component) {
                let writable = parent_and_key(path).is_some_and(|(parent, _)| {
                    data.pointer(parent).is_some_and(Value::is_object)
                        || data.pointer(path).is_some()
                });
                if !writable {
                    return Err(
                        "The value binding needs a writable JSON Pointer into the data model.",
                    );
                }
                // A single form value must own each writable slot, including parent slots.
                if !paths.insert(path) {
                    return Err("Each field needs a distinct value binding.");
                }
            }
            if component["component"] == "ChoicePicker" {
                let mut offered = HashSet::new();
                if !choice_options(component).all(|option| offered.insert(&option["value"])) {
                    return Err("ChoicePicker option values must be unique.");
                }
            }
            validate_value(component, initial_value(component, data), data)
        })();
        result.map_err(|reason| format!("{}: {reason}", component["id"]))?;
    }
    for path in &paths {
        let mut parent = *path;
        while let Some((next, _)) = parent.rsplit_once('/') {
            if paths.contains(next) {
                return Err(format!(
                    "Form value bindings cannot overlap ('{next}' and '{path}')."
                ));
            }
            parent = next;
        }
    }
    Ok(())
}

pub(super) fn submit(
    components: &[Value],
    button: &Value,
    data: &Value,
    submitted: &BTreeMap<String, Value>,
) -> Result<Provenance, String> {
    let fields: BTreeMap<_, _> = components
        .iter()
        .filter_map(|component| Some((field_id(component)?, component)))
        .collect();
    if submitted.keys().any(|id| !fields.contains_key(id.as_str())) {
        return Err("The response contains an unknown Bot Card field.".into());
    }
    let mut provenance = Provenance::default();
    let mut filled = data.clone();
    for (&id, &component) in &fields {
        let initial = initial_value(component, data);
        let edit = submitted.get(id);
        validate_value(component, edit.or(initial), data)
            .map_err(|reason| format!("{id}: {reason}"))?;
        if let Some(value) = edit
            && let Some(path) = binding(component)
        {
            if let Some(slot) = filled.pointer_mut(path) {
                *slot = value.clone();
            } else if let Some((parent, key)) = parent_and_key(path)
                && let Some(object) = filled.pointer_mut(parent).and_then(Value::as_object_mut)
            {
                object.insert(key, value.clone());
            } else {
                return Err(format!("{id}: The value binding could not be updated."));
            }
        }
        record_provenance(&mut provenance, id, component, initial, edit, data);
    }
    for component in fields.into_values().chain(std::iter::once(button)) {
        checks::validate_response(component, &filled)?;
    }
    Ok(provenance)
}

fn record_provenance(
    provenance: &mut Provenance,
    id: &str,
    component: &Value,
    initial: Option<&Value>,
    edit: Option<&Value>,
    data: &Value,
) {
    let mut option_labels = BTreeMap::new();
    if component["component"] == "ChoicePicker" {
        let before = initial
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let after = edit
            .or(initial)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let (kept, removed): (Vec<_>, Vec<_>) =
            before.iter().partition(|option| after.contains(option));
        let added: Vec<_> = after
            .iter()
            .filter(|option| !before.contains(option))
            .collect();
        if !kept.is_empty() {
            provenance.prefilled.insert(id.to_owned(), json!(kept));
        }
        if !added.is_empty() || !removed.is_empty() || (initial.is_none() && edit.is_some()) {
            provenance
                .entered
                .insert(id.to_owned(), json!({"added": added, "removed": removed}));
        }
        for option in choice_options(component)
            .filter(|option| before.contains(&option["value"]) || after.contains(&option["value"]))
        {
            if let Some(value) = option["value"].as_str() {
                let label = resolve_text(&option["label"], data).unwrap_or(value);
                option_labels.insert(value.to_owned(), label.to_owned());
            }
        }
    } else if let Some(value) = edit.filter(|value| {
        Some(*value) != initial
            && !(value.is_number() && value.as_f64() == initial.and_then(Value::as_f64))
    }) {
        let entered = if component["component"] == "TextField" {
            json!({"text": value})
        } else {
            json!({"value": value})
        };
        provenance.entered.insert(id.to_owned(), entered);
    } else if let Some(value) = initial {
        provenance.prefilled.insert(id.to_owned(), value.clone());
    }
    provenance.fields.insert(
        id.to_owned(),
        FieldContext {
            label: resolve_text(&component["label"], data).map(str::to_owned),
            path: binding(component).map(str::to_owned),
            option_labels,
        },
    );
}

fn validate_value(
    component: &Value,
    value: Option<&Value>,
    data: &Value,
) -> Result<(), &'static str> {
    match component["component"].as_str() {
        Some("TextField") => {
            if let Some(value) = value {
                let text = value.as_str().ok_or("TextField needs a string value.")?;
                if component["variant"] == "number"
                    && !text.is_empty()
                    && checks::number(value).is_none()
                {
                    return Err("Enter a number.");
                }
            }
        }
        Some("CheckBox") if value.is_some_and(|value| !value.is_boolean()) => {
            return Err("CheckBox needs a boolean value.");
        }
        Some("ChoicePicker") => {
            if let Some(value) = value {
                let values = value
                    .as_array()
                    .ok_or("ChoicePicker needs a list of options.")?;
                let offered: HashSet<_> = choice_options(component)
                    .map(|option| &option["value"])
                    .collect();
                let mut seen = HashSet::new();
                if !values
                    .iter()
                    .all(|item| offered.contains(item) && seen.insert(item))
                {
                    return Err("Choose distinct options offered by this ChoicePicker.");
                }
                if component["variant"] != "multipleSelection" && values.len() > 1 {
                    return Err("Choose at most one option.");
                }
            }
        }
        Some("Slider") => validate_slider(component, value)?,
        Some("DateTimeInput") => validate_date(component, value, data)?,
        _ => {}
    }
    Ok(())
}

fn validate_slider(component: &Value, value: Option<&Value>) -> Result<(), &'static str> {
    let min = component["min"].as_f64().unwrap_or(0.0);
    let max = component["max"].as_f64().ok_or("Slider needs a maximum.")?;
    let span = max - min;
    if span <= 0.0 || !span.is_finite() {
        return Err("Slider maximum must exceed its minimum over a finite range.");
    }
    if let Some(value) = value {
        let number = value.as_f64().ok_or("Slider needs a number.")?;
        if !(min..=max).contains(&number) {
            return Err("Slider value is outside its range.");
        }
        if let Some(steps) = component["steps"].as_f64() {
            let position = (number - min) / span * steps;
            if (position - position.round()).abs() > 1e-9 {
                return Err("Choose a value on a Slider step.");
            }
        }
    }
    Ok(())
}

fn validate_date(
    component: &Value,
    value: Option<&Value>,
    data: &Value,
) -> Result<(), &'static str> {
    let date = component["enableDate"] == true;
    let time = component["enableTime"] == true;
    let midnight = NaiveTime::default();
    let parse = |text: &str| match (date, time) {
        (true, true) => DateTime::parse_from_rfc3339(text)
            .map(|value| value.naive_local())
            .ok()
            .or_else(|| {
                NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
                    .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M"))
                    .ok()
            }),
        (false, true) => NaiveTime::parse_from_str(text, "%H:%M:%S%.f")
            .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M"))
            .ok()
            .map(|time| NaiveDate::default().and_time(time)),
        (_, false) => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .filter(|date| date.format("%Y-%m-%d").to_string() == text)
            .map(|date| date.and_time(midnight)),
    };
    let bound = |name| {
        component
            .get(name)
            .map(|value| {
                resolve_text(value, data)
                    .and_then(parse)
                    .ok_or("DateTimeInput bounds must be ISO values matching the enabled controls.")
            })
            .transpose()
    };
    let min = bound("min")?;
    let max = bound("max")?;
    if min.zip(max).is_some_and(|(min, max)| min > max) {
        return Err("DateTimeInput maximum precedes its minimum.");
    }
    if let Some(value) = value {
        let text = value.as_str().ok_or("DateTimeInput needs an ISO string.")?;
        if !text.is_empty() {
            let value =
                parse(text).ok_or("Enter an ISO date or time matching the enabled controls.")?;
            if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
                return Err("DateTimeInput value is outside its range.");
            }
        }
    }
    Ok(())
}
