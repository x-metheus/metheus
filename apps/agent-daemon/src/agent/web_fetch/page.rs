//! Convert a bounded response into page text for the Bot.

use std::sync::LazyLock;

use ego_tree::iter::Edge;
use encoding_rs::{Encoding, UTF_8};
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, LOCATION};
use reqwest::{Response, StatusCode};
use scraper::{Html, Node, Selector};
use serde::Serialize;
use url::Url;

use super::{Failure, network};

const MAX_REDIRECTS: usize = 5;
const BODY_LIMIT: usize = 512 * 1024;
const TEXT_LIMIT: usize = 24 * 1024;

#[derive(Debug, Serialize)]
pub(super) struct Page {
    pub(super) url: String,
    pub(super) untrusted_content: String,
    pub(super) truncated: bool,
}

pub(super) async fn page<Fut>(raw_url: &str, get: impl Fn(Url) -> Fut) -> Result<Page, Failure>
where
    Fut: Future<Output = Result<Response, Failure>>,
{
    let mut url = network::public_url(Url::parse(raw_url).map_err(|_| Failure::InvalidUrl)?)?;
    let mut visited = vec![url.clone()];
    loop {
        let response = get(url.clone()).await?;
        match response.status() {
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|header| header.to_str().ok())
                    .ok_or(Failure::InvalidRedirect)?;
                let destination = url.join(location).map_err(|_| Failure::InvalidRedirect)?;
                url = network::public_url(destination)?;
                if visited.len() > MAX_REDIRECTS || visited.contains(&url) {
                    return Err(Failure::RedirectLimit);
                }
                visited.push(url.clone());
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::AccessDenied),
            status if status.is_success() => return read_page(url, response).await,
            status => return Err(Failure::HttpStatus(status)),
        }
    }
}

async fn read_page(url: Url, mut response: Response) -> Result<Page, Failure> {
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .ok_or(Failure::UnsupportedContent)?;
    let is_html = matches!(mime.essence_str(), "text/html" | "application/xhtml+xml");
    if !(is_html || mime.type_() == mime::TEXT)
        || response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(Failure::UnsupportedContent);
    }
    let encoding = mime
        .get_param(mime::CHARSET)
        .and_then(|charset| Encoding::for_label(charset.as_str().as_bytes()))
        .unwrap_or(UTF_8);
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unavailable)? {
        let remaining = BODY_LIMIT - body.len();
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }

    let mut text = if is_html {
        tokio::task::spawn_blocking(move || html_text(&encoding.decode(&body).0))
            .await
            .map_err(|_| Failure::Unavailable)?
    } else {
        encoding.decode(&body).0.into_owned()
    };
    text.retain(|ch| !ch.is_control() || matches!(ch, '\t' | '\n' | '\r'));
    truncated |= text.len() > TEXT_LIMIT;
    text.truncate(text.floor_char_boundary(TEXT_LIMIT));
    if text.trim().is_empty() {
        return Err(Failure::EmptyPage);
    }
    Ok(Page {
        url: url.into(),
        untrusted_content: text,
        truncated,
    })
}

fn html_text(html: &str) -> String {
    static OMIT: LazyLock<Selector> = LazyLock::new(|| {
        Selector::parse(
            "head, script, style, template, noscript, svg, [hidden], [aria-hidden='true']",
        )
        .expect("valid selector for non-content HTML elements")
    });
    let mut document = Html::parse_document(html);
    let root_id = document.root_element().id();
    let omitted: Vec<_> = document.select(&OMIT).map(|element| element.id()).collect();
    for id in omitted {
        if id == root_id {
            return String::new();
        }
        if let Some(mut node) = document.tree.get_mut(id) {
            node.detach();
        }
    }
    let mut text = String::new();
    for edge in document.root_element().traverse() {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        match node.value() {
            Node::Text(fragment) if opening => text.push_str(fragment),
            Node::Element(element)
                if matches!(
                    element.name(),
                    "address"
                        | "article"
                        | "aside"
                        | "blockquote"
                        | "br"
                        | "dd"
                        | "div"
                        | "dl"
                        | "dt"
                        | "fieldset"
                        | "figcaption"
                        | "figure"
                        | "footer"
                        | "form"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "header"
                        | "hr"
                        | "li"
                        | "main"
                        | "nav"
                        | "ol"
                        | "p"
                        | "pre"
                        | "section"
                        | "table"
                        | "td"
                        | "th"
                        | "tr"
                        | "ul"
                ) =>
            {
                text.push(' ')
            }
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
