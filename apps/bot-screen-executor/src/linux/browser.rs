//! Browser handles and the CDP transport are local to one Bot Screen.
mod actions;
mod cdp;
mod downloads;
mod profile;
mod read;
mod upload;

use super::{
    display::Clients,
    session::{Desktop, Session},
};
use cdp::Cdp;
use metheus_bot_screen_protocol::{
    State,
    browser::{Action, Effect, Inspection, Output, Page},
};
pub(super) use profile::clean_stale;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CHROMIUM: &str = "/usr/lib/chromium/chromium";
const POLICY: &str = "/etc/chromium/policies/managed/metheus.json";

pub(super) struct Browser {
    cdp: Cdp,
    profile: std::path::PathBuf,
    handles: HashMap<String, Tab>,
}

struct Tab {
    handle: Uuid,
    session: Option<String>,
    navigation: Option<(String, u64)>,
    identity: Option<(String, String)>,
    selection: Option<actions::Selection>,
}

impl Tab {
    fn new() -> Self {
        Self {
            handle: Uuid::new_v4(),
            session: None,
            navigation: None,
            identity: None,
            selection: None,
        }
    }

    fn attach(&mut self, cdp: &mut Cdp, target: &str) -> Result<&str> {
        if self.session.is_none() {
            let attached = cdp.call(
                None,
                "Target.attachToTarget",
                json!({"targetId":target,"flatten":true}),
            )?;
            self.session = Some(field(&attached, "sessionId")?.to_owned());
        }
        self.session
            .as_deref()
            .ok_or_else(|| "missing session".into())
    }
}

fn field<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key]
        .as_str()
        .ok_or_else(|| "missing CDP field".into())
}

impl Browser {
    pub fn drained(&mut self) -> bool {
        // Retry a previously unacknowledged cleanup before granting control
        // or letting another request replace the active CDP session.
        self.cdp.finish().is_ok()
    }

    pub fn handback(&mut self, cancelled: &Arc<AtomicBool>) {
        // Keep the pipe sessions, but no authority from the old revision.
        for tab in self.handles.values_mut() {
            *tab = Tab {
                session: tab.session.take(),
                ..Tab::new()
            };
        }
        // Resume has a one-second budget. If the last window is closing,
        // web_pages will retry discovery without reviving any old handle.
        self.cdp.begin(cancelled, Duration::from_millis(250));
        let _ = self.pages();
    }

    pub fn exited(&self, pid: u32) -> bool {
        if self.cdp.pid != pid {
            return false;
        }
        let _ = profile::unlock(&self.profile);
        true
    }

