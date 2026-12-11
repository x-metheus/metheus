use super::{Provider, search_client};

use serde_json::{Value, json};

use crate::store::web_search::Provider::{Brave, Tavily};

const BRAVE: &[u8] = br#"{
    "type": "search",
    "web": {"results": [
        {"title": "Solar eclipse guide", "url": "https://example.org/solar", "description": "Visibility and timing"},
        {"title": "Unsafe link", "url": "javascript:alert(1)", "description": "Ignore this"},
        {"title": "Duplicate", "url": "https://example.org/solar", "description": "Same source"},
        {"title": "Exposed credential", "url": "https://example.org/?key=test-brave-key", "description": "Ignore this"}
    ]}
}"#;
const TAVILY: &[u8] = br#"{
    "query": "solar eclipse",
    "answer": "An answer without a citation",
    "results": [
        {"title": "Eclipse maps", "url": "https://example.net/maps", "content": "Maps by date", "score": 0.9}
    ]
}"#;

const TAVILY_KEY: &str = "test-tavily-key";

#[tokio::test]
async fn providers_return_ranked_sources() {
    let client = search_client().expect("test HTTP client");
    let brave = Provider {
        kind: Brave,
        key: "test-brave-key",
        client: &client,
    }
    .search("solar eclipse", async |request| {
        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(request.url().host_str(), Some("api.search.brave.com"));
        assert_eq!(request.url().path(), "/res/v1/web/search");
        assert!(
            request
                .url()
                .query_pairs()
                .any(|(key, value)| key == "q" && value == "solar eclipse")
        );
        let key = &request.headers()["x-subscription-token"];
        assert_eq!(key, "test-brave-key");
        assert!(key.is_sensitive());
        Ok(BRAVE.to_vec())
    })
    .await
    .expect("Brave search results");
    assert_eq!(
        serde_json::to_value(brave).unwrap(),
        json!({
            "provider": "brave",
            "results": [{"title": "Solar eclipse guide", "url": "https://example.org/solar", "snippet": "Visibility and timing"}]
        })
    );

    let tavily = Provider {
        kind: Tavily,
        key: TAVILY_KEY,
        client: &client,
    }
    .search("solar eclipse", async |request| {
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), "https://api.tavily.com/search");
        let credential = &request.headers()[reqwest::header::AUTHORIZATION];
        assert_eq!(credential, "Bearer test-tavily-key");
        assert!(credential.is_sensitive());
        let body = request.body().and_then(reqwest::Body::as_bytes).unwrap();
        let json: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(json["query"], "solar eclipse");
        assert!(json.get("api_key").is_none());
        Ok(TAVILY.to_vec())
    })
    .await
    .expect("Tavily search results");
    assert_eq!(
        serde_json::to_value(tavily).unwrap(),
        json!({
            "provider": "tavily",
            "results": [{"title": "Eclipse maps", "url": "https://example.net/maps", "snippet": "Maps by date"}]
        })
    );
}

#[tokio::test]
async fn handles_empty_results_and_a_source_without_a_snippet() {
    let client = search_client().expect("test HTTP client");
    let brave = || Provider {
        kind: Brave,
        key: "test-brave-key",
        client: &client,
    };
    let reply = brave()
        .search("solar eclipse", async |_| {
            Ok(br#"{"type":"search"}"#.to_vec())
        })
        .await
        .expect("empty search is successful");
    assert!(reply.results.is_empty());

    let reply = brave().search("solar eclipse", async |_| Ok(br#"{
        "type":"search",
        "web":{"results":[{"title":"Eclipse guide","url":"https://example.org/solar","description":null}]}
    }"#.to_vec())).await.expect("the API can return a result without a snippet");
    assert_eq!(reply.results[0].url, "https://example.org/solar");
    assert_eq!(reply.results[0].snippet, "");
}
