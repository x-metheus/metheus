//! Issue a pairing code through the local Agent Daemon.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use metheus_daemon_instance::DaemonHome;
use metheus_protocol::{Health, SERVICE};
use serde::Deserialize;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let name = args.next();
    let (Some(name), None) = (name.as_deref().and_then(|s| s.to_str()), args.next()) else {
        eprintln!("Usage: pair-device \"Device name\"");
        return ExitCode::FAILURE;
    };
    match pair(name) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn pair(name: &str) -> Result<()> {
    let home = DaemonHome::default_home()?;
    let id = home.instance_id()?;
    let port = match std::env::var_os("METHEUS_LISTEN_PORT") {
        Some(port) => port
            .to_str()
            .and_then(|port| port.parse::<u16>().ok())
            .context("invalid_listen_port")?,
        None => home.listen_port()?,
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Keep the socket itself, so no pool, retry or redirect can change the peer.
    let mut socket = TcpStream::connect_timeout(&address, TIMEOUT)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    write!(socket, "GET /health HTTP/1.1\r\nHost: {address}\r\n\r\n")?;
    let mut buffer = Zeroizing::new([0; 8192]);
    let health: Health =
        serde_json::from_slice(response(&mut socket, &mut *buffer, Endpoint::Health)?)
            .context("Unexpected Agent Daemon identity")?;
    ensure!(
        health.service == SERVICE && health.instance_id == id,
        "Unexpected Agent Daemon identity"
    );

    let body = serde_json::json!({"name": name}).to_string();
    let token = home.settings_token_for(id)?;
    write!(
        socket,
        "POST /api/pairing/codes HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAuthorization: Bearer ",
        body.len()
    )?;
    // Write directly from Daemon Home's Zeroizing<String>, without a header copy.
    socket.write_all(token.as_bytes())?;
    write!(socket, "\r\n\r\n{body}")?;

    #[derive(Deserialize)]
    struct Issued<'a> {
        code: &'a str,
    }
    let issued: Issued<'_> =
        serde_json::from_slice(response(&mut socket, &mut *buffer, Endpoint::Pairing)?)
            .context("Invalid pairing code response")?;
    ensure!(
        !issued.code.is_empty()
            && !issued.code.chars().any(char::is_control)
            && !issued.code.contains(token.as_str()),
        "Invalid pairing code response"
    );
    drop(token);
    println!("{}", issued.code);
    Ok(())
}

enum Endpoint {
    Health,
    Pairing,
}

// Both endpoints return small, fixed-length Axum JSON responses. Bound headers
// and body together and consume precisely one response before sending more data.
fn response<'a>(
    socket: &mut TcpStream,
    buffer: &'a mut [u8],
    endpoint: Endpoint,
) -> Result<&'a [u8]> {
    let mut used = 0;
    loop {
        let count = socket.read(&mut buffer[used..])?;
        ensure!(count != 0, "Incomplete Agent Daemon response");
        used += count;
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut response = httparse::Response::new(&mut headers);
        let httparse::Status::Complete(start) = response.parse(&buffer[..used])? else {
            continue;
        };
        let status = response.code.context("Missing HTTP status")?;
        match endpoint {
            Endpoint::Health => {
                ensure!(
                    status == 200 && response.version == Some(1),
                    "Unexpected Agent Daemon health response"
                );
                let closing = response.headers.iter().any(|header| {
                    header.name.eq_ignore_ascii_case("connection")
                        && header
                            .value
                            .split(|&b| b == b',')
                            .any(|item| item.trim_ascii().eq_ignore_ascii_case(b"close"))
                });
                ensure!(!closing, "Agent Daemon closed the connection");
            }
            Endpoint::Pairing => {
                ensure!(status == 200, "Pairing code request failed (HTTP {status})")
            }
        }
        let mut length = None;
        for header in response.headers.iter() {
            ensure!(
                !header.name.eq_ignore_ascii_case("transfer-encoding"),
                "Unexpected transfer encoding"
            );
            if header.name.eq_ignore_ascii_case("content-length") {
                ensure!(length.is_none(), "Duplicate content length");
                length = Some(std::str::from_utf8(header.value)?.parse::<usize>()?);
            }
        }
        let length = length.context("Missing content length")?;
        ensure!(
            (used - start..=buffer.len() - start).contains(&length),
            "Invalid response length"
        );
        socket.read_exact(&mut buffer[used..start + length])?;
        return Ok(&buffer[start..start + length]);
    }
}