    // Blocking the DevTools frontend by scheme keeps the private CDP pipe
    // usable. DeveloperToolsAvailability=2 also rejects attachToTarget.
    pub fn configured() -> bool {
        static CONFIGURED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            env::var_os("METHEUS_DAEMON_HOME").is_some()
                && env::var_os("METHEUS_WORKSPACE").is_some()
                && Path::new(CHROMIUM).is_file()
                && fs::read(POLICY)
                    .ok()
                    .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                    .is_some_and(|policy| {
                        policy
                            == serde_json::from_str::<Value>(include_str!(
                                "../../chromium-policy.json"
                            ))
                            .expect("valid built-in policy")
                    })
        });
        *CONFIGURED
    }

    fn launch(clients: &Clients, bot: Uuid, cancelled: &Arc<AtomicBool>) -> Result<Self> {
        let (profile, directory) = profile::prepare(bot)?;
        let downloads = downloads::Downloads::new(bot, &profile, directory)?;
        let behavior = json!({"behavior":"allowAndName", "downloadPath":downloads.staging.path(), "eventsEnabled":true});
        let mut command = clients.command(CHROMIUM);
        command
            .args([
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-session-crashed-bubble",
                "--ozone-platform=x11",
            ])
            .arg(format!(
                "--user-data-dir={}",
                profile.to_str().ok_or("invalid profile path")?
            ))
            .arg("about:blank");
        let mut cdp = Cdp::spawn(command, downloads)?;
        cdp.begin(cancelled, Duration::from_secs(5));
        cdp.call(None, "Browser.setDownloadBehavior", behavior)?;
        Ok(Self {
            cdp,
            profile,
            handles: HashMap::new(),
        })
    }

    fn targets(&mut self) -> Result<Vec<Value>> {
        let mut result = self.cdp.call(None, "Target.getTargets", json!({}))?;
        let targets = result["targetInfos"]
            .as_array_mut()
            .ok_or("missing targets")?;
        targets.retain(|t| t["type"] == "page");
        self.handles
            .retain(|id, _| targets.iter().any(|t| t["targetId"] == *id));
        Ok(std::mem::take(targets))
    }

    fn pages(&mut self) -> Result<Output> {
        let mut pages = Vec::new();
        for target in self.targets()? {
            let id = field(&target, "targetId")?;
            let page = Page {
                page: self
                    .handles
                    .entry(id.into())
                    .or_insert_with(Tab::new)
                    .handle,
                url: field(&target, "url")?.into(),
            };
            if page.valid() {
                pages.push(page);
                if pages.len() == 64 {
                    break;
                }
            }
        }
        Ok(Output::Pages { pages })
    }

    fn open(&mut self, url: &str) -> Result<Output> {
        let targets = self.targets()?;
        let target = if let [blank] = targets.as_slice()
            && blank["url"] == "about:blank"
        {
            field(blank, "targetId")?.to_owned()
        } else {
            let created =
                self.cdp
                    .call(None, "Target.createTarget", json!({"url":"about:blank"}))?;
            field(&created, "targetId")?.to_owned()
        };
        let mut tab = Tab::new();
        let id = tab.attach(&mut self.cdp, &target)?;
        self.cdp.automate(id)?;
        let session = Some(id);
        self.cdp.call(
            session,
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":true}),
        )?;
        let stamp = read::cookie_stamp(&mut self.cdp, session, &[url])?;
        self.cdp.dispatched = true;
        let navigation = self
            .cdp
            .call(session, "Page.navigate", json!({"url":url}))?;
        let loader = field(&navigation, "loaderId")?;
        if navigation.get("errorText").is_some() {
            return Err("navigation failed".into());
        }
        loop {
            let event = self.cdp.receive()?;
            if event["sessionId"].as_str() == session
                && event["method"] == "Page.lifecycleEvent"
                && event["params"]["loaderId"] == loader
                && event["params"]["name"] == "load"
            {
                break;
            }
        }
        // Avoid accumulating a page's lifecycle event stream while idle.
        self.cdp.call(
            session,
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":false}),
        )?;
        let tree = self.cdp.call(session, "Page.getFrameTree", json!({}))?;
        let frame = &tree["frameTree"]["frame"];
        let page = Page {
            page: tab.handle,
            url: read::frame_url(frame)?,
        };
        if !page.valid() || frame["loaderId"] != loader {
            return Err("unexpected document".into());
        }
        if page.url == url {
            tab.navigation = stamp.map(|stamp| (loader.to_owned(), stamp));
        }
        self.handles.insert(target, tab);
        Ok(Output::Open(page))
    }
}

impl Session {
    pub fn start_browser(&mut self, bot: Uuid) {
        if let Desktop::Active(display) = &self.desktop
            && self.browser.is_none()
            && Browser::configured()
        {
            self.browser = Browser::launch(&display.clients, bot, &self.cancelled).ok();
        }
    }

    pub fn browser(&mut self, bot: Uuid, action: &Action) -> State {
        if self.cancelled()
            || !Browser::configured()
            || (!matches!(self.desktop, Desktop::Active(_))
                && !matches!(action, Action::WebPages {}))
        {
            return self.unavailable();
        }
        // The daemon allows 20s including a cold display and cleanup.
        let deadline = Instant::now() + Duration::from_secs(14);
        if matches!(action, Action::WebOpen { .. }) {
            self.start_browser(bot);
        }
        let result = if let Some(browser) = &mut self.browser {
            if !browser.drained() {
                return self.unavailable();
            }
            browser.cdp.begin(
                &self.cancelled,
                deadline.saturating_duration_since(Instant::now()),
            );
            let output = match action {
                Action::WebPages {} => browser.pages(),
                Action::WebOpen { url } => browser.open(url),
                Action::WebRead(inspection) => browser.read(inspection),
                _ => browser.act(action),
            };
            if browser.cdp.finish().is_err() {
                return self.unavailable();
            }
            if browser.cdp.dialog {
                Ok(Output::Result {
                    // A dialog may be a consequence of an already completed
                    // submission. Only pre-dispatch challenges are rejections.
                    effect: if browser.cdp.dispatched {
                        Effect::Uncertain
                    } else {
                        Effect::Human
                    },
                })
            } else {
                output
            }
        } else {
            match action {
                Action::WebPages {} => Ok(Output::Pages { pages: vec![] }),
                Action::WebOpen { .. } => return self.unavailable(),
                _ => Ok(Output::Result {
                    effect: Effect::Stale,
                }),
            }
        };
        let Ok(output) = result else {
            return self.unavailable();
        };
        self.last_used = Instant::now();
        let mut observation = self.observation();
        observation.web = Some(output);
        State::Available {
            revision: self.revision,
            observation,
        }
    }
}
