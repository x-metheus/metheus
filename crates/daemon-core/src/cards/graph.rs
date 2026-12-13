use std::collections::{HashMap, HashSet};

use metheus_protocol::bot_card::BotCardComponent;
use serde_json::Value;

use super::RenderError;
use super::actions::{is_response_button, resolve_text};

/// Nesting limit for component references and component JSON in the renderer.
pub const MAX_COMPONENT_DEPTH: usize = 50;
const MAX_LIST_ITEMS: usize = 100;
const MAX_RENDERED_COMPONENTS: usize = 2_000;

#[derive(Clone, Copy)]
pub struct DataScope<'a> {
    pub(super) root: &'a Value,
    pub(super) item: Option<&'a Value>,
}

impl<'a> DataScope<'a> {
    pub(crate) fn new(root: &'a Value, item: Option<&'a Value>) -> Self {
        Self { root, item }
    }

    pub fn pointer(self, path: &str) -> Option<&'a Value> {
        match self.item {
            Some(item) if matches!(path, "" | ".") => Some(item),
            Some(_) if path.starts_with('/') => a2ui_pointer(self.root, path),
            Some(item) => a2ui_pointer(item, path),
            None => self.root.pointer(path),
        }
    }
}

/// A stable record key must select exactly one item in this collection.
pub fn valid_record_keys(items: &[Value], field: &str) -> bool {
    let mut seen = HashSet::new();
    !field.trim().is_empty()
        && items.iter().all(|item| {
            item.get(field)
                .and_then(Value::as_str)
                .is_some_and(|key| !key.trim().is_empty() && seen.insert(key))
        })
}

pub fn valid_pointer(path: &str, relative: bool) -> bool {
    (relative || path.is_empty() || path.starts_with('/'))
        && path.split('/').all(|segment| {
            segment
                .split('~')
                .skip(1)
                .all(|escape| escape.starts_with(['0', '1']))
                && !matches!(segment, "__proto__" | "prototype" | "constructor")
        })
}

fn segments(path: &str) -> impl Iterator<Item = &str> {
    // The pinned A2UI renderer skips empty segments when reading the data model.
    path.split('/').filter(|segment| !segment.is_empty())
}

fn a2ui_pointer<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    segments(path).try_fold(data, |value, segment| {
        if value.is_array() {
            if segment.starts_with('+') || (segment.len() > 1 && segment.starts_with('0')) {
                return None;
            }
            return value.get(segment.parse::<usize>().ok()?);
        }
        value.get(segment.replace("~1", "/").replace("~0", "~"))
    })
}

pub(super) fn overlaps(left: &str, right: &str) -> bool {
    segments(left)
        .zip(segments(right))
        .all(|(left, right)| left == right)
}

fn static_children(component: &BotCardComponent) -> impl Iterator<Item = &str> {
    component
        .property("children")
        .as_array()
        .into_iter()
        .flatten()
        .chain(component.properties.get("child"))
        .chain(
            component
                .property("tabs")
                .as_array()
                .into_iter()
                .flatten()
                .map(|tab| &tab["child"]),
        )
        .filter_map(Value::as_str)
}

fn list_template(component: &BotCardComponent) -> Option<&Value> {
    component
        .properties
        .get("children")
        .filter(|children| component.component == "List" && children.is_object())
}

#[derive(Clone, Copy)]
struct Template<'a> {
    list: &'a str,
    row_key: Option<&'a str>,
    path: &'a str,
    items: &'a [Value],
}

#[derive(Default)]
pub struct Placement<'a> {
    pub outside: bool,
    template: Option<Template<'a>>,
}

