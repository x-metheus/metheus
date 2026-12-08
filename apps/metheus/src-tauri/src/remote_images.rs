use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use metheus_protocol::ShellProblem::*;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, LOCATION, USER_AGENT};
use reqwest::{Response, StatusCode};
use rustls::RootCertStore;
use tauri::Manager;
use url::{Host, Url};

use crate::attachments;
use crate::http::{client_builder, native_roots_async, read_bounded_into};
use crate::shell_error::ShellError;

const MAX_IMAGE_MIB: u32 = 20;
const MAX_IMAGE_BYTES: usize = MAX_IMAGE_MIB as usize * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

fn outside_public_web() -> ShellError {
    ShellError::new(
        ShellImageSourceInvalid,
        "Images can only be saved from public HTTPS addresses",
    )
}

fn image_too_large() -> ShellError {
    ShellError::new(
        ShellImageTooLarge {
            max_mib: MAX_IMAGE_MIB,
        },
        "The image exceeds the download limit",
    )
}

fn download_failed(detail: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellImageDownloadFailed,
        "Could not download the remote image",
    )
    .detail(detail)
}

#[tauri::command]
#[specta::specta]
pub(super) async fn save_remote_image(
    app: tauri::AppHandle,
    url: String,
    name: String,
) -> Result<String, ShellError> {
    if name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return Err(
            ShellError::new(ShellFilenameInvalid, "Invalid remote image filename").field("name"),
        );
    }
    let directory = app.path().download_dir().map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not locate Downloads").detail(error)
    })?;
    let (extension, bytes) = download(&url).await?;
    let name = name.trim().trim_end_matches(['.', ' ']);
    let name = if name.is_empty() { "image" } else { name };
    let has_extension = name.rsplit_once('.').is_some_and(|(_, suffix)| {
        suffix.eq_ignore_ascii_case(extension)
            || (extension == "jpg" && suffix.eq_ignore_ascii_case("jpeg"))
    });
    let filename = if has_extension {
        name.to_owned()
    } else {
        format!("{name}.{extension}")
    };
    tauri::async_runtime::spawn_blocking(move || {
        attachments::write_attachment(&directory, &filename, &bytes)
            .map(|path| path.display().to_string())
    })
    .await
    .map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not save the remote image").detail(error)
    })?
}

pub(super) async fn download(value: &str) -> Result<(&'static str, Vec<u8>), ShellError> {
    let roots = native_roots_async().await.map_err(download_failed)?;
    tokio::time::timeout(
        DOWNLOAD_TIMEOUT,
        download_from(value, |url| request(url, roots)),
    )
    .await
    .map_err(|_| {
        ShellError::new(
            ShellImageDownloadFailed,
            "The remote image download timed out",
        )
    })?
}

async fn download_from<Fut: Future<Output = Result<Response, ShellError>>>(
    value: &str,
    get: impl Fn(Url) -> Fut,
) -> Result<(&'static str, Vec<u8>), ShellError> {
    let mut url = Url::parse(value).map_err(|_| {
        ShellError::new(ShellImageSourceInvalid, "The remote image URL is invalid").field("url")
    })?;
    let mut redirects = 0;
    loop {
        url.set_fragment(None);
        validate_url(&url)?;
        let response = get(url.clone()).await?;
        match response.status() {
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                if redirects == MAX_REDIRECTS {
                    return Err(ShellError::new(
                        ShellImageSourceInvalid,
                        "The remote image redirected too many times",
                    ));
                }
                redirects += 1;
                let invalid_redirect = || {
                    ShellError::new(
                        ShellImageSourceInvalid,
                        "The remote image returned an invalid redirect",
                    )
                };
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(invalid_redirect)?;
                url = url
                    .join(location)
                    .map_err(|error| invalid_redirect().detail(error))?;
            }
            StatusCode::OK | StatusCode::NON_AUTHORITATIVE_INFORMATION => {
                let bytes = read_image(response).await?;
                return Ok((image_extension(&bytes)?, bytes));
            }
            status => return Err(download_failed(status)),
        }
    }
}

fn validate_url(url: &Url) -> Result<(), ShellError> {
    let public_host = match url.host() {
        Some(Host::Ipv4(ip)) => public_ip(ip.into()),
        Some(Host::Ipv6(ip)) => public_ip(ip.into()),
        Some(Host::Domain(host)) => host
            .trim_end_matches('.')
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| !matches!(suffix, "localhost" | "local")),
        None => false,
    };
    if url.scheme() != "https"
        || !public_host
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
    {
        return Err(outside_public_web());
    }
    Ok(())
}

async fn request(url: Url, roots: &RootCertStore) -> Result<Response, ShellError> {
    let mut builder = client_builder(roots.clone())
        .map_err(download_failed)?
        .https_only(true)
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate();
    if let Some(Host::Domain(host)) = url.host() {
        let port = url.port().unwrap_or(443);
        let absolute = format!("{}.", host.trim_end_matches('.'));
        let addresses: Vec<_> = tokio::net::lookup_host((absolute.as_str(), port))
            .await
            .map_err(|error| {
                ShellError::new(
                    ShellImageDownloadFailed,
                    "Could not resolve the remote image host",
                )
                .detail(error)
            })?
            .collect();
        if addresses.is_empty() || addresses.iter().any(|address| !public_ip(address.ip())) {
            return Err(outside_public_web());
        }
        // Pin the checked addresses to prevent a second lookup at connection time.
        builder = builder.resolve_to_addrs(host, &addresses);
    }
    builder
        .build()
        .map_err(download_failed)?
        .get(url)
        .header(USER_AGENT, concat!("Metheus/", env!("CARGO_PKG_VERSION")))
        .header(ACCEPT, "image/*")
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|error| download_failed(error.without_url()))
}

fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            !ip.is_private()
                && !matches!(
                    (a, b, c, d),
                    (0 | 127 | 224..=255, _, _, _)
                        | (100, 64..=127, _, _)
                        | (168, 63, 129, 16)
                        | (169, 254, _, _)
                        | (192, 0, 0 | 2, _)
                        | (192, 88, 99, _)
                        | (198, 18 | 19, _, _)
                        | (198, 51, 100, _)
                        | (203, 0, 113, _)
                )
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // DNS64's well-known prefix carries an IPv4 destination.
            if let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = segments {
                let ipv4 = Ipv4Addr::from_bits((u32::from(high) << 16) | u32::from(low));
                return public_ip(ipv4.into());
            }
            let [first, second, ..] = segments;
            // Global unicast, excluding special-purpose, tunnel and documentation ranges.
            first & 0xe000 == 0x2000
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _)
                )
        }
    }
}

fn image_extension(bytes: &[u8]) -> Result<&'static str, ShellError> {
    let extension = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return Err(ShellError::new(
            ShellImageFormatUnsupported,
            "The remote server did not return an image",
        ));
    };
    Ok(extension)
}

async fn read_image(mut response: Response) -> Result<Vec<u8>, ShellError> {
    if response
        .headers()
        .get_all(CONTENT_ENCODING)
        .iter()
        .any(|encoding| !encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(ShellError::new(
            ShellImageFormatUnsupported,
            "The remote image used an unsupported content encoding",
        ));
    }
    let mut bytes = Vec::new();
    read_bounded_into(
        &mut response,
        &mut bytes,
        MAX_IMAGE_BYTES,
        |error| download_failed(error.without_url()),
        image_too_large,
    )
    .await?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::http::Response as HttpResponse;

    #[tokio::test]
    async fn follows_public_https_redirects_but_refuses_private_or_insecure_hops() {
        let image_url = "https://images.example/start";
        let extension_and_bytes = download_from(image_url, |url| async move {
            Ok(if url.path() == "/start" {
                HttpResponse::builder()
                    .status(302)
                    .header("location", "https://[64:ff9b::808:808]/image.png")
                    .body("")
                    .unwrap()
                    .into()
            } else {
                assert_eq!(url.as_str(), "https://[64:ff9b::808:808]/image.png");
                HttpResponse::builder()
                    .status(203)
                    .header("content-type", "image/png")
                    .body(&b"\x89PNG\r\n\x1a\nimage bytes"[..])
                    .unwrap()
                    .into()
            })
        })
        .await
        .unwrap();
        assert_eq!(
            extension_and_bytes,
            ("png", b"\x89PNG\r\n\x1a\nimage bytes".to_vec())
        );

        for destination in [
            "https://127.0.0.1/image.png",
            "https://[::ffff:192.168.1.2]/image.png",
            "https://[64:ff9b::c0a8:102]/image.png",
            "https://localhost./image.png",
            "http://images.example/image.png",
            "https://user:password@images.example/image.png",
        ] {
            let error = download_from(image_url, |url| async move {
                assert_eq!(url.as_str(), image_url, "followed {destination}");
                Ok(HttpResponse::builder()
                    .status(302)
                    .header("location", destination)
                    .body("")
                    .unwrap()
                    .into())
            })
            .await
            .unwrap_err();
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "shell_image_source_invalid"
            );
        }
    }

    #[tokio::test]
    async fn refuses_a_non_image_or_unexpected_encoding() {
        for (kind, encoding) in [
            ("text/html", "identity"),
            ("application/octet-stream", "identity"),
            ("image/png", "gzip"),
        ] {
            let error = download_from("https://images.example/image.png", |_| async {
                Ok(HttpResponse::builder()
                    .header("content-type", kind)
                    .header("content-encoding", encoding)
                    .body("unusable bytes")
                    .unwrap()
                    .into())
            })
            .await
            .unwrap_err();
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "shell_image_format_unsupported"
            );
        }
    }

    #[tokio::test]
    async fn enforces_the_image_limit_even_when_the_body_length_is_unknown() {
        use hyper::body::{Body, Bytes, Frame};
        use std::convert::Infallible;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        struct Chunks(std::array::IntoIter<Bytes, 2>);

        impl Body for Chunks {
            type Data = Bytes;
            type Error = Infallible;

            fn poll_frame(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
                Poll::Ready(self.0.next().map(|bytes| Ok(Frame::data(bytes))))
            }
        }

        let mut half = vec![0; 10 * 1024 * 1024];
        half[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        let half = Bytes::from(half);
        for tail in [half.clone(), Bytes::from(vec![0; half.len() + 1])] {
            let expected_bytes = half.len() + tail.len();
            let result = download_from("https://images.example/image.png", |_| async {
                Ok(HttpResponse::new(reqwest::Body::wrap(Chunks(
                    [half.clone(), tail.clone()].into_iter(),
                )))
                .into())
            })
            .await;
            if expected_bytes == 20 * 1024 * 1024 {
                assert_eq!(result.unwrap().1.len(), expected_bytes);
            } else {
                assert_eq!(
                    serde_json::to_value(result.unwrap_err()).unwrap()["code"],
                    "shell_image_too_large"
                );
            }
        }
    }
}
