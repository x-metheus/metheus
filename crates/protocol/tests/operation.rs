use metheus_protocol::operation::Operation;
use serde_json::json;

#[test]
fn ordinary_operations_reject_extra_fields_and_credential_attachments() {
    for (name, arguments) in [
        ("read", json!({"path": "notes"})),
        ("edit", json!({"path": "notes", "edits": []})),
        ("write", json!({"path": "notes", "content": ""})),
        ("shell", json!({"command": "pwd"})),
    ] {
        let wire = json!({"name": name, "arguments": arguments});
        let operation: Operation = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(operation).unwrap(), wire);
        for field in ["extra", "credentials", "credentialDetail"] {
            let mut invalid = wire.clone();
            invalid["arguments"][field] = json!([]);
            assert!(
                serde_json::from_value::<Operation>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
        let mut invalid = wire;
        invalid["extra"] = json!(true);
        assert!(
            serde_json::from_value::<Operation>(invalid).is_err(),
            "{name}"
        );
    }
}