impl<'a> Placement<'a> {
    pub(crate) fn items(&self) -> Option<&'a [Value]> {
        self.template.map(|template| template.items)
    }

    pub(super) fn keyed_items(&self) -> impl Iterator<Item = (&'a str, &'a Value)> {
        let field = self.template.and_then(|template| template.row_key);
        self.items()
            .unwrap_or_default()
            .iter()
            .filter_map(move |item| Some((item.get(field?)?.as_str()?, item)))
    }

    pub fn scopes(&self, root: &'a Value) -> impl Iterator<Item = DataScope<'a>> {
        self.outside
            .then_some(None)
            .into_iter()
            .chain(self.items().unwrap_or_default().iter().map(Some))
            .map(move |item| DataScope::new(root, item))
    }

    pub(super) fn identity(&self) -> Option<(&'a str, &'a str, &'a str)> {
        let template = self.template?;
        Some((template.list, template.path, template.row_key?))
    }

    pub(super) fn list(&self) -> Option<&'a str> {
        self.template.map(|template| template.list)
    }
}

pub struct Graph<'a> {
    components: HashMap<&'a str, &'a BotCardComponent>,
    templates: HashMap<&'a str, Template<'a>>,
    placements: HashMap<&'a str, Placement<'a>>,
}

impl<'a> Graph<'a> {
    pub fn build(components: &'a [BotCardComponent], data: &'a Value) -> Result<Self, String> {
        Self::for_rendering(components, data).map_err(|error| error.message)
    }

