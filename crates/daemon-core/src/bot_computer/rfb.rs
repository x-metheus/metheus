//! Client half of the RFB 3.8 connection to our SecurityTypes=None Xvnc.
//! Only forward complete, known display requests. Never search for the next
//! type byte after an unknown record: it might be part of input or clipboard data.

use std::{
    io::{self, ErrorKind::InvalidData},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::timeout,
};

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const MAX_ENCODINGS: u16 = 256;
const MAX_CLIPBOARD: u32 = 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn watch(
    client: impl AsyncRead + Unpin,
    mut display: impl AsyncWrite + Unpin,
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
                // Consume the remainder of KeyEvent or PointerEvent.
                let mut input = [0; 7];
                let length = if kind == 4 { 7 } else { 5 };
                client.read_exact(&mut input[..length]).await?;
                continue;
            }
            6 => {
                // ClientCutText
                client.read_exact(&mut [0; 3]).await?;
                let bytes = client.read_u32().await?;
                if bytes > MAX_CLIPBOARD {
                    return Err(InvalidData.into());
                }
                // Consume the payload without allocating or forwarding any of it.
                tokio::io::copy(
                    &mut (&mut client).take(bytes.into()),
                    &mut tokio::io::sink(),
                )
                .await?;
                continue;
            }
            _ => return Err(InvalidData.into()),
        }
        timeout(WRITE_TIMEOUT, display.write_all(&request)).await??;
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
