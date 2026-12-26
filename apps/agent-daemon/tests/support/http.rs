use reqwest::{RequestBuilder, Response};
use serde::de::DeserializeOwned;

/// Use only for requests expected to succeed. Error cases inspect the raw response.
pub(crate) trait TestRequest {
    async fn send_checked(self) -> Response;
    async fn checked_json<T: DeserializeOwned>(self) -> T;
}

impl TestRequest for RequestBuilder {
    async fn send_checked(self) -> Response {
        self.send()
            .await
            .expect("send test request")
            .error_for_status()
            .expect("unexpected HTTP error")
    }

    async fn checked_json<T: DeserializeOwned>(self) -> T {
        self.send_checked()
            .await
            .json()
            .await
            .expect("decode test response")
    }
}
