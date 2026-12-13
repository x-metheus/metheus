//! Ordered A2UI messages and their materialized Bot Card surface.

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};
use specta::Type;
use std::collections::HashSet;
use uuid::Uuid;

/// Identifier scoped to one Bot Card, also used to select a response button.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, Type)]
#[serde(transparent)]
pub struct ComponentId(pub String);

impl ComponentId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A catalog component with its catalog-specific properties at the same level.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
pub struct BotCardComponent {
    pub id: ComponentId,
    pub component: String,
    #[serde(flatten)]
    pub properties: Map<String, Value>,
}

impl BotCardComponent {
    /// Read an optional property with JSON's null fallback for missing keys.
    #[must_use]
    pub fn property(&self, name: &str) -> &Value {
        self.properties.get(name).unwrap_or(&Value::Null)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(untagged, deny_unknown_fields, rename_all_fields = "camelCase")]
enum SurfaceMessage {
    Create {
        version: String,
        create_surface: CreateSurface,
    },
    Components {
        version: String,
        update_components: UpdateComponents,
    },
    Data {
        version: String,
        update_data_model: UpdateDataModel,
    },
}

/// Terminal A2UI operation. A withdrawn card carries only this message, so replay
/// never has to instantiate the former surface (or know its catalog).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteSurfaceMessage {
    version: String,
    delete_surface: DeleteSurface,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteSurface {
    surface_id: Uuid,
}

impl DeleteSurfaceMessage {
    #[must_use]
    pub fn new(surface_id: Uuid) -> Self {
        Self {
            version: "1.0".into(),
            delete_surface: DeleteSurface { surface_id },
        }
    }
}

// Optional A2UI properties can be absent but cannot be JSON null. Only an
// update's required `value` uses null (to delete the named data key).
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateSurface {
    surface_id: Uuid,
    catalog_id: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[specta(type = Option<bool>)]
    send_data_model: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[specta(type = Option<Vec<BotCardComponent>>)]
    components: Option<Vec<BotCardComponent>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[specta(type = Option<Map<String, Value>>)]
    data_model: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateComponents {
    surface_id: Uuid,
    components: Vec<BotCardComponent>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateDataModel {
    surface_id: Uuid,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[specta(type = Option<String>)]
    path: Option<String>,
    value: Value,
}

/// Keep the original envelopes for durable replay. Only the materialized state is
/// used when resolving action labels, bindings, defaults and submitted values.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Type)]
#[serde(transparent)]
pub struct BotCardMessages {
    messages: Vec<SurfaceMessage>,
    #[serde(skip)]
    components: Vec<BotCardComponent>,
    #[serde(skip)]
    data: Value,
}

impl<'de> Deserialize<'de> for BotCardMessages {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = Vec::<SurfaceMessage>::deserialize(deserializer)?;
        let Some(SurfaceMessage::Create {
            version,
            create_surface,
        }) = wire.first()
        else {
            return Err(de::Error::custom("Bot Card must begin with createSurface"));
        };
        if version != "1.0"
            || create_surface.catalog_id.is_empty()
            || create_surface.send_data_model == Some(true)
        {
            return Err(de::Error::custom("Unsupported Bot Card surface"));
        }
        let mut card = Self {
            messages: Vec::new(),
            components: Vec::new(),
            data: Value::Object(create_surface.data_model.clone().unwrap_or_default()),
        };
        if let Some(components) = &create_surface.components {
            card.apply_components(components)
                .map_err(de::Error::custom)?;
        }
        for message in &wire[1..] {
            match message {
                SurfaceMessage::Components {
                    version,
                    update_components: update,
                } if version == "1.0" && update.surface_id == create_surface.surface_id => {
                    card.apply_components(&update.components)
                        .map_err(de::Error::custom)?;
                }
                SurfaceMessage::Data {
                    version,
                    update_data_model: update,
                } if version == "1.0" && update.surface_id == create_surface.surface_id => {
                    card.apply_data(update.path.as_deref().unwrap_or("/"), &update.value)
                        .map_err(de::Error::custom)?;
                }
                _ => {
                    return Err(de::Error::custom(
                        "Expected an A2UI 1.0 update for the created surface",
                    ));
                }
            }
        }
        if card.components.is_empty() {
            return Err(de::Error::custom("Bot Card has no components"));
        }
        card.messages = wire;
        Ok(card)
    }
}

impl BotCardMessages {
    /// Start an inline surface. Subsequent updates retain this identity.
    #[must_use]
    pub fn new(
        surface_id: Uuid,
        version: &str,
        catalog_id: &str,
        components: Vec<BotCardComponent>,
        data: Value,
    ) -> Self {
        Self {
            messages: vec![SurfaceMessage::Create {
                version: version.to_owned(),
                create_surface: CreateSurface {
                    surface_id,
                    catalog_id: catalog_id.to_owned(),
                    send_data_model: Some(false),
                    components: (!components.is_empty()).then(|| components.clone()),
                    data_model: data.as_object().cloned(),
                },
            }],
            components,
            data,
        }
    }

    #[must_use]
    pub fn surface_id(&self) -> Uuid {
        let SurfaceMessage::Create { create_surface, .. } = &self.messages[0] else {
            unreachable!()
        };
        create_surface.surface_id
    }

    pub fn update_components(
        &mut self,
        components: Vec<BotCardComponent>,
    ) -> Result<(), &'static str> {
        self.apply_components(&components)?;
        self.messages.push(SurfaceMessage::Components {
            version: "1.0".into(),
            update_components: UpdateComponents {
                surface_id: self.surface_id(),
                components,
            },
        });
        Ok(())
    }

    fn apply_components(&mut self, components: &[BotCardComponent]) -> Result<(), &'static str> {
        let mut ids = HashSet::new();
        if components.is_empty()
            || components
                .iter()
                .any(|component| !ids.insert(&component.id))
        {
            return Err("A component update needs unique component IDs");
        }
        for component in components {
            if let Some(slot) = self
                .components
                .iter_mut()
                .find(|prior| prior.id == component.id)
            {
                slot.clone_from(component);
            } else {
                self.components.push(component.clone());
            }
        }
        Ok(())
    }

