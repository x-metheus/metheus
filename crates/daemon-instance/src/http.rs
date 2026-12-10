use reqwest::Response;

/// Failure returned while reading a size-bounded HTTP response body.
#[derive(Debug, thiserror::Error)]
pub enum ReadBoundedError {
    /// The response stream failed while reading the body.
    #[error("could not read response body")]
    Transport(#[from] reqwest::Error),
    /// The declared size or the streamed bytes exceeded the limit.
    #[error("response body exceeded the size limit")]
    TooLarge,
}

/// Streams a response into a caller-owned buffer up to the specified byte limit.
///
/// # Errors
///
/// Returns [`ReadBoundedError::TooLarge`] if the response advertises more bytes than
/// `limit` or a chunk would grow `buffer` beyond `limit`. A failed chunk read returns
/// [`ReadBoundedError::Transport`]. Bytes already appended remain in the buffer.
pub async fn read_bounded_into(
    response: &mut Response,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> Result<(), ReadBoundedError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(ReadBoundedError::TooLarge);
    }
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit.saturating_sub(buffer.len()) {
            return Err(ReadBoundedError::TooLarge);
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use reqwest::{Client, Response};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::{ReadBoundedError, read_bounded_into};

    async fn response(headers_and_body: &str) -> Response {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture");
        let address = listener.local_addr().expect("fixture address");
        let serve = async {
            let (stream, _) = listener.accept().await.expect("accept test request");
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.expect("read headers"), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut stream = stream.into_inner();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n")
                .await
                .expect("write response status and connection header");
            stream
                .write_all(headers_and_body.as_bytes())
                .await
                .expect("write test response");
        };
        let client = Client::builder().no_proxy().build().expect("test client");
        let request = client.get(format!("http://{address}")).send();
        let (_, response) = tokio::join!(serve, request);
        response.expect("receive test response")
    }

    #[tokio::test]
    async fn rejects_oversized_bodies_with_or_without_content_length() {
        // Reqwest can initialize TLS even for this HTTP fixture when desktop features are unified.
        let _ = rustls::crypto::ring::default_provider().install_default();
        for (wire, length) in [
            ("Content-Length: 5\r\n\r\n", Some(5)),
            (
                "Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3\r\ncde\r\n0\r\n\r\n",
                None,
            ),
        ] {
            let mut response = response(wire).await;
            assert_eq!(response.content_length(), length);
            let mut body = Vec::new();
            let error = read_bounded_into(&mut response, &mut body, 4)
                .await
                .expect_err("five-byte response exceeds the four-byte limit");
            assert!(matches!(error, ReadBoundedError::TooLarge), "{error:?}");
        }
    }
}
