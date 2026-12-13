//! Form admission against the stored Bot Card and its initial data model.

mod checks;
mod scope;

pub(super) use checks::collect_bindings;
pub(super) use scope::validate_scopes;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use metheus_protocol::{Problem, bot_card::BotCardComponent};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use super::RenderError;
use super::actions::resolve_text;
use super::graph::{DataScope, Graph};
use super::response::ValidationError;
use super::{MAX_ANSWER, trimmed_answer};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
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

pub(super) fn field_id(component: &BotCardComponent) -> Option<&str> {
    match component.component.as_str() {
        "TextField" | "CheckBox" | "ChoicePicker" | "Slider" | "DateTimeInput" => {
            Some(component.id.as_str())
        }
        _ => None,
    }
}

fn binding(component: &BotCardComponent) -> Option<&str> {
    component.property("value")["@path"].as_str()
}

fn initial_value<'a>(component: &'a BotCardComponent, data: &'a Value) -> Option<&'a Value> {
    match binding(component) {
        Some(path) => data.pointer(path),
        None => component.properties.get("value"),
    }
}

fn choice_options(component: &BotCardComponent) -> impl Iterator<Item = &Value> {
    component
        .property("options")
        .as_array()
        .into_iter()
        .flatten()
}

fn parent_and_key(path: &str) -> Option<(&str, String)> {
    let (parent, key) = path.rsplit_once('/')?;
    Some((parent, key.replace("~1", "/").replace("~0", "~")))
}

pub fn validate_card(
    components: &[BotCardComponent],
    data: &Value,
    graph: &Graph<'_>,
) -> Result<(), String> {
    validate_for_rendering(components, data, graph).map_err(|error| error.message)
}

/// Validate before staging and retain the failing field's catalog name.
pub fn validate_for_rendering(
    components: &[BotCardComponent],
    data: &Value,
    graph: &Graph<'_>,
) -> Result<(), RenderError> {
    let mut paths = BTreeSet::new();
    let mut option_paths = BTreeSet::new();
    let mut has_fields = false;
    for component in components {
        let result = (|| -> Result<(), Cow<'static, str>> {
            checks::validate_definitions(component)?;
            let Some(id) = field_id(component) else {
                return Ok(());
            };
            let placement = graph.placement(id);
            let mut scopes = placement.scopes(data).peekable();
            has_fields |= scopes.peek().is_some();
            if let Some(path) = binding(component) {
                if graph.frozen_binding(path, placement) {
                    return Err(
                        "Input bindings cannot change a frozen List template collection or keyed Table. Use a literal value for repeated inputs.".into(),
                    );
                }
                let writable = parent_and_key(path).is_some_and(|(parent, _)| {
                    data.pointer(parent).is_some_and(Value::is_object)
                        || data.pointer(path).is_some()
                });
                if !writable {
                    return Err(
                        "The value binding needs a writable JSON Pointer into the data model."
                            .into(),
                    );
                }
                // A single form value must own each writable slot, including parent slots.
                if !paths.insert(path) {
                    return Err("Each field needs a distinct value binding.".into());
                }
            }
            if component.component == "ChoicePicker" {
                let mut offered = HashSet::new();
                if !choice_options(component).all(|option| offered.insert(&option["value"])) {
                    return Err("ChoicePicker option values must be unique.".into());
                }
            }
            for scope in scopes {
                // Option text defines the meaning recorded at submission. Relative
                // reads inside a template are already frozen to the original row.
                for option in choice_options(component) {
                    let mut reads = BTreeSet::new();
                    collect_bindings(&option["label"], scope, &mut reads)?;
                    option_paths.extend(
                        reads
                            .into_iter()
                            .filter(|path| scope.item.is_none() || path.starts_with('/')),
                    );
                }
                for label in component
                    .properties
                    .get("label")
                    .into_iter()
                    .chain(choice_options(component).map(|option| &option["label"]))
                {
                    field_label(label, scope).ok_or("Use a literal, binding, or formatString with text or scalar substitutions for a verifiable field or option label.")?;
                }
                validate_value(component, initial_value(component, data), scope)
                    .map_err(ValidationError::into_message)?;
            }
            Ok(())
        })();
        result.map_err(|reason| {
            RenderError::for_component(
                &component.component,
                format!("{:?}: {reason}", component.id.as_str()),
            )
        })?;
    }
    if option_paths.iter().any(|read| {
        paths
            .iter()
            .any(|write| super::graph::overlaps(read, write))
    }) {
        return Err(RenderError::for_component(
            "ChoicePicker",
            "Option labels cannot depend on writable form values.",
        ));
    }
    for path in &paths {
        let mut parent = *path;
        while let Some((next, _)) = parent.rsplit_once('/') {
            if paths.contains(next) {
                return Err(
                    format!("Form value bindings cannot overlap ('{next}' and '{path}').").into(),
                );
            }
            parent = next;
        }
    }
    if has_fields && !graph.is_interactive() {
        return Err(RenderError::for_component(
            "Button",
            "Add a response button to submit the form fields.",
        ));
    }
    Ok(())
}