    /// Retain catalog information for failures detected before staging.
    pub fn for_rendering(
        components: &'a [BotCardComponent],
        data: &'a Value,
    ) -> Result<Self, RenderError> {
        let mut graph = Self {
            components: HashMap::with_capacity(components.len()),
            templates: HashMap::new(),
            placements: HashMap::new(),
        };
        for component in components {
            let id = component.id.as_str();
            graph.components.insert(id, component);
            let invalid =
                |message: String| RenderError::for_component(&component.component, message);
            let binding = if let Some(children) = list_template(component) {
                if !children["componentId"].is_string() {
                    return Err(invalid("A List template needs a component ID.".into()));
                }
                Some(&children["path"])
            } else if component.component == "Table" && component.property("rowActions").is_array()
            {
                if !component.property("rowKey").is_string() {
                    return Err(invalid("Table rowActions require rowKey.".into()));
                }
                Some(&component.property("rows")["@path"])
            } else {
                None
            };
            if let Some(binding) = binding {
                let path = binding
                    .as_str()
                    .filter(|path| !matches!(*path, "" | ".") && valid_pointer(path, true))
                    .ok_or_else(|| {
                        invalid("A template needs a valid JSON pointer to an array.".into())
                    })?;
                let items = a2ui_pointer(data, path)
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        invalid(format!(
                            "{} '{id}' template path must resolve to an array.",
                            component.component
                        ))
                    })?;
                if items.len() > MAX_LIST_ITEMS {
                    return Err(invalid(format!(
                        "{} '{id}' may render at most {MAX_LIST_ITEMS} items.",
                        component.component
                    )));
                }
                let row_key = component.property("rowKey").as_str();
                if let Some(field) = row_key
                    && !valid_record_keys(items, field)
                {
                    return Err(invalid(format!(
                        "'{id}' rowKey values must be unique nonempty strings."
                    )));
                }
                graph.templates.insert(
                    id,
                    Template {
                        list: id,
                        row_key,
                        path,
                        items,
                    },
                );
            }
        }
        if !graph.components.contains_key("root") {
            return Err("A Bot Card must have a component with the ID 'root'."
                .to_owned()
                .into());
        }
        let root = graph.visit("root", 1, &mut HashSet::new(), &mut HashMap::new())?;
        if root.instances > MAX_RENDERED_COMPONENTS {
            return Err(format!(
                "A Bot Card may render at most {MAX_RENDERED_COMPONENTS} component instances."
            )
            .into());
        }
        graph.place("root", None)?;
        for component in components {
            if let Some(actions) = component.property("rowActions").as_array() {
                for id in actions.iter().filter_map(Value::as_str) {
                    if !graph
                        .components
                        .get(id)
                        .is_some_and(|child| child.component == "Button")
                    {
                        return Err(RenderError::for_component(
                            "Table",
                            "Table rowActions must reference Buttons.",
                        ));
                    }
                }
            }
            if let Some(placement) = graph.placements.get(component.id.as_str())
                && let Some(template) = placement.template
                && (component.component == "Button" || super::forms::field_id(component).is_some())
                && (template.row_key.is_none() || placement.outside)
            {
                return Err(RenderError::for_component(
                    &graph.components[template.list].component,
                    format!(
                        "Repeated controls require rowKey and cannot also render outside '{}'.",
                        template.list
                    ),
                ));
            }
        }
        if let Some(id) = components
            .iter()
            .map(|component| component.id.as_str())
            .find(|id| !graph.placements.contains_key(id))
        {
            return Err(format!(
                "Component '{id}' is an orphan. Every component must be reachable from root."
            )
            .into());
        }
        Ok(graph)
    }

    /// Walk the rendered order, including each bound list item. Omit the whole list
    /// if a partial account could change the meaning of an ordinal reference.
    pub(super) fn ordered_choices(
        components: &'a [BotCardComponent],
        root: &'a Value,
    ) -> Option<Vec<Value>> {
        if !components
            .iter()
            .any(|c| matches!(c.component.as_str(), "Button" | "ChoicePicker"))
        {
            return Some(Vec::new());
        }
        let graph = Self::build(components, root).ok()?;
        let mut pending = vec![("root", DataScope::new(root, None))];
        let mut choices = Vec::new();
        let mut remaining = 2048_usize;
        while let Some((id, data)) = pending.pop() {
            let component = graph.components[id];
            let mut labels = Vec::new();
            match component.component.as_str() {
                "Button" => {
                    let child = graph
                        .components
                        .get(component.property("child").as_str()?)?;
                    labels.push(resolve_text(child.property("text"), data)?.to_owned());
                }
                "ChoicePicker" => {
                    // Many options can expand the same long value. Bound the accumulated labels.
                    let mut available = remaining;
                    for option in component.property("options").as_array()? {
                        let label = super::forms::field_label(&option["label"], data)?;
                        available = available.checked_sub(label.len() + 1)?;
                        labels.push(label);
                    }
                }
                _ => {
                    let start = pending.len();
                    if let Some(template) = graph.templates.get(id) {
                        for item in template.items {
                            let scope = DataScope::new(root, Some(item));
                            pending.extend(graph.edges(id).map(|(child, _)| (child, scope)));
                        }
                    } else {
                        pending.extend(static_children(component).map(|child| (child, data)));
                    }
                    pending[start..].reverse();
                    continue;
                }
            }
            let mut choice = serde_json::json!({"id": id, "labels": labels});
            if let Some(item) = data.item {
                let field = graph.placement(id).template?.row_key?;
                choice["itemKey"] = item.get(field)?.clone();
            }
            remaining = remaining.checked_sub(choice.to_string().len())?;
            choices.push(choice);
        }
        Some(choices)
    }

    pub fn placement(&self, id: &str) -> &Placement<'a> {
        &self.placements[id]
    }

    pub(super) fn frozen_binding(&self, path: &str, placement: &Placement<'_>) -> bool {
        // A repeated binding would either edit the committed record or give every row
        // the same writable root slot. Literal inputs keep a separate draft per key.
        placement.template.is_some()
            || self
                .templates
                .values()
                .any(|template| overlaps(path, template.path))
            || self.components.values().any(|component| {
                component.component == "Table"
                    && component.property("rowKey").is_string()
                    && component.property("rows")["@path"]
                        .as_str()
                        .is_some_and(|rows| overlaps(path, rows))
            })
    }

    pub(super) fn renders_button(&self, id: &str) -> bool {
        self.components
            .get(id)
            .is_some_and(|button| is_response_button(button))
            && self.placements.get(id).is_some_and(|placement| {
                placement.outside || placement.items().is_some_and(|items| !items.is_empty())
            })
    }

    pub(super) fn is_interactive(&self) -> bool {
        self.components.keys().any(|id| self.renders_button(id))
    }

    fn edges(&self, id: &str) -> impl Iterator<Item = (&'a str, usize)> + use<'a> {
        let component = self.components[id];
        let count = self
            .templates
            .get(id)
            .map_or(1, |template| template.items.len());
        let repeated = list_template(component)
            .and_then(|children| children["componentId"].as_str())
            .into_iter()
            .chain(
                component
                    .property("rowActions")
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        static_children(component)
            .map(|child| (child, 1))
            .chain(repeated.map(move |child| (child, count)))
    }

    fn place(&mut self, id: &'a str, template: Option<Template<'a>>) -> Result<(), String> {
        let placement = self.placements.entry(id).or_default();
        if let Some(template) = template {
            if self.templates.contains_key(id) {
                return Err(format!(
                    "List '{id}' cannot be nested inside a templated list."
                ));
            }
            if let Some(previous) = placement.template {
                return if previous.list == template.list {
                    Ok(())
                } else {
                    Err(format!(
                        "Component '{id}' belongs to more than one templated list."
                    ))
                };
            }
            placement.template = Some(template);
        } else if std::mem::replace(&mut placement.outside, true) {
            return Ok(());
        }
        let template = self.templates.get(id).copied().or(template);
        for (child, _) in self.edges(id) {
            self.place(child, template)?;
        }
        Ok(())
    }

    fn visit(
        &self,
        id: &'a str,
        depth: usize,
        active: &mut HashSet<&'a str>,
        visited: &mut HashMap<&'a str, Topology>,
    ) -> Result<Topology, String> {
        let too_deep =
            || format!("Component '{id}' exceeds the nesting limit of {MAX_COMPONENT_DEPTH}.");
        if depth > MAX_COMPONENT_DEPTH {
            return Err(too_deep());
        }
        if let Some(&subtree) = visited.get(id) {
            if depth + subtree.height - 1 > MAX_COMPONENT_DEPTH {
                return Err(too_deep());
            }
            return Ok(subtree);
        }
        if !self.components.contains_key(id) {
            return Err(format!("Child reference '{id}' is missing."));
        }
        if !active.insert(id) {
            return Err(format!("Component '{id}' creates a cycle."));
        }
        let mut subtree = Topology {
            height: 1,
            instances: 1,
        };
        for (child, count) in self.edges(id) {
            let child = self.visit(child, depth + 1, active, visited)?;
            subtree.height = subtree.height.max(child.height + 1);
            subtree.instances =
                (subtree.instances + child.instances * count).min(MAX_RENDERED_COMPONENTS + 1);
        }
        active.remove(id);
        visited.insert(id, subtree);
        Ok(subtree)
    }
}

#[derive(Clone, Copy)]
struct Topology {
    height: usize,
    instances: usize,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Graph;

    #[test]
    fn response_button_must_render_at_least_once() {
        let mut components = [
            json!({"id": "root", "component": "Column", "children": ["list"]}),
            json!({"id": "list", "component": "List", "rowKey": "id", "children": {"componentId": "button", "path": "/mail~1items"}}),
            json!({"id": "button", "component": "Button", "child": "label", "action": {"event": {"name": "archive"}}}),
            json!({"id": "label", "component": "Text", "text": "Archive"}),
        ].map(|component| serde_json::from_value(component).unwrap());
        let empty = json!({"mail/items": []});
        let populated = json!({"mail/items": [{"id":"msg"}]});
        assert!(
            !Graph::build(&components, &empty).unwrap().is_interactive(),
            "an empty template renders no button"
        );
        assert!(
            Graph::build(&components, &populated)
                .unwrap()
                .is_interactive(),
            "a populated template renders its button"
        );

        components[0].properties["children"] = json!(["list", "button"]);
        assert!(
            Graph::build(&components, &empty).is_err(),
            "a repeated control cannot double as a static action"
        );
    }
}
