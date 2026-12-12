use std::collections::{HashMap, HashSet};

use metheus_protocol::bot_card::BotCardComponent;
use serde_json::Value;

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

fn overlaps(left: &str, right: &str) -> bool {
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

/// Checks for a rendered response button in a card validated at creation.
pub(super) fn has_rendered_response_button(components: &[BotCardComponent], data: &Value) -> bool {
    if !components.iter().any(is_response_button) {
        return false;
    }
    // Validation guarantees every component is reachable. Only a template can render zero copies.
    if !components
        .iter()
        .any(|component| list_template(component).is_some())
    {
        return true;
    }

    let mut unvisited: HashMap<_, _> = components
        .iter()
        .map(|component| (component.id.as_str(), component))
        .collect();
    let mut pending = vec!["root"];
    while let Some(id) = pending.pop() {
        let Some(component) = unvisited.remove(id) else {
            continue;
        };
        if is_response_button(component) {
            return true;
        }
        pending.extend(static_children(component));
        if let Some(template) = list_template(component)
            && let Some(child) = template["componentId"].as_str()
            && let Some(path) = template["path"].as_str()
            && a2ui_pointer(data, path)
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        {
            pending.push(child);
        }
    }
    false
}

#[derive(Clone, Copy)]
struct Template<'a> {
    list: &'a str,
    child: &'a str,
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

    pub fn scopes(&self, root: &'a Value) -> impl Iterator<Item = DataScope<'a>> {
        self.outside
            .then_some(None)
            .into_iter()
            .chain(self.items().unwrap_or_default().iter().map(Some))
            .map(move |item| DataScope::new(root, item))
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
        let mut graph = Self {
            components: HashMap::with_capacity(components.len()),
            templates: HashMap::new(),
            placements: HashMap::new(),
        };
        for component in components {
            let id = component.id.as_str();
            graph.components.insert(id, component);
            if let Some(children) = list_template(component) {
                let child = children
                    .get("componentId")
                    .and_then(Value::as_str)
                    .ok_or("A List template needs a component ID.")?;
                let path = children
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|path| !matches!(*path, "" | ".") && valid_pointer(path, true))
                    .ok_or("A List template needs a valid JSON pointer to an array.")?;
                let items = a2ui_pointer(data, path)
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        format!("List '{id}' template path must resolve to an array.")
                    })?;
                if items.len() > MAX_LIST_ITEMS {
                    return Err(format!(
                        "List '{id}' may render at most {MAX_LIST_ITEMS} items."
                    ));
                }
                graph.templates.insert(
                    id,
                    Template {
                        list: id,
                        child,
                        path,
                        items,
                    },
                );
            }
        }
        if !graph.components.contains_key("root") {
            return Err("A Bot Card must have a component with the ID 'root'.".into());
        }
        let root = graph.visit("root", 1, &mut HashSet::new(), &mut HashMap::new())?;
        if root.instances > MAX_RENDERED_COMPONENTS {
            return Err(format!(
                "A Bot Card may render at most {MAX_RENDERED_COMPONENTS} component instances."
            ));
        }
        graph.place("root", None)?;
        if let Some(id) = components
            .iter()
            .map(|component| component.id.as_str())
            .find(|id| !graph.placements.contains_key(id))
        {
            return Err(format!(
                "Component '{id}' is an orphan. Every component must be reachable from root."
            ));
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
                    labels.push(resolve_text(child.property("text"), data)?);
                }
                "ChoicePicker" => {
                    // Many options may reference the same long bound value. Check before copying it.
                    let mut available = remaining;
                    for option in component.property("options").as_array()? {
                        let label = resolve_text(&option["label"], data)?;
                        available = available.checked_sub(label.len() + 1)?;
                        labels.push(label);
                    }
                }
                _ => {
                    let start = pending.len();
                    pending.extend(static_children(component).map(|child| (child, data)));
                    if let Some(template) = graph.templates.get(id) {
                        pending.extend(
                            template
                                .items
                                .iter()
                                .map(|item| (template.child, DataScope::new(root, Some(item)))),
                        );
                    }
                    pending[start..].reverse();
                    continue;
                }
            }
            let choice = serde_json::json!({"id": id, "labels": labels});
            remaining = remaining.checked_sub(choice.to_string().len())?;
            choices.push(choice);
        }
        Some(choices)
    }

    pub fn placement(&self, id: &str) -> &Placement<'a> {
        &self.placements[id]
    }

    pub(super) fn frozen_binding(&self, path: &str, placement: &Placement<'_>) -> bool {
        // A relative write edits the current item. Replacing an ancestor can also replace a collection.
        (placement.template.is_some() && !path.starts_with('/'))
            || self
                .templates
                .values()
                .any(|template| overlaps(path, template.path))
    }

    pub(super) fn is_interactive(&self) -> bool {
        self.components.iter().any(|(id, component)| {
            let placement = self.placement(id);
            (placement.outside || placement.items().is_some_and(|items| !items.is_empty()))
                && is_response_button(component)
        })
    }

    fn edges(&self, id: &str) -> impl Iterator<Item = (&'a str, usize)> + use<'a> {
        let component = self.components[id];
        static_children(component).map(|child| (child, 1)).chain(
            self.templates
                .get(id)
                .map(|template| (template.child, template.items.len())),
        )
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

    use super::has_rendered_response_button;

    #[test]
    fn response_button_must_render_at_least_once() {
        let mut components = [
            json!({"id": "root", "component": "Column", "children": ["list"]}),
            json!({"id": "list", "component": "List", "children": {"componentId": "button", "path": "/mail~1items"}}),
            json!({"id": "button", "component": "Button", "child": "label", "action": {"event": {"name": "archive"}}}),
            json!({"id": "label", "component": "Text", "text": "Archive"}),
        ].map(|component| serde_json::from_value(component).unwrap());
        let empty = json!({"mail/items": []});
        let populated = json!({"mail/items": [{}]});
        assert!(
            !has_rendered_response_button(&components, &empty),
            "an empty template renders no button"
        );
        assert!(
            has_rendered_response_button(&components, &populated),
            "a populated template renders its button"
        );

        components[0].properties["children"] = json!(["list", "button"]);
        assert!(
            has_rendered_response_button(&components, &empty),
            "the button also renders outside the empty template"
        );
    }
}