pub(super) fn submit(
    components: &[BotCardComponent],
    button: &BotCardComponent,
    rule: &super::decisions::ResponseRule,
    scope: DataScope<'_>,
    graph: &Graph<'_>,
    submitted: &BTreeMap<String, Value>,
) -> Result<Provenance, ValidationError> {
    let fields = scope::fields(components, rule, graph, scope.root)
        .map_err(|reason| ValidationError::new(Problem::CardDefinitionInvalid, reason))?;
    if submitted.keys().any(|id| !fields.contains_key(id.as_str())) {
        return Err(ValidationError::new(
            Problem::CardFieldUnknown,
            "The response contains an unknown Bot Card field.",
        )
        .at("action.values"));
    }
    let mut provenance = Provenance::default();
    let mut filled = scope.root.clone();
    for (&id, &component) in &fields {
        let stored = initial_value(component, scope.root);
        let default = if stored.is_none() {
            match component.component.as_str() {
                "CheckBox" => Some(Value::Bool(false)),
                "Slider" => Some(
                    component
                        .properties
                        .get("min")
                        .cloned()
                        .unwrap_or_else(|| json!(0)),
                ),
                _ => None,
            }
        } else {
            None
        };
        let initial = stored.or(default.as_ref());
        let field = || format!("action.values.{id}");
        let edit = submitted
            .get(id)
            .map(|value| -> Result<_, ValidationError> {
                if component.component == "TextField"
                    && let Some(text) = value.as_str()
                {
                    let trimmed = trimmed_answer(Some(text))
                        .map_err(|reason| {
                            ValidationError::new(
                                Problem::CardTextTooLong { limit: MAX_ANSWER },
                                reason,
                            )
                            .at(field())
                        })?
                        .unwrap_or_default();
                    if trimmed != text {
                        return Ok(Cow::Owned(Value::String(trimmed.to_owned())));
                    }
                }
                Ok(Cow::Borrowed(value))
            })
            .transpose()?;
        let edit = edit.as_deref();
        validate_value(component, edit.or(initial), scope).map_err(|error| {
            if error.is_invalid_definition() {
                error
            } else {
                error.at(field())
            }
        })?;
        if let Some(value) = edit.or(default.as_ref())
            && let Some(path) = binding(component)
        {
            if let Some(slot) = filled.pointer_mut(path) {
                *slot = value.clone();
            } else if let Some((parent, key)) = parent_and_key(path)
                && let Some(object) = filled.pointer_mut(parent).and_then(Value::as_object_mut)
            {
                object.insert(key, value.clone());
            } else {
                return Err(ValidationError::new(
                    Problem::CardDefinitionInvalid,
                    format!("{id}: The value binding could not be updated."),
                ));
            }
        }
        record_provenance(&mut provenance, id, component, initial, edit, scope);
    }
    // A field may depend on another submitted value. Evaluate after all edits
    // are applied, and report the field that owns the check.
    let data = DataScope::new(&filled, scope.item);
    for (id, component) in &fields {
        if let Some((check, _)) = checks::failed_response_check(component, data) {
            return Err(ValidationError::new(
                Problem::CardCheckFailed,
                format!("Bot Card field {id} failed check {check}."),
            )
            .at(format!("action.values.{id}")));
        }
    }
    if let Some((check, path)) = checks::failed_response_check(button, data) {
        let field = path.and_then(|path| {
            fields.iter().find_map(|(&id, &component)| {
                let binding = binding(component)?;
                (path == binding
                    || path
                        .strip_prefix(binding)
                        .is_some_and(|suffix| suffix.starts_with('/')))
                .then(|| format!("action.values.{id}"))
            })
        });
        let id = button.id.as_str();
        return Err(ValidationError::new(
            Problem::CardCheckFailed,
            format!("Bot Card response button {id} failed check {check}."),
        )
        .at(field.unwrap_or_else(|| "action.values".to_owned())));
    }
    Ok(provenance)
}

