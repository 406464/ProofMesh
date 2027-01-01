use super::response;
use crate::ApiError;
use axum::{
    body::to_bytes,
    http::{header, StatusCode},
};

const MISMATCH: &str = "GitHub login state mismatch";

#[tokio::test]
async fn browser_errors_explain_the_next_step_without_echoing_details() {
    let expired = "GitHub login expired or already used";
    let disabled = "GitHub login is disabled";
    for (status, code, cancelled, title, retry) in [
        (400, "duplicate parameter", false, "登录链接无效", true),
        (403, MISMATCH, false, "无法确认这次登录", true),
        (403, expired, false, "这次登录已过期或已使用", true),
        (403, MISMATCH, true, "未完成 GitHub 授权", true),
        (403, "other_reason", true, "登录服务暂不可用", true),
        (404, disabled, false, "GitHub 登录暂未开放", false),
        (429, "too many login attempts", false, "登录请求过多", false),
        (503, "service_unavailable", false, "登录服务暂不可用", true),
    ] {
        let status = StatusCode::from_u16(status).unwrap();
        let error = ApiError::new(status, code).with_message("private detail");
        let page = response(error, true, cancelled);
        assert_eq!(page.status(), status);
        assert_eq!(page.headers()[header::VARY], "Accept");
        assert!(page.headers().contains_key(header::CONTENT_SECURITY_POLICY));
        assert!(!page.headers().contains_key(header::LOCATION));
        assert!(!page.headers().contains_key(header::SET_COOKIE));
        let bytes = to_bytes(page.into_body(), usize::MAX).await.unwrap();
        let html = std::str::from_utf8(&bytes).unwrap();
        assert!(html.contains(title), "expected {title} for {code}");
        assert!(!html.contains(code) && !html.contains("private detail"));
        assert!(html.contains(r#"href="/""#));
        assert_eq!(html.contains(r#"href="/auth/github/start""#), retry);
        if !cancelled && (code == MISMATCH || code == expired) {
            assert!(html.contains("10 分钟") && html.contains("无需再次注册"));
        }
    }
}

#[tokio::test]
async fn cancelled_authorization_keeps_the_original_json_error() {
    let result = response(ApiError::forbidden(MISMATCH), false, true);
    assert_eq!(result.status(), StatusCode::FORBIDDEN);
    assert_eq!(result.headers()[header::VARY], "Accept");
    assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        result.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    let bytes = to_bytes(result.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        serde_json::json!({ "error": MISMATCH })
    );
}
