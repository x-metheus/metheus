use super::{Result, Value, json};
use base64::{Engine, engine::general_purpose::STANDARD};
use nix::{
    fcntl::{OFlag, openat},
    sys::stat::Mode,
};
use std::{env, fs::File, io::Read, os::unix::fs::MetadataExt};

const MAX_UPLOAD: u64 = 1024 * 1024;

// The protocol restricts paths to projects or this Bot's Downloads. Pin each
// component and pass only the approved bytes, never a path Chromium can reopen.
pub(super) fn read(path: &str) -> Result<Value> {
    let mut file = File::open(env::var_os("METHEUS_WORKSPACE").ok_or("missing workspace")?)?;
    let mut parts = path.split('/').peekable();
    let mut name = "";
    while let Some(part) = parts.next() {
        if part.is_empty() || part.starts_with('.') {
            return Err("invalid upload path".into());
        }
        let mut flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= OFlag::O_DIRECTORY;
        }
        file = File::from(openat(&file, part, flags, Mode::empty())?);
        name = part;
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > MAX_UPLOAD {
        return Err("invalid upload file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_UPLOAD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len() {
        return Err("upload changed".into());
    }
    Ok(json!({"name":name, "data":STANDARD.encode(bytes)}))
}
