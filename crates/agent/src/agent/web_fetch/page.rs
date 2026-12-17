//! Convert a bounded response into page text for the Bot.

use std::sync::LazyLock;

use ego_tree::iter::Edge;
use mime::Mime;
use reqwest::header::LOCATION;
use reqwest::{Response, StatusCode};
use scraper::{Html, Node, Selector};
use serde::Serialize;
use url::Url;

use super::{Failure, network};
use metheus_daemon_core::network::read_text;

const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Serialize)]
pub(super) struct Page {
    pub(super) url: Url,
    pub(super) untrusted_content: String,
    pub(super) truncated: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Browse,
    Snapshot,
}

pub(super) async fn page<Fut>(
    format: Format,
    raw_url: &str,
    get: impl Fn(Url) -> Fut,
) -> Result<Page, Failure>
where
    Fut: Future<Output = Result<Response, Failure>>,
{
    let mut url = network::parse(raw_url)?;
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
            status if status.is_success() => return read_page(format, url, response).await,
            status => return Err(Failure::HttpStatus(status)),
        }
    }
}

async fn read_page(format: Format, url: Url, response: Response) -> Result<Page, Failure> {
    let body = read_text(response, |mime| is_html(mime) || mime.type_() == mime::TEXT)
        .await
        .map_err(|error| Failure::transport(&error))?
        .ok_or(Failure::UnsupportedContent)?;

    let (text, truncated) = match format {
        Format::Snapshot => {
            if !is_html(body.mime()) {
                return Err(Failure::NotHtml);
            }
            let base = url.clone();
            let text = tokio::task::spawn_blocking(move || {
                let html = body.complete().ok_or(Failure::TooLarge)?;
                let document = visible_html(&html).ok_or(Failure::EmptyPage)?;
                super::markdown::render(&document, &base).map(strip_controls)
            })
            .await
            .map_err(|_| Failure::Unavailable)??;
            (text, false)
        }
        Format::Browse if is_html(body.mime()) => tokio::task::spawn_blocking(move || {
            body.finish(|html| {
                visible_html(&html)
                    .map(|doc| strip_controls(html_text(&doc)))
                    .unwrap_or_default()
            })
        })
        .await
        .map_err(|_| Failure::Unavailable)?,
        Format::Browse => body.finish(|text| strip_controls(text.into_owned())),
    };
    if text.trim().is_empty() {
        return Err(Failure::EmptyPage);
    }
    Ok(Page {
        url,
        untrusted_content: text,
        truncated,
    })
}

fn is_html(mime: &Mime) -> bool {
    matches!(mime.essence_str(), "text/html" | "application/xhtml+xml")
}

fn strip_controls(mut text: String) -> String {
    text.retain(|ch| !ch.is_control() || matches!(ch, '\t' | '\n' | '\r'));
    text
}

fn visible_html(html: &str) -> Option<Html> {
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
            return None;
        }
        if let Some(mut node) = document.tree.get_mut(id) {
            node.detach();
        }
    }
    Some(document)
}

fn html_text(document: &Html) -> String {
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
