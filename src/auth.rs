use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use ring::hmac;
use serde::Deserialize;

use crate::devices::{self, Device};
use crate::limit::Limiter;
use crate::pages::json_str;
use crate::AppState;

/// Browsers accept the `__Host-` prefix only from this exact host over HTTPS, so
/// another machine in the tailnet cannot plant a cookie with this name.
const COOKIE: &str = "__Host-session";
const LOGIN_HTML: &str = include_str!("../web/login.html");
const DEVICES_HTML: &str = include_str!("../web/devices.html");

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .expect("the operating system's random number generator is available");
    devices::hex(&bytes)
}

/// Over HTTP/2, which Tailscale Serve uses, each cookie may be in its own header.
fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| part.trim().strip_prefix(COOKIE)?.strip_prefix('='))
        .map(str::to_string)
}

pub fn current_device(state: &AppState, headers: &HeaderMap) -> Option<(String, Device)> {
    let token = cookie_token(headers)?;
    let device = state.devices.check(&token)?;
    Some((token, device))
}

pub fn is_authed(state: &AppState, headers: &HeaderMap) -> bool {
    current_device(state, headers).is_some()
}

/// Trusted devices get a persistent cookie; others get one that ends with the browser session.
pub fn session_cookie(token: &str, trusted: bool) -> HeaderValue {
    let max_age = if trusted {
        format!("; Max-Age={}", devices::TRUSTED_SECS)
    } else {
        String::new()
    };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; HttpOnly; Secure; SameSite=Lax; Path=/{max_age}"
    ))
    .expect("cookie is valid ASCII")
}

/// Compares in constant time, whatever the lengths, by comparing MACs under a one-off key.
fn password_matches(given: &str, expected: &str) -> bool {
    let key = hmac::Key::generate(hmac::HMAC_SHA256, &ring::rand::SystemRandom::new())
        .expect("the operating system's random number generator is available");
    let tag = hmac::sign(&key, expected.as_bytes());
    hmac::verify(&key, given.as_bytes(), tag.as_ref()).is_ok()
}

/// Ten wrong passwords at once, then two a minute, across all clients together.
/// Devices already signed in are not affected when it runs out.
pub fn sign_in_limiter() -> Limiter {
    Limiter::new(10, Duration::from_secs(30))
}

/// Whether the request's `Origin` is this site. Browsers send it on every POST
/// and WebSocket handshake. Other machines in a tailnet are "same-site", so the
/// cookie's `SameSite` attribute alone does not keep their pages out.
fn origin_is_own(headers: &HeaderMap, uri: &Uri) -> bool {
    let host = uri
        .authority()
        .map(Authority::as_str)
        .or_else(|| headers.get(header::HOST)?.to_str().ok());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|o| o.to_str().ok()?.strip_prefix("https://"));
    matches!((origin, host), (Some(o), Some(h)) if o.eq_ignore_ascii_case(h))
}

/// Refuses requests from other sites that could change something or open a stream.
pub async fn same_origin(req: Request, next: Next) -> Response {
    let read_only = matches!(*req.method(), Method::GET | Method::HEAD);
    let websocket = req.headers().contains_key(header::UPGRADE);
    if (!read_only || websocket) && !origin_is_own(req.headers(), req.uri()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

/// For the JSON API: a page's script needs a status, not a redirect to sign in, and
/// nothing may keep a copy of the answers.
pub async fn api(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let mut resp = if is_authed(&state, req.headers()) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    };
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn login_html(error: &str) -> String {
    LOGIN_HTML.replace("{{error}}", error)
}

#[derive(Deserialize)]
pub struct LoginForm {
    password: String,
    remember: Option<String>,
}

pub async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if is_authed(&state, &headers) {
        return Redirect::to("/").into_response();
    }
    Html(login_html("")).into_response()
}

pub async fn login_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    // Taken before checking, so guesses sent in parallel cannot slip past the limit.
    if !state.sign_ins.take() {
        let body = login_html(
            "<p class=\"err\">Too many wrong passwords. Wait a minute, then try again.</p>",
        );
        let retry = [(header::RETRY_AFTER, "60")];
        return (StatusCode::TOO_MANY_REQUESTS, retry, Html(body)).into_response();
    }
    if !password_matches(&form.password, &state.cfg.ui_password) {
        eprintln!("sign-in failed: wrong password");
        let body = login_html("<p class=\"err\">That password isn’t right.</p>");
        return (StatusCode::UNAUTHORIZED, Html(body)).into_response();
    }
    state.sign_ins.give_back();

    let token = new_token();
    let trusted = form.remember.is_some();
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let label = devices::label_from_user_agent(user_agent);
    eprintln!("signed in: {label} (trusted: {trusted})");
    state.devices.add(&token, label, trusted);

    let mut resp = Redirect::to("/").into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, session_cookie(&token, trusted));
    resp
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_token(&headers) {
        state.devices.remove_token(&token);
    }
    let mut resp = Redirect::to("/login").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "__Host-session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    );
    resp
}

