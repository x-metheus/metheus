//! The ordered A2UI messages stored and delivered with a Bot Card.

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};
use specta::Type;
use uuid::Uuid;

/// Identifier scoped to one Bot Card, also used to select a response button.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, Type)]
#[serde(transparent)]
pub struct ComponentId(pub String);

impl ComponentId {
    /// Borrow the ID for lookups in catalog-defined component references.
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

/// A complete surface in renderer order. A Bot Card always initializes its data at the root.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Type)]
pub struct BotCardMessages(
    CreateSurfaceMessage,
    UpdateComponentsMessage,
    UpdateDataModelMessage,
);

impl<'de> Deserialize<'de> for BotCardMessages {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (create, update, data) = <(
            CreateSurfaceMessage,
            UpdateComponentsMessage,
            UpdateDataModelMessage,
        )>::deserialize(deserializer)?;
        let surface = create.create_surface.surface_id;
        if update.update_components.surface_id != surface
            || data.update_data_model.surface_id != surface
        {
            return Err(de::Error::custom(
                "Bot Card updates must target the created surface",
            ));
        }
        if update.version != create.version || data.version != create.version {
            return Err(de::Error::custom(
                "Bot Card messages must use one A2UI version",
            ));
        }
        if data.update_data_model.path != "/" {
            return Err(de::Error::custom("Bot Card data must initialize the root"));
        }
        Ok(Self(create, update, data))
    }
}

impl BotCardMessages {
    /// Use one surface ID and A2UI version across all three messages.
    #[must_use]
    pub fn new(
        surface_id: Uuid,
        version: &str,
        catalog_id: &str,
        components: Vec<BotCardComponent>,
        data: Value,
    ) -> Self {
        Self(
            CreateSurfaceMessage {
                version: version.to_owned(),
                create_surface: CreateSurface {
                    surface_id,
                    catalog_id: catalog_id.to_owned(),
                },
            },
            UpdateComponentsMessage {
                version: version.to_owned(),
                update_components: UpdateComponents {
                    surface_id,
                    components,
                },
            },
            UpdateDataModelMessage {
                version: version.to_owned(),
                update_data_model: UpdateDataModel {
                    surface_id,
                    path: "/".into(),
                    value: data,
                },
            },
        )
    }

    /// Components in the original rendering order.
    #[must_use]
    pub fn components(&self) -> &[BotCardComponent] {
        &self.1.update_components.components
    }

    /// Initial data used when resolving bindings and attributing answers.
    #[must_use]
    pub fn data(&self) -> &Value {
        &self.2.update_data_model.value
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct CreateSurfaceMessage {
    version: String,
    create_surface: CreateSurface,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct CreateSurface {
    surface_id: Uuid,
    catalog_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct UpdateComponentsMessage {
    version: String,
    update_components: UpdateComponents,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct UpdateComponents {
    surface_id: Uuid,
    components: Vec<BotCardComponent>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct UpdateDataModelMessage {
    version: String,
    update_data_model: UpdateDataModel,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct UpdateDataModel {
    surface_id: Uuid,
    path: String,
    value: Value,
}
