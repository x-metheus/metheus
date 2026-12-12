use metheus_protocol::bot_card::{BotCardComponent, BotCardMessages, ComponentId};
use serde_json::{Value, json};

#[test]
fn staged_surface_replays_updates_without_rewriting_the_wire_messages() {
    let wire: Value = serde_json::from_str(include_str!(
        "../../../apps/agent-daemon/tests/fixtures/bot-card-surface.json"
    ))
    .unwrap();
    let card: BotCardMessages = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(card.components().len(), 3);
    assert_eq!(
        card.components()[1].property("text")["@call"],
        "formatString"
    );
    assert_eq!(
        card.data(),
        &json!({"build":{"name":"Atlas","status":"Ready"}})
    );
    assert_eq!(serde_json::to_value(card).unwrap(), wire);
}

fn messages() -> Value {
    let surface = "f37edc6d-d752-4885-ae1d-bacbd99f4944";
    json!([
        {"version": "1.0", "createSurface": {"surfaceId": surface, "catalogId": "https://metheus.app/bot-card/v1"}},
        {"version": "1.0", "updateComponents": {"surfaceId": surface, "components": [
            {"id": "root", "component": "Text", "text": {"@path": "/title"}}
        ]}},
        {"version": "1.0", "updateDataModel": {"surfaceId": surface, "path": "/", "value": {"title": "Inbox", "rows": [null, 10, true]}}}
    ])
}

#[test]
fn updates_must_initialize_the_created_surface_at_the_same_version() {
    for (pointer, replacement) in [
        (
            "/1/updateComponents/surfaceId",
            "00000000-0000-0000-0000-000000000001",
        ),
        (
            "/2/updateDataModel/surfaceId",
            "00000000-0000-0000-0000-000000000001",
        ),
        ("/1/version", "0.9"),
        ("/2/version", "0.9"),
        ("/2/updateDataModel/path", "/missing/nested"),
        ("/2/updateDataModel/path", "/__proto__/key"),
    ] {
        let mut malformed = messages();
        *malformed.pointer_mut(pointer).unwrap() = json!(replacement);
        assert!(
            serde_json::from_value::<BotCardMessages>(malformed).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn bot_card_preserves_bound_properties_and_initial_data_on_the_wire() {
    let component = BotCardComponent {
        id: ComponentId("root".into()),
        component: "Text".into(),
        properties: [("text".into(), json!({"@path": "/title"}))]
            .into_iter()
            .collect(),
    };
    let data = json!({"title": "Inbox", "rows": [null, 10, true]});
    let card = BotCardMessages::new(
        "f37edc6d-d752-4885-ae1d-bacbd99f4944".parse().unwrap(),
        "1.0",
        "https://metheus.app/bot-card/v1",
        vec![component],
        data.clone(),
    );
    assert_eq!(
        serde_json::to_value(&card).unwrap(),
        json!([{"version":"1.0","createSurface":{
            "surfaceId":card.surface_id(), "catalogId":"https://metheus.app/bot-card/v1", "sendDataModel":false,
            "components":messages()[1]["updateComponents"]["components"], "dataModel":data
        }}])
    );
    let stored: BotCardMessages = serde_json::from_value(messages()).unwrap();
    assert_eq!(stored.components(), card.components());
    assert_eq!(stored.data(), &data);
}

#[test]
fn invalid_surface_options_and_mixed_operations_cannot_be_replayed() {
    for (key, value) in [
        ("components", Value::Null),
        ("dataModel", Value::Null),
        ("sendDataModel", Value::Null),
        ("sendDataModel", json!(true)),
        ("theme", json!({"color":"black"})),
    ] {
        let mut wire = messages();
        wire[0]["createSurface"][key] = value;
        assert!(
            serde_json::from_value::<BotCardMessages>(wire).is_err(),
            "{key}"
        );
    }
    let mut wire = messages();
    wire[1]["updateDataModel"] = wire[2]["updateDataModel"].clone();
    assert!(serde_json::from_value::<BotCardMessages>(wire).is_err());
    let mut wire = messages();
    wire[2]["updateDataModel"]["path"] = Value::Null;
    assert!(serde_json::from_value::<BotCardMessages>(wire).is_err());
}

#[test]
fn bot_card_requires_ordered_envelopes_and_component_identifiers() {
    let mut swapped = messages();
    swapped.as_array_mut().unwrap().swap(0, 1);
    assert!(serde_json::from_value::<BotCardMessages>(swapped).is_err());

    for pointer in [
        "/0/createSurface/catalogId",
        "/1/updateComponents/surfaceId",
        "/1/updateComponents/components/0/id",
        "/1/updateComponents/components/0/component",
        "/2/updateDataModel/path",
    ] {
        let mut malformed = messages();
        *malformed.pointer_mut(pointer).unwrap() = json!(123);
        assert!(
            serde_json::from_value::<BotCardMessages>(malformed).is_err(),
            "{pointer}"
        );
    }
}
