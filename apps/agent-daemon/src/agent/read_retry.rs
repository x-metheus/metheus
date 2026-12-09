//! Bounded backoff for transport failures on verified reads.

use std::error::Error as _;
use std::io;
use std::time::Duration;

use reqwest::StatusCode;

const BACKOFF: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(200)];

#[derive(Default)]
pub(crate) struct ReadRetry {
    next: usize,
}

impl ReadRetry {
    /// Wait for the next retry slot. Callers must recheck the scope before dispatch.
    pub(crate) async fn wait(&mut self) -> bool {
        let Some(delay) = self.next_delay() else {
            return false;
        };
        tokio::time::sleep(delay).await;
        true
    }

    pub(crate) fn next_delay(&mut self) -> Option<Duration> {
        let delay = *BACKOFF.get(self.next)?;
        self.next += 1;
        Some(delay)
    }
}

pub(crate) fn transient_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (status.is_server_error()
            && !matches!(
                status,
                StatusCode::NOT_IMPLEMENTED | StatusCode::HTTP_VERSION_NOT_SUPPORTED
            ))
}

pub(crate) fn transient_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

pub(crate) fn transient_http(error: &reqwest::Error) -> bool {
    if error.is_timeout() {
        return true;
    }
    let mut cause = error.source();
    while let Some(error) = cause {
        if let Some(io_error) = error.downcast_ref::<io::Error>()
            && transient_io(io_error)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_backoff_is_bounded() {
        let mut retry = ReadRetry::default();
        assert!(retry.wait().await);
        assert!(retry.wait().await);
        assert!(!retry.wait().await);
    }

    #[test]
    fn policy_auth_and_validation_errors_are_not_transient() {
        for status in [400, 401, 403, 404, 422, 501, 505] {
            assert!(!transient_status(StatusCode::from_u16(status).unwrap()));
        }
        for status in [429, 500, 502, 503, 504] {
            assert!(transient_status(StatusCode::from_u16(status).unwrap()));
        }
        assert!(!transient_io(&io::ErrorKind::PermissionDenied.into()));
        assert!(transient_io(&io::ErrorKind::ConnectionReset.into()));
    }
}