    pub fn update_data(&mut self, path: String, value: Value) -> Result<(), &'static str> {
        self.apply_data(&path, &value)?;
        self.messages.push(SurfaceMessage::Data {
            version: "1.0".into(),
            update_data_model: UpdateDataModel {
                surface_id: self.surface_id(),
                path: Some(path),
                value,
            },
        });
        Ok(())
    }

    fn apply_data(&mut self, path: &str, value: &Value) -> Result<(), &'static str> {
        if path == "/" || path.is_empty() {
            if !value.is_object() {
                return Err("Bot Card root data must be an object");
            }
            self.data.clone_from(value);
            return Ok(());
        }
        if !path.starts_with('/')
            || path[1..].split('/').any(|segment| {
                matches!(segment, "" | "__proto__" | "prototype" | "constructor")
                    || segment
                        .split('~')
                        .skip(1)
                        .any(|escape| !escape.starts_with(['0', '1']))
            })
        {
            return Err("Invalid Bot Card update path");
        }
        let (parent, key) = path.rsplit_once('/').expect("absolute JSON pointer");
        if let Some(object) = self.data.pointer_mut(parent).and_then(Value::as_object_mut) {
            let key = key.replace("~1", "/").replace("~0", "~");
            if value.is_null() {
                object.remove(&key);
            } else {
                object.insert(key, value.clone());
            }
        } else if let Some(slot) = self.data.pointer_mut(path).filter(|_| !value.is_null()) {
            slot.clone_from(value);
        } else {
            return Err("Bot Card update requires an existing parent and valid index");
        }
        Ok(())
    }

    #[must_use]
    pub fn components(&self) -> &[BotCardComponent] {
        &self.components
    }

    #[must_use]
    pub fn data(&self) -> &Value {
        &self.data
    }
}
