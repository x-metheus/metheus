use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{ProviderCall, assert_secret_free};

#[derive(Clone)]
pub(super) struct ProviderCapture(Arc<Mutex<File>>);

impl ProviderCapture {
    pub(super) fn open() -> Option<Self> {
        let directory = PathBuf::from(std::env::var_os("METHEUS_CONVERSATION_CAPTURE_DIR")?);
        let thread = std::thread::current();
        let test = thread
            .name()
            .expect("the scripted provider starts on the test thread");
        let file = directory.join(format!("{}.jsonl", test.replace("::", "-")));
        let output = File::create_new(&file)
            .unwrap_or_else(|error| panic!("create provider capture {}: {error}", file.display()));
        Some(Self(Arc::new(Mutex::new(output))))
    }

    pub(super) fn record(&self, call: &ProviderCall) {
        let mut line = serde_json::to_vec(&json!({
            "path": call.uri.path(),
            "kind": if call.is_observation() { "observer" } else { "completion" },
            "body": call.body,
        }))
        .expect("encode scripted provider capture");
        assert_secret_free(&line);
        line.push(b'\n');
        self.0
            .lock()
            .expect("provider capture lock poisoned")
            .write_all(&line)
            .expect("write scripted provider capture");
    }
}
