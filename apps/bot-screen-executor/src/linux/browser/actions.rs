use super::{Action, Browser, Cdp, Effect, Output, Result, Value, field, json, read};

pub(super) struct Selection {
    pub world: Value,
    pub elements: Vec<uuid::Uuid>,
    pub loader: String,
    pub frame: String,
    pub url: String,
    pub cookies: Option<u64>,
    pub identity: Value,
}

fn result(effect: Effect) -> Output {
    Output::Result { effect }
}

struct Attempt<'a> {
    cdp: &'a mut Cdp,
    session: &'a str,
    selection: Selection,
}

impl Attempt<'_> {
    fn invoke(&mut self, function: &str, args: Value, user_gesture: bool) -> Result<Value> {
        let mut response = self.cdp.call(
            Some(self.session),
            "Runtime.callFunctionOn",
            json!({
                "executionContextId": self.selection.world, "functionDeclaration": function,
                "arguments":args, "awaitPromise":true, "returnByValue":true,
                "userGesture":user_gesture
            }),
        )?;
        Ok(response["result"]["value"].take())
    }

    fn same_cookies(&mut self) -> Result<bool> {
        let endpoint = field(&self.selection.identity, "endpoint")?;
        Ok(self.selection.cookies
            == read::cookie_stamp(
                self.cdp,
                Some(self.session),
                &[&self.selection.url, endpoint],
            )?)
    }

    fn check(&mut self) -> Result<Option<Output>> {
        let tree = self
            .cdp
            .call(Some(self.session), "Page.getFrameTree", json!({}))?;
        let frame = &tree["frameTree"]["frame"];
        if frame["loaderId"] != self.selection.loader
            || read::frame_url(frame)? != self.selection.url
        {
            return Ok(Some(result(Effect::Stale)));
        }
        if !self.same_cookies()? {
            return Ok(Some(result(Effect::IdentityChanged)));
        }
        let args = json!([{"value":self.selection.url},{"value":self.selection.identity}]);
        let proof = self.invoke(include_str!("read.js"), args, false)?;
        if self.cdp.dialog {
            return Ok(Some(result(Effect::Human)));
        }
        if proof != true || !self.same_cookies()? {
            return Ok(Some(result(if proof["effect"] == "human" {
                Effect::Human
            } else {
                Effect::IdentityChanged
            })));
        }
        Ok(None)
    }

    fn deliver(&mut self, args: Value) -> Result<Output> {
        let output = self.invoke(include_str!("act.js"), args, true)?;
        if let Some(url) = output["href"].as_str() {
            let rx = self
                .cdp
                .pending
                .expect(self.selection.frame.clone(), url.into());
            if self.invoke(
                "function(){return self.metheusDownload?.()}",
                json!([]),
                true,
            )? != true
            {
                return Ok(result(Effect::Stale));
            }
            let path = self.cdp.download(rx)?;
            if self.check()?.is_none() {
                return Ok(Output::Download { path });
            }
            return Ok(result(Effect::Uncertain));
        }
        if output != "pending" {
            return Ok(serde_json::from_value(output)?);
        }
        const VERIFY: &str = "function(){const verify = self.metheusVerify; self.metheusVerify = null; return verify?.()}";
        if self.check()?.is_none() && self.invoke(VERIFY, json!([]), false)? == true {
            return Ok(result(Effect::Verified));
        }
        Ok(result(Effect::Uncertain))
    }
}

impl Browser {
    pub(super) fn act(&mut self, action: &Action) -> Result<Output> {
        let (doc, element, op, value) = match action {
            Action::WebClick { document, element } => (document, element, "click", Value::Null),
            Action::WebFill {
                document,
                element,
                text,
            } => (document, element, "fill", json!(text)),
            Action::WebUpload {
                document, element, ..
            } => (document, element, "upload", Value::Null),
            Action::WebDownload { document, element } => {
                (document, element, "download", Value::Null)
            }
            _ => return Err("unsupported action".into()),
        };
        let Some(tab) = self.handles.values_mut().find(|t| t.handle == doc.page) else {
            return Ok(result(Effect::Stale));
        };
        let (Some(session), Some(selection)) = (tab.session.as_deref(), tab.selection.as_ref())
        else {
            return Ok(result(Effect::Stale));
        };
        if selection.url != doc.url || !selection.elements.contains(element) {
            return Ok(result(Effect::Stale));
        }
        if !tab
            .identity
            .as_ref()
            .is_some_and(|(path, account)| *path == doc.identity_path && *account == doc.account)
        {
            return Ok(result(Effect::IdentityChanged));
        }
        let selection = tab.selection.take().expect("checked above");
        let mut attempt = Attempt {
            cdp: &mut self.cdp,
            session,
            selection,
        };
        let value = if let Action::WebUpload { path, .. } = action {
            super::upload::read(path)?
        } else {
            value
        };
        attempt.cdp.automate(session)?;
        if let Some(output) = attempt.check()? {
            return Ok(output);
        }
        // No retry after delivery. Even a lost CDP reply can mean submission.
        let outcome = attempt.deliver(json!([{"value":element},{"value":op},{"value":value}]));
        Ok(outcome.unwrap_or_else(|_| result(Effect::Uncertain)))
    }
}
