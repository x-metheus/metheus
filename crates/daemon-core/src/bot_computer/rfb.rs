//! Client half of the RFB 3.8 connection to our SecurityTypes=None Xvnc.
//! Forward complete display requests and authorized input. Never search for the next
//! type byte after an unknown record: it might be part of input or clipboard data.

use super::control::Controller;
use std::{
    collections::BTreeSet,
    io::{self, ErrorKind::InvalidData},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixStream, unix::WriteHalf},
    time::timeout,
};

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const MAX_ENCODINGS: u16 = 256;
const MAX_CLIPBOARD: u32 = 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

// Keep this outside the cancellable relay future. An idle reader or a blocked
// framebuffer update must not prevent releases on the same Xvnc connection.
#[derive(Default)]
pub(super) struct Input {
    keys: BTreeSet<[u8; 4]>,
    buttons: Option<[u8; 4]>,
    sent: bool,
    partial: bool,
}

impl Input {
    pub(super) async fn release(self, display: &mut UnixStream) {
        if !self.sent || self.partial {
            // Appending to a truncated record would turn releases into payload.
            // Close instead. The executor independently checks the X keymap.
            return;
        }
        let mut releases = Vec::new();
        for key in self.keys {
            releases.extend([4, 0, 0, 0]);
            releases.extend(key);
        }
        if let Some(position) = self.buttons {
            releases.extend([5, 0]);
            releases.extend(position);
        }
        let _ = timeout(Duration::from_secs(1), async {
            display.write_all(&releases).await?;
            display.shutdown().await?;
            // Let Xvnc consume the final events before the executor checks idle.
            tokio::io::copy(display, &mut tokio::io::sink()).await
        })
        .await;
    }
}

pub(super) async fn relay(
    client: impl AsyncRead + Unpin,
    display: &mut WriteHalf<'_>,
    controller: Option<&Controller>,
    input: &mut Input,
) -> io::Result<()> {
    let mut client = BufReader::new(client);
    timeout(WRITE_TIMEOUT, async {
        let mut version = [0; 12];
        client.read_exact(&mut version).await?;
        if &version != VERSION {
            return Err(io::Error::from(InvalidData));
        }
        display.write_all(VERSION).await?;
        if client.read_u8().await? != 1 {
            return Err(InvalidData.into());
        }
        display.write_u8(1).await?;
        client.read_u8().await?;
        // Always share. An exclusive ClientInit would evict existing viewers.
        display.write_u8(1).await
    })
    .await??;

    let mut request = Vec::new();
    loop {
        let kind = client.read_u8().await?;
        request.clear();
        request.push(kind);
        match kind {
            0 | 3 => {
                // SetPixelFormat and FramebufferUpdateRequest, including type.
                request.resize(if kind == 0 { 20 } else { 10 }, 0);
                client.read_exact(&mut request[1..]).await?;
            }
            2 => set_encodings(&mut client, &mut request).await?,
            4 | 5 => {
                request.resize(if kind == 4 { 8 } else { 6 }, 0);
                client.read_exact(&mut request[1..]).await?;
                if controller.is_none() {
                    continue;
                }
                if kind == 4 && (request[1] > 1 || (request[1] == 1 && input.keys.len() >= 256)) {
                    return Err(InvalidData.into());
                }
            }
            6 => {
                client.read_exact(&mut [0; 3]).await?;
                let bytes = client.read_u32().await?;
                if bytes > MAX_CLIPBOARD {
                    return Err(InvalidData.into());
                }
                if controller.is_none() {
                    tokio::io::copy(
                        &mut (&mut client).take(bytes.into()),
                        &mut tokio::io::sink(),
                    )
                    .await?;
                    continue;
                }
                request.extend([0; 3]);
                request.extend(bytes.to_be_bytes());
                request.resize(8 + bytes as usize, 0);
                client.read_exact(&mut request[8..]).await?;
            }
            _ => return Err(InvalidData.into()),
        }
        let Some(controller) = controller else {
            timeout(WRITE_TIMEOUT, display.write_all(&request)).await??;
            continue;
        };
        timeout(WRITE_TIMEOUT, async {
            let mut remaining = &request[..];
            loop {
                display.writable().await?;
                match controller.forward(|| display.try_write(remaining)) {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                    Ok(n) => remaining = &remaining[n..],
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(e),
                }
                input.partial = !remaining.is_empty();
                if !input.partial {
                    return Ok(());
                }
            }
        })
        .await??;
        input.sent |= matches!(kind, 4..=6);
        match kind {
            4 => {
                let key = request[4..8].try_into().expect("four-byte keysym");
                if request[1] == 1 {
                    input.keys.insert(key);
                } else {
                    input.keys.remove(&key);
                }
            }
            5 => {
                input.buttons =
                    (request[1] != 0).then(|| request[2..6].try_into().expect("pointer position"))
            }
            _ => (),
        }
    }
}

async fn set_encodings(
    client: &mut (impl AsyncRead + Unpin),
    request: &mut Vec<u8>,
) -> io::Result<()> {
    client.read_u8().await?; // padding
    let count = client.read_u16().await?;
    if count > MAX_ENCODINGS {
        return Err(InvalidData.into());
    }
    request.extend([0, 0, 0]);
    let mut kept = 0u16;
    for _ in 0..count {
        let encoding = client.read_i32().await?;
        // Standard framebuffer codecs, desktop size, LastRect, cursor, JPEG
        // quality and compression levels. In particular do not enable Fence,
        // ContinuousUpdates, extended keys, pointer events or clipboard.
        if matches!(encoding, 0 | 1 | 2 | 5 | 6 | 7 | 16 | -223 | -224 | -239 | -32..=-23 | -256..=-247)
        {
            kept += 1;
            request.extend(encoding.to_be_bytes());
        }
    }
    request[2..4].copy_from_slice(&kept.to_be_bytes());
    Ok(())
}