// Decision evidence must be reproducible from the displayed revision alone.
// Renderer-only locale formatting and non-scalar substitutions are unverifiable.
pub(super) fn field_label(value: &Value, data: DataScope<'_>) -> Option<String> {
    if value["@call"] != "formatString" {
        return resolve_text(value, data).map(str::to_owned);
    }
    let template = resolve_text(&value["args"]["value"], data)?;
    let mut label = String::new();
    for part in super::interpolation::parse(template, 0).ok()? {
        let value = match part["@path"].as_str() {
            Some(path) => data.pointer(path)?,
            None => &part,
        };
        match value {
            Value::String(text) => label.push_str(text),
            Value::Bool(flag) => label.push_str(if *flag { "true" } else { "false" }),
            Value::Number(number) if number.as_i64()?.unsigned_abs() < (1 << 53) => {
                label.push_str(&number.to_string())
            }
            _ => return None,
        }
        if label.len() > 64 * 1024 {
            return None;
        }
    }
    Some(label)
}

fn record_provenance(
    provenance: &mut Provenance,
    id: &str,
    component: &BotCardComponent,
    initial: Option<&Value>,
    edit: Option<&Value>,
    data: DataScope<'_>,
) {
    // Preserve the displayed Bot default even when the user replaced or removed it.
    if let Some(value) = initial
        && value.as_str() != Some("")
        && !value.as_array().is_some_and(Vec::is_empty)
    {
        provenance.prefilled.insert(id.to_owned(), value.clone());
    }
    let mut option_labels = BTreeMap::new();
    if component.component == "ChoicePicker" {
        let before = initial
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let after = edit
            .or(initial)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let removed: Vec<_> = before
            .iter()
            .filter(|option| !after.contains(option))
            .collect();
        let added: Vec<_> = after
            .iter()
            .filter(|option| !before.contains(option))
            .collect();
        if !added.is_empty() || !removed.is_empty() {
            provenance
                .entered
                .insert(id.to_owned(), json!({"added": added, "removed": removed}));
        }
        for option in choice_options(component)
            .filter(|option| before.contains(&option["value"]) || after.contains(&option["value"]))
        {
            if let Some(value) = option["value"].as_str()
                && let Some(label) = field_label(&option["label"], data)
            {
                option_labels.insert(value.to_owned(), label);
            }
        }
    } else if component.component == "TextField" {
        let before = initial.and_then(Value::as_str).unwrap_or_default();
        if let Some(text) = edit.and_then(Value::as_str).filter(|text| *text != before) {
            // An edit of a nonempty Bot default can carry Bot-authored text into the answer.
            let entered = if before.is_empty() {
                json!({"text": text})
            } else {
                json!({"value": text})
            };
            provenance.entered.insert(id.to_owned(), entered);
        }
    } else if let Some(value) = edit.filter(|value| {
        Some(*value) != initial
            && !(value.is_number() && value.as_f64() == initial.and_then(Value::as_f64))
    }) {
        provenance
            .entered
            .insert(id.to_owned(), json!({"value": value}));
    }
    provenance.fields.insert(
        id.to_owned(),
        FieldContext {
            label: field_label(component.property("label"), data),
            path: binding(component).map(str::to_owned),
            option_labels,
        },
    );
}

fn validate_value(
    component: &BotCardComponent,
    value: Option<&Value>,
    data: DataScope<'_>,
) -> Result<(), ValidationError> {
    match component.component.as_str() {
        "TextField" => {
            if let Some(value) = value {
                let text = value.as_str().ok_or_else(|| {
                    ValidationError::new(
                        Problem::CardTextInvalid,
                        "TextField needs a string value.",
                    )
                })?;
                if component.property("variant") == "number"
                    && !text.trim().is_empty()
                    && checks::number(value).is_none()
                {
                    return Err(ValidationError::new(
                        Problem::CardNumberInvalid,
                        "Enter a number.",
                    ));
                }
            }
        }
        "CheckBox" if value.is_some_and(|value| !value.is_boolean()) => {
            return Err(ValidationError::new(
                Problem::CardCheckboxInvalid,
                "CheckBox needs a boolean value.",
            ));
        }
        "ChoicePicker" => {
            if let Some(value) = value {
                let values = value.as_array().ok_or_else(|| {
                    ValidationError::new(
                        Problem::CardChoicesInvalid,
                        "ChoicePicker needs a list of options.",
                    )
                })?;
                let offered: HashSet<_> = choice_options(component)
                    .map(|option| &option["value"])
                    .collect();
                let mut seen = HashSet::new();
                if !values
                    .iter()
                    .all(|item| offered.contains(item) && seen.insert(item))
                {
                    return Err(ValidationError::new(
                        Problem::CardChoicesInvalid,
                        "Choose distinct options offered by this ChoicePicker.",
                    ));
                }
                if component.property("variant") != "multipleSelection" && values.len() > 1 {
                    return Err(ValidationError::new(
                        Problem::CardChoiceSingleRequired,
                        "Choose at most one option.",
                    ));
                }
            }
        }
        "Slider" => validate_slider(component, value)?,
        "DateTimeInput" => validate_date(component, value, data)?,
        _ => {}
    }
    Ok(())
}

