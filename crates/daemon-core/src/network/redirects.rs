//! Follow redirects outside the route-specific connection pools. The provider
//! policy mirrors rig-reqwest 0.47.1, which only protects its default client.

use reqwest::{Method, Request, Response, StatusCode, header};
use reqwest_middleware::{Middleware, Next};
use tokio::time::Instant;

use super::Redirects;

#[async_trait::async_trait]
impl Middleware for Redirects {
    async fn handle(
        &self,
        mut request: Request,
        extensions: &mut http::Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let started = Instant::now();
        let mut followed = 0;
        loop {
            if let Self::Download(timeout) = self {
                *request.timeout_mut() = Some(timeout.saturating_sub(started.elapsed()));
            }
            let replay = request.try_clone();
            let response = next.clone().run(request, extensions).await?;
            let Some(mut retry) = replay else {
                return Ok(response);
            };
            let drop_body = match response.status() {
                StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND => retry.method() == Method::POST,
                StatusCode::SEE_OTHER => true,
                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => false,
                _ => return Ok(response),
            };
            let previous = response.url();
            let Some(mut url) = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|location| previous.join(location).ok())
            else {
                return Ok(response);
            };
            if followed == 10 {
                return match self {
                    Self::Download(_) => Err(reqwest_middleware::Error::Middleware(
                        anyhow::anyhow!("too many download redirects"),
                    )),
                    _ => Ok(response),
                };
            }
            if drop_body {
                if retry.method() != Method::HEAD {
                    *retry.method_mut() = Method::GET;
                }
                *retry.body_mut() = None;
                for name in [
                    header::CONTENT_TYPE,
                    header::CONTENT_LENGTH,
                    header::CONTENT_ENCODING,
                    header::TRANSFER_ENCODING,
                ] {
                    retry.headers_mut().remove(name);
                }
            }
            let same_origin = url.origin() == previous.origin();
            if !same_origin {
                // Provider-specific secrets (including x-api-key) must stay behind.
                let keep = [
                    header::ACCEPT,
                    header::CONTENT_ENCODING,
                    header::CONTENT_TYPE,
                    header::RANGE,
                    header::USER_AGENT,
                ];
                *retry.headers_mut() = retry
                    .headers()
                    .iter()
                    .filter(|(name, _)| keep.contains(name))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
            }
            if same_origin
                || (matches!(self, Self::Download(_))
                    && !(previous.scheme() == "https" && url.scheme() == "http"))
            {
                let mut referer = previous.clone();
                let _ = referer.set_username("");
                let _ = referer.set_password(None);
                referer.set_fragment(None);
                if let Ok(value) = referer.as_str().parse() {
                    retry.headers_mut().insert(header::REFERER, value);
                }
            }
            let _ = url.set_username("");
            let _ = url.set_password(None);
            *retry.url_mut() = url;
            followed += 1;
            request = retry;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn delayed_redirect<'a>(
        request: Request,
        _: &'a mut http::Extensions,
        _: Next<'a>,
    ) -> futures::future::BoxFuture<'a, reqwest_middleware::Result<Response>> {
        Box::pin(async move {
            let mut response = http::Response::builder();
            if request.url().path() == "/start" {
                tokio::time::advance(Duration::from_secs(7)).await;
                response = response
                    .status(307)
                    .header(header::LOCATION, "https://cdn.test/end");
            } else {
                assert_eq!(request.timeout(), Some(&Duration::from_secs(3)));
            }
            Ok(response.body("").unwrap().into())
        })
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_share_one_timeout_across_hops() {
        let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with(Redirects::Download(Duration::from_secs(10)))
            .with(delayed_redirect)
            .build();
        let response = client.get("https://feed.test/start").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
