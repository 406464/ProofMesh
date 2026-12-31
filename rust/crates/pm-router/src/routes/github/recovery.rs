//! Browser recovery for failed GitHub login attempts. API clients retain the original error.
use crate::ApiError;
use axum::{
    http::{header, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
};

#[cfg(test)]
mod tests;

const RETRY: &str = r#"<a class="retry" href="/auth/github/start">重新登录</a>"#;

fn page(error: &ApiError, cancelled: bool) -> String {
    // Only constant text and links belong in this page. Never carry callback data into a retry.
    let (title, message, retry) = match (error.status(), error.code()) {
        (StatusCode::FORBIDDEN, "GitHub login state mismatch") if cancelled => (
            "未完成 GitHub 授权",
            "如需继续，请重新登录，并在 GitHub 上确认授权。",
            RETRY,
        ),
        (StatusCode::FORBIDDEN, "GitHub login state mismatch") => (
            "无法确认这次登录",
            "可能已超过 10 分钟，或浏览器中的登录记录已失效。请在同一浏览器中重新登录。如果已经注册 GitHub，无需再次注册。",
            RETRY,
        ),
        (StatusCode::FORBIDDEN, "GitHub login expired or already used") => (
            "这次登录已过期或已使用",
            "登录链接仅在 10 分钟内有效，且只能使用一次。请重新登录。如果已经注册 GitHub，无需再次注册。",
            RETRY,
        ),
        (StatusCode::BAD_REQUEST, _) => (
            "登录链接无效",
            "请重新登录，不要刷新或重复打开旧链接。",
            RETRY,
        ),
        (StatusCode::NOT_FOUND, _) => (
            "GitHub 登录暂未开放",
            "请返回首页，或联系站点管理员。",
            "",
        ),
        (StatusCode::TOO_MANY_REQUESTS, _) => (
            "登录请求过多",
            "请稍等一会儿，再从首页登录。",
            "",
        ),
        _ => ("登录服务暂不可用", "请稍后再试。", RETRY),
    };
    include_str!("recovery.html")
        .replace("{{title}}", title)
        .replace("{{message}}", message)
        .replace("{{retry}}", retry)
}

pub(super) fn response(error: ApiError, html: bool, cancelled: bool) -> Response {
    let mut response = if html {
        let mut response = (error.status(), Html(page(&error, cancelled))).into_response();
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
            ),
        );
        response
    } else {
        error.into_response()
    };
    let headers = response.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Accept"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