fn validate_slider(
    component: &BotCardComponent,
    value: Option<&Value>,
) -> Result<(), ValidationError> {
    let min = component.property("min").as_f64().unwrap_or(0.0);
    let max = component.property("max").as_f64().ok_or_else(|| {
        ValidationError::new(Problem::CardDefinitionInvalid, "Slider needs a maximum.")
    })?;
    let span = max - min;
    if span <= 0.0 || !span.is_finite() {
        return Err(ValidationError::new(
            Problem::CardDefinitionInvalid,
            "Slider maximum must exceed its minimum over a finite range.",
        ));
    }
    if let Some(value) = value {
        let number = value.as_f64().ok_or_else(|| {
            ValidationError::new(Problem::CardNumberInvalid, "Slider needs a number.")
        })?;
        if !(min..=max).contains(&number) {
            return Err(ValidationError::new(
                Problem::CardNumberOutOfRange,
                "Slider value is outside its range.",
            ));
        }
        if let Some(steps) = component.property("steps").as_f64() {
            let position = (number - min) / span * steps;
            if (position - position.round()).abs() > 1e-9 {
                return Err(ValidationError::new(
                    Problem::CardNumberStepInvalid,
                    "Choose a value on a Slider step.",
                ));
            }
        }
    }
    Ok(())
}

const DATE: &str = r"[0-9]{4}-[0-9]{2}-[0-9]{2}";
const TIME: &str = r"(?:[01][0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9](?:\.[0-9]{1,9})?)?";
static DATE_SHAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A{DATE}\z")).expect("valid date shape"));
static TIME_SHAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A{TIME}\z")).expect("valid time shape"));
static DATETIME_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A({DATE}T{TIME})(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])?\z"
    ))
    .expect("valid datetime shape")
});

fn validate_date(
    component: &BotCardComponent,
    value: Option<&Value>,
    data: DataScope<'_>,
) -> Result<(), ValidationError> {
    let date = component.property("enableDate") == true;
    let time = component.property("enableTime") == true;
    let midnight = NaiveTime::default();
    let parse = |text: &str| match (date, time) {
        (true, true) => {
            let local = DATETIME_SHAPE.captures(text)?.get(1)?.as_str();
            NaiveDateTime::parse_from_str(local, "%Y-%m-%dT%H:%M:%S%.f")
                .or_else(|_| NaiveDateTime::parse_from_str(local, "%Y-%m-%dT%H:%M"))
                .ok()
        }
        (false, true) if TIME_SHAPE.is_match(text) => {
            NaiveTime::parse_from_str(text, "%H:%M:%S%.f")
                .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M"))
                .ok()
                .map(|time| NaiveDate::default().and_time(time))
        }
        (_, false) if DATE_SHAPE.is_match(text) => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .map(|date| date.and_time(midnight)),
        _ => None,
    };
    let bound = |name| {
        component
            .properties
            .get(name)
            .map(|value| {
                resolve_text(value, data).and_then(parse).ok_or_else(|| {
                    ValidationError::new(
                        Problem::CardDefinitionInvalid,
                        "DateTimeInput bounds must be ISO values matching the enabled controls.",
                    )
                })
            })
            .transpose()
    };
    let min = bound("min")?;
    let max = bound("max")?;
    if min.zip(max).is_some_and(|(min, max)| min > max) {
        return Err(ValidationError::new(
            Problem::CardDefinitionInvalid,
            "DateTimeInput maximum precedes its minimum.",
        ));
    }
    if let Some(value) = value {
        let text = value.as_str().ok_or_else(|| {
            ValidationError::new(
                Problem::CardDateTimeInvalid,
                "DateTimeInput needs an ISO string.",
            )
        })?;
        if !text.is_empty() {
            let value = parse(text).ok_or_else(|| {
                ValidationError::new(
                    Problem::CardDateTimeInvalid,
                    "Enter an ISO date or time matching the enabled controls.",
                )
            })?;
            if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
                return Err(ValidationError::new(
                    Problem::CardDateTimeOutOfRange,
                    "DateTimeInput value is outside its range.",
                ));
            }
        }
    }
    Ok(())
}
