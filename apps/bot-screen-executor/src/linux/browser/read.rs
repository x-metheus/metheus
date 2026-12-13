use super::{Browser, Cdp, Effect, Inspection, Output, Result, Value, field, json};
use std::{
    hash::{BuildHasher, RandomState},
    sync::LazyLock,
};
use url::Url;
use uuid::Uuid;

pub(super) fn frame_url(frame: &Value) -> Result<String> {
    Ok(format!(
        "{}{}",
        field(frame, "url")?,
        frame["urlFragment"].as_str().unwrap_or_default()
    ))
}

// A keyed, process-local comparison only. Never persist or return cookies.
pub(super) fn cookie_stamp(
    cdp: &mut Cdp,
    session: Option<&str>,
    urls: &[&str],
) -> Result<Option<u64>> {
    static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    let reply = cdp.call(session, "Network.getCookies", json!({"urls":urls}))?;
    let mut jar = Vec::new();
    for cookie in reply["cookies"].as_array().ok_or("missing cookies")? {
        jar.push((
            field(cookie, "domain")?,
            field(cookie, "path")?,
            field(cookie, "name")?,
            field(cookie, "value")?,
        ));
    }
    jar.sort_unstable();
    Ok((!jar.is_empty()).then(|| KEY.hash_one(jar)))
}

impl Browser {
    pub(super) fn read(&mut self, inspection: &Inspection) -> Result<Output> {
        let (page, url) = match inspection {
            Inspection::Anonymous { page, url } => (*page, url),
            Inspection::SignedIn(doc) => (doc.page, &doc.url),
        };
        let stale = Output::Result {
            effect: Effect::Stale,
        };
        let changed = Output::Result {
            effect: Effect::IdentityChanged,
        };
        let Some((target, tab)) = self.handles.iter_mut().find(|(_, tab)| tab.handle == page)
        else {
            return Ok(stale);
        };
        tab.selection = None;
        let id = tab.attach(&mut self.cdp, target)?.to_owned();
        self.cdp.automate(&id)?;
        let session = Some(id.as_str());
        let tree = self.cdp.call(session, "Page.getFrameTree", json!({}))?;
        let frame = &tree["frameTree"]["frame"];
        if frame_url(frame)? != *url || frame.get("unreachableUrl").is_some() {
            return Ok(stale);
        }
        let mut identity = Value::Null;
        let mut probe = None;
        if let Inspection::SignedIn(doc) = inspection {
            let binding = (doc.identity_path.clone(), doc.account.clone());
            if tab.identity.as_ref().is_some_and(|old| old != &binding)
                || matches!(
                    doc.account.trim().to_lowercase().as_str(),
                    "" | "guest" | "anonymous" | "public"
                )
            {
                return Ok(changed);
            }
            let endpoint = Url::parse(url)?.join(&doc.identity_path)?;
            let before = cookie_stamp(&mut self.cdp, session, &[url, endpoint.as_str()])?;
            let current = cookie_stamp(&mut self.cdp, session, &[url])?;
            let unchanged = tab.navigation.as_ref().is_some_and(|(loader, stamp)| {
                frame["loaderId"] == *loader && Some(*stamp) == current
            });
            let handles: Vec<_> = (0..64).map(|_| Uuid::new_v4()).collect();
            identity = json!({"endpoint":endpoint.as_str(),"account":doc.account,"unchanged":unchanged,"handles":handles});
            probe = Some((binding, endpoint, before));
        }
        let world = self.cdp.call(
            session,
            "Page.createIsolatedWorld",
            json!({"frameId":frame["id"],"worldName":"metheus-actions"}),
        )?;
        let mut response = self.cdp.call(
            session,
            "Runtime.callFunctionOn",
            json!({
                "executionContextId":world["executionContextId"],
                "functionDeclaration": include_str!("read.js"),
                "arguments":[{"value":url},{"value":identity}],
                "awaitPromise":true,"returnByValue":true
            }),
        )?;
        let output =
            serde_json::from_value(response["result"]["value"].take()).unwrap_or(Output::Result {
                effect: Effect::Human,
            });
        if let Some((binding, endpoint, before)) = probe
            && let Output::Read { elements, .. } = &output
        {
            if before != cookie_stamp(&mut self.cdp, session, &[url, endpoint.as_str()])? {
                return Ok(changed);
            }
            tab.identity = Some(binding);
            identity["handles"] = Value::Null;
            identity["probe"] = Value::Bool(true);
            tab.selection = Some(super::actions::Selection {
                elements: elements.iter().map(|e| e.element).collect(),
                world: world["executionContextId"].clone(),
                loader: field(frame, "loaderId")?.into(),
                frame: field(frame, "id")?.into(),
                url: url.clone(),
                cookies: before,
                identity,
            });
        }
        Ok(output)
    }
}
