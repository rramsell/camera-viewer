use std::net::SocketAddr;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::devices::{self, Device};
use crate::pages;
use crate::AppState;

/// Browsers accept the `__Host-` prefix only from this exact host over HTTPS, so
/// another machine in the tailnet cannot plant a cookie with this name.
const COOKIE: &str = "__Host-session";
const LOGIN_HTML: &str = include_str!("../web/login.html");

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

/// What to call the device that sent a request, when remembering what it asked for.
pub fn device_id(headers: &HeaderMap) -> String {
    cookie_token(headers).map_or(String::new(), |token| devices::id_of(&token))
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
pub fn same_secret(given: &str, expected: &str) -> bool {
    let key = hmac::Key::generate(hmac::HMAC_SHA256, &ring::rand::SystemRandom::new())
        .expect("the operating system's random number generator is available");
    let tag = hmac::sign(&key, expected.as_bytes());
    hmac::verify(&key, given.as_bytes(), tag.as_ref()).is_ok()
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

/// Notes whether a connection is used by someone who is signed in, and closes it after the
/// answer if not, so that strangers hold none. Behind Tailscale Serve that is safe: it is
/// told, and opens another one for the next request, whoever sends that.
pub async fn make_way(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let signed_in = is_authed(&state, req.headers());
    if let Some(ConnectInfo(from)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        state.connections.used(*from, signed_in);
    }
    let mut resp = next.run(req).await;
    if !signed_in {
        resp.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    resp
}

/// How long someone who is not signed in may take to send a form. It is one packet, and
/// this is enough for a phone with a poor connection to send it four times.
const STRANGERS_BODY: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 8_000 });

/// Reads what someone who is not signed in sends before anything else looks at it, so
/// that a body that trickles in cannot hold a connection for long.
pub async fn hurry_strangers(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD) || is_authed(&state, req.headers()) {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    match tokio::time::timeout(STRANGERS_BODY, to_bytes(body, pages::MAX_BODY)).await {
        Ok(Ok(body)) => next.run(Request::from_parts(parts, Body::from(body))).await,
        Ok(Err(_)) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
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
    pages::with_version(LOGIN_HTML).replace("{{error}}", error)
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
    pages::page(&login_html(""))
}

pub async fn login_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    // Taken before checking, so guesses sent in parallel cannot slip past the limit.
    if !state.sign_ins.take() {
        let body = login_html(
            "<p class=\"err\" role=\"alert\">Too many wrong passwords. Wait a minute, then try again.</p>",
        );
        let retry = [(header::RETRY_AFTER, "60")];
        return (StatusCode::TOO_MANY_REQUESTS, retry, Html(body)).into_response();
    }
    if !same_secret(&form.password, &state.cfg.ui_password) {
        eprintln!("sign-in failed: wrong password");
        let body = login_html("<p class=\"err\" role=\"alert\">That password isn’t right.</p>");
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
    let token = cookie_token(&headers);
    let was_in = token.is_some_and(|token| state.devices.remove_token(&token));
    let to = if was_in && !state.devices.saved().await {
        "/login?unsaved"
    } else {
        "/login"
    };
    let mut resp = Redirect::to(to).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "__Host-session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    );
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    password: String,
}

/// The answer when a change was made but could not be written to disk, so that it may be
/// undone when the program starts again.
pub fn not_saved() -> Response {
    let error = Json(json!({ "error": "not_saved" }));
    (StatusCode::INTERNAL_SERVER_ERROR, error).into_response()
}

/// Takes the web password again, for changes that `recently_proved` guards. Each device
/// has its own limit: nobody who is guessing elsewhere can keep the owner from signing
/// out a lost phone.
pub async fn prove_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Proof>, JsonRejection>,
) -> Response {
    let refuse = |status: StatusCode, error| (status, Json(json!({ "error": error })));
    let Some((token, Json(proof))) = cookie_token(&headers).zip(body.ok()) else {
        return refuse(StatusCode::BAD_REQUEST, "bad_request").into_response();
    };
    let Some(guesses) = state.devices.guesses(&token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !guesses.take() {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "wait").into_response();
    }
    if !same_secret(&proof.password, &state.cfg.ui_password) {
        eprintln!("password for a change: wrong");
        return refuse(StatusCode::FORBIDDEN, "wrong_password").into_response();
    }
    guesses.give_back();
    state.devices.prove(&token);
    StatusCode::NO_CONTENT.into_response()
}

/// Lets a change go on only if the web password was entered on this device in the last
/// ten minutes, so that a phone left lying around can't be used for it.
pub fn recently_proved(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if cookie_token(headers).is_some_and(|token| state.devices.proved(&token)) {
        return Ok(());
    }
    let error = Json(json!({ "error": "password_needed" }));
    Err((StatusCode::FORBIDDEN, error).into_response())
}

#[derive(Serialize)]
struct DeviceReply {
    id: String,
    label: String,
    /// Seconds since 1970.
    created: u64,
    last: u64,
    trusted: bool,
    me: bool,
}

/// The signed-in devices, for the Admin view.
pub async fn devices_list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let token = cookie_token(&headers);
    let list = state.devices.list(token.as_deref()).into_iter();
    let reply = |(id, d, me): (String, Device, bool)| DeviceReply {
        id,
        label: d.label,
        created: d.created,
        last: d.last_seen,
        trusted: d.trusted,
        me,
    };
    Json(list.map(reply).collect::<Vec<_>>()).into_response()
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
    if let Err(refusal) = recently_proved(&state, &headers) {
        return refusal;
    }
    if form.others.is_some() {
        state.devices.remove_others(&token);
    } else if let Some(id) = form.id {
        state.devices.remove_id(&id);
    }
    if !state.devices.saved().await {
        return not_saved();
    }
    Redirect::to("/admin").into_response()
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
        assert!(same_secret("secret", "secret"));
        assert!(!same_secret("secret", "secreT"));
        assert!(!same_secret("secret", "secret!"));
        assert!(!same_secret("", "secret"));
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
