use axum::body::{Body, HttpBody};
use http_body_util::BodyExt;
use std::time::Duration;
use tokio::sync::Semaphore;

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_WAIT: Duration = Duration::from_millis(250);
static DRAINS: Semaphore = Semaphore::const_new(16);

/// Returning early with an unread HTTP/1.1 body can race the proxy reusing
/// this connection for an unrelated POST. Discard known, bounded uploads
/// without buffering or parsing them. Never queue behind another upload.
pub(super) async fn finish_request(mut body: Body) -> bool {
    let mut remaining = match body.size_hint().exact() {
        Some(0) => return true,
        Some(n) if n <= MAX_BYTES => n,
        _ => return false,
    };
    let Ok(_slot) = DRAINS.try_acquire() else {
        return false;
    };
    tokio::time::timeout(MAX_WAIT, async {
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                return false;
            };
            if let Some(bytes) = frame.data_ref() {
                let Some(left) = remaining.checked_sub(bytes.len() as u64) else {
                    return false;
                };
                remaining = left;
            }
        }
        remaining == 0
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registration::missing_route;
    use axum::body::Bytes;
    use axum::http::{header, Method, Request, StatusCode, Version};
    use http_body::{Frame, SizeHint};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Poll};

    const HEARTBEAT: &str = "/api/verifiers/heartbeat";
    const CLAIM: &str = "/api/verifiers/jobs/claim";

    struct Probe {
        size: Option<u64>,
        polls: Arc<AtomicUsize>,
        stall: bool,
    }

    impl HttpBody for Probe {
        type Data = Bytes;
        type Error = std::io::Error;

        fn size_hint(&self) -> SizeHint {
            self.size.map(SizeHint::with_exact).unwrap_or_default()
        }

        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            let calls = self.polls.fetch_add(1, Ordering::Relaxed);
            if self.stall {
                return Poll::Pending;
            }
            if calls < 2 {
                return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"opaque")))));
            }
            Poll::Ready(None)
        }
    }

    async fn observe(
        method: Method,
        path: &str,
        version: Version,
        size: Option<u64>,
        stall: bool,
    ) -> (usize, bool, String) {
        let polls = Arc::new(AtomicUsize::new(0));
        let req = Request::builder()
            .method(method)
            .uri(path)
            .version(version)
            .body(Body::new(Probe {
                size,
                polls: polls.clone(),
                stall,
            }))
            .unwrap();
        let response = missing_route(req).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let close = response
            .headers()
            .get(header::CONNECTION)
            .is_some_and(|v| v == "close");
        let data = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert!(!json.to_string().contains("opaque"));
        (
            polls.load(Ordering::Relaxed),
            close,
            json["error"].as_str().unwrap().to_owned(),
        )
    }

    #[tokio::test]
    async fn drain_both_old_posts_preserving_their_distinct_404_codes() {
        for (path, code) in [
            (HEARTBEAT, "route_retired"),
            (CLAIM, "route_not_taken_over"),
        ] {
            let (polls, close, error) =
                observe(Method::POST, path, Version::HTTP_11, Some(12), false).await;
            assert_eq!(error, code);
            assert_eq!(polls, 3);
            assert!(!close);
        }
    }

    #[tokio::test]
    async fn no_other_method_path_or_protocol_is_drained() {
        for (method, path, version) in [
            (Method::GET, HEARTBEAT, Version::HTTP_11),
            (Method::POST, "/api/verifiers/admission", Version::HTTP_11),
            (
                Method::POST,
                "/api/verifiers/jobs/claim/other",
                Version::HTTP_11,
            ),
            (Method::POST, HEARTBEAT, Version::HTTP_2),
            (Method::POST, CLAIM, Version::HTTP_10),
        ] {
            let (polls, close, _) = observe(method, path, version, Some(12), false).await;
            assert_eq!(polls, 0);
            assert!(!close);
        }
    }

    #[tokio::test]
    async fn refuse_reuse_for_unbounded_incomplete_or_stalled_uploads() {
        for size in [None, Some(MAX_BYTES + 1), Some(11), Some(13)] {
            let (polls, close, code) =
                observe(Method::POST, HEARTBEAT, Version::HTTP_11, size, false).await;
            assert_eq!(code, "route_retired");
            assert!(close);
            if size.is_none_or(|n| n > MAX_BYTES) {
                assert_eq!(polls, 0);
            }
        }
        let (polls, close, _) = tokio::time::timeout(
            Duration::from_secs(2),
            observe(Method::POST, CLAIM, Version::HTTP_11, Some(12), true),
        )
        .await
        .unwrap();
        assert!(polls > 0 && close);
    }
}