pub async fn devices_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some((token, _)) = current_device(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let list = state
        .devices
        .list(Some(&token))
        .into_iter()
        .map(|(id, d, this_device)| {
            format!(
                r#"{{"id":{},"label":{},"created":{},"last":{},"trusted":{},"me":{}}}"#,
                json_str(&id),
                json_str(&d.label),
                d.created,
                d.last_seen,
                d.trusted,
                this_device
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(DEVICES_HTML.replace("{{devices}}", &list)),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct RemoveForm {
    id: Option<String>,
    others: Option<String>,
}

pub async fn devices_remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<RemoveForm>,
) -> Response {
    let Some((token, _)) = current_device(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if form.others.is_some() {
        state.devices.remove_others(&token);
    } else if let Some(id) = form.id {
        state.devices.remove_id(&id);
    }
    Redirect::to("/devices").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookies(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(value).unwrap());
        h
    }

    #[test]
    fn finds_session_cookie() {
        assert_eq!(
            cookie_token(&cookies("__Host-session=abc")).as_deref(),
            Some("abc")
        );
        assert_eq!(
            cookie_token(&cookies("theme=dark; __Host-session=abc; other=1")).as_deref(),
            Some("abc")
        );
        assert_eq!(cookie_token(&cookies("__Host-sessionx=abc")), None);
        assert_eq!(cookie_token(&cookies("session=abc")), None);
        assert_eq!(cookie_token(&HeaderMap::new()), None);

        let mut split = cookies("session=old");
        split.append(
            header::COOKIE,
            HeaderValue::from_static("__Host-session=abc"),
        );
        assert_eq!(cookie_token(&split).as_deref(), Some("abc"));
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn password_comparison() {
        assert!(password_matches("secret", "secret"));
        assert!(!password_matches("secret", "secreT"));
        assert!(!password_matches("secret", "secret!"));
        assert!(!password_matches("", "secret"));
    }

    #[test]
    fn only_this_sites_origin_is_accepted() {
        let ok = |origin: Option<&'static str>, host: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_static(host));
            if let Some(o) = origin {
                h.insert(header::ORIGIN, HeaderValue::from_static(o));
            }
            origin_is_own(&h, &Uri::from_static("/login"))
        };
        let host = "cam.example.ts.net";
        assert!(ok(Some("https://cam.example.ts.net"), host));
        assert!(ok(Some("https://localhost:47654"), "localhost:47654"));
        assert!(!ok(Some("https://other.example.ts.net"), host));
        assert!(!ok(Some("https://cam.example.ts.net:8443"), host));
        assert!(!ok(Some("https://cam.example.ts.net.evil.example"), host));
        assert!(!ok(Some("http://cam.example.ts.net"), host));
        assert!(!ok(Some("null"), host));
        assert!(!ok(None, host));
    }

    #[test]
    fn cookie_lifetime_depends_on_trust() {
        let trusted = session_cookie("t", true);
        assert!(trusted
            .to_str()
            .unwrap()
            .ends_with(&format!("Max-Age={}", devices::TRUSTED_SECS)));
        let session = session_cookie("t", false);
        assert_eq!(
            session.to_str().unwrap(),
            "__Host-session=t; HttpOnly; Secure; SameSite=Lax; Path=/"
        );
    }
}
