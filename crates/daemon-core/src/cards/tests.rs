use super::*;

#[test]
fn question_scope_is_absent_and_decision_ids_round_trip_as_strings() {
    let question: CardPart = serde_json::from_value(json!({
        "kind":"question", "id":Uuid::nil(), "blocking":true,
        "question":{"id":"title", "prompt":"Title?", "kind":"text"}
    }))
    .unwrap();
    let requests = question.requests();
    assert_eq!((requests[0].group_id, requests[0].item_key), (None, None));

    let wire = json!({"componentId":"save", "fieldIds":["title"], "groupId":"edit", "lifetime":"repeatable", "blocking":false});
    let rule: decisions::ResponseRule = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(rule).unwrap(), wire);
}

#[test]
fn choice_meaning_cannot_depend_on_an_editable_value() {
    let validate = |label: Value| {
        let data = json!({"form":{"name":"Atlas"},"title":"Build","template":"${/form/name}"});
        let components: Vec<_> = serde_json::from_value(json!([
            {"id":"root","component":"Column","children":["choice","name","submit"]},
            {"id":"choice","component":"ChoicePicker","options":[{"label":label,"value":"first"}],
                "@checks":[{"condition":{"@call":"required","args":{"value":{"@path":"/form/name"}}},"message":"Name required"}]},
            {"id":"name","component":"TextField","value":{"@path":"/form/name"}},
            {"id":"submit","component":"Button","child":"text","action":{"event":{"name":"submit"}}},
            {"id":"text","component":"Text","text":"Submit"}
        ])).unwrap();
        let graph = graph::Graph::build(&components, &data).unwrap();
        forms::validate_card(&components, &data, &graph)
    };
    validate(json!({"@call":"formatString","args":{"value":"Choose ${/title}"}})).unwrap();
    for label in [
        json!({"@path":"/form/name"}),
        json!({"@call":"formatString","args":{"value":"Choose ${/form/name}"}}),
        json!({"@call":"formatString","args":{"value":{"@path":"/template"}}}),
        json!({"@call":"formatString","args":{"value":{"@path":"/form/name"}}}),
    ] {
        assert!(validate(label).unwrap_err().contains("writable"));
    }
}

#[test]
fn model_context_keeps_formatted_choices_in_rendered_order() {
    let components = serde_json::from_value(json!([
        {"id":"root","component":"List","children":{"componentId":"choice","path":"/rows"},"rowKey":"id"},
        {"id":"choice","component":"ChoicePicker","options":[
            {"label":{"@call":"formatString","args":{"value":"${name} ${/number}"}},"value":"one"},
            {"label":"Other","value":"two"}
        ]}
    ])).unwrap();
    let id = Uuid::nil();
    let card = CardPart::BotCard {
        id,
        revision: 1,
        catalog_version: catalog_version(),
        summary: "Pick".into(),
        authorization_scope: None,
        responses: vec![],
        messages: Box::new(BotCardMessages::new(
            id,
            "v1.0",
            "test",
            components,
            json!({"number":2,"rows":[{"id":"b","name":"Beta"},{"id":"a","name":"Alpha"}]}),
        )),
    };
    assert_eq!(
        card.model_context()["choices"],
        json!([
            {"id":"choice","itemKey":"b","labels":["Beta 2","Other"]},
            {"id":"choice","itemKey":"a","labels":["Alpha 2","Other"]}
        ])
    );
}
