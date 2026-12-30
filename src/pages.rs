use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::Duration;

use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};

use crate::cameras::Names;
use crate::config::Config;
use crate::devices::hex;
use crate::{auth, AppState};

/// Nothing that a page sends is longer.
pub const MAX_BODY: usize = 4096;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const INDEX_HTML: &str = include_str!("../web/index.html");

/// Embeds the page's scripts and styles.
macro_rules! statics {
    ($($file:literal),+ $(,)?) => {
        const STATICS: &[(&str, &str)] = &[$(($file, include_str!(concat!("../web/", $file)))),+];
    };
}
statics!(
    "admin.js",
    "app.css",
    "app.js",
    "ask.js",
    "calendar.js",
    "dom.js",
    "health.js",
    "live.js",
    "login.js",
    "playback.js",
    "player.js",
    "recordings.js",
    "saves.js",
    "saving.js",
    "time.js",
    "timeline.js",
    "trim.js",
);

/// Only this site's own files run or load, so that even a flaw that lets someone put
/// markup in a page cannot run a script or send anything elsewhere.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; \
    style-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; connect-src 'self'; \
    manifest-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";
const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");
const ICON_192: &[u8] = include_bytes!("../assets/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../assets/icon-512.png");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("../assets/apple-touch-icon.png");

const MANIFEST: &str = r##"{
  "name": "Home Cameras",
  "short_name": "Cameras",
  "id": "/",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "orientation": "any",
  "background_color": "#0e0f11",
  "theme_color": "#0e0f11",
  "icons": [
    {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"}
  ]
}"##;

pub async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some((token, device)) = auth::current_device(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let mut resp = page(&index_html(&state.cfg, &state.names));
    if device.trusted {
        resp.headers_mut()
            .insert(header::SET_COOKIE, auth::session_cookie(&token, true));
    }
    resp
}

/// An HTML page that no cache may keep.
pub fn page(body: &str) -> Response {
    let headers = [(header::CACHE_CONTROL, "no-store")];
    (headers, Html(body.to_string())).into_response()
}

/// The one page behind every view, with the camera list filled in.
fn index_html(cfg: &Config, names: &Names) -> String {
    let cameras = cfg
        .cameras
        .iter()
        .map(|&c| format!(r#"{{"id":{c},"name":{}}}"#, json_str(&names.get(c))))
        .collect::<Vec<_>>()
        .join(",");
    let config = format!(
        r#"{{"cameras":[{cameras}],"codec":{}}}"#,
        json_str(&cfg.codec)
    );
    with_version(INDEX_HTML).replace("{{config}}", &config)
}

/// Changes whenever a script or style does, so browsers can keep them for good and
/// still never mix two releases.
pub fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let all: String = STATICS.iter().map(|(_, text)| *text).collect();
        let digest = ring::digest::digest(&ring::digest::SHA256, all.as_bytes());
        hex(&digest.as_ref()[..6])
    })
}

pub fn with_version(html: &str) -> String {
    html.replace("{{version}}", version())
}

pub async fn static_file(Path((asked, file)): Path<(String, String)>) -> Response {
    let Some((name, text)) = STATICS.iter().find(|(name, _)| *name == file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let is_css = std::path::Path::new(name)
        .extension()
        .is_some_and(|e| e == "css");
    let content_type = if is_css {
        "text/css; charset=utf-8"
    } else {
        "text/javascript; charset=utf-8"
    };
    let cache = if asked == version() {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    let headers = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, cache),
    ];
    (headers, *text).into_response()
}

pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        // Not `no-referrer`: with that, browsers send `Origin: null` with this site's
        // own forms, and `same_origin` would refuse them. Other sites get nothing.
        (header::REFERRER_POLICY, "same-origin"),
        // Other machines in a tailnet are "same-site", so their pages could otherwise
        // show a camera's picture to someone who is signed in here.
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    resp
}

/// Lets the page report playback errors to the server log.
pub async fn client_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> StatusCode {
    if !auth::is_authed(&state, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    eprintln!("browser: {}", one_line(&body));
    StatusCode::NO_CONTENT
}

/// Control characters, the marks that reorder text, and the two that some viewers take
/// for the end of a line.
pub fn harmful(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The start of a text from outside, unable to forge or hide lines in the log.
pub fn one_line(text: &str) -> String {
    let safe = text.chars().map(|c| if harmful(c) { ' ' } else { c });
    safe.take(500).collect()
}

/// Bounds how long a request may take, including one whose body trickles in.
/// Video is unaffected: a WebSocket upgrade is answered at once.
pub async fn time_limit(req: Request, next: Next) -> Response {
    tokio::time::timeout(REQUEST_TIMEOUT, next.run(req))
        .await
        .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response())
}

fn asset(content_type: &'static str, bytes: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=604800"),
        ],
        bytes,
    )
        .into_response()
}

pub async fn manifest() -> Response {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        MANIFEST,
    )
        .into_response()
}

pub async fn icon_svg() -> Response {
    asset("image/svg+xml", ICON_SVG)
}

pub async fn icon_192() -> Response {
    asset("image/png", ICON_192)
}

pub async fn icon_512() -> Response {
    asset("image/png", ICON_512)
}

pub async fn apple_touch_icon() -> Response {
    asset("image/png", APPLE_TOUCH_ICON)
}

/// Encodes `s` as a JSON string that is also safe to embed in a `<script>` block.
pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_script_and_style_is_embedded() {
        let dir = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/web")).unwrap();
        let mut files: Vec<String> = dir
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|f| !f.ends_with(".html"))
            .collect();
        files.sort();
        let embedded: Vec<&str> = STATICS.iter().map(|(name, _)| *name).collect();
        assert_eq!(embedded, files);
    }

    /// Names and errors come from outside, so scripts may only add them as text.
    #[test]
    fn no_script_turns_text_into_markup_or_code() {
        for (name, content) in STATICS.iter().filter(|(name, _)| name.ends_with(".js")) {
            for way in [
                "innerHTML",
                "outerHTML",
                "insertAdjacentHTML",
                "document.write",
                "createContextualFragment",
                "DOMParser",
                "setHTML",
                "srcdoc",
                "eval(",
                "new Function",
            ] {
                assert!(!content.contains(way), "{way} in {name}");
            }
        }
    }

    #[test]
    fn camera_names_cannot_end_the_config_block() {
        let cfg = Config::from_lookup(|k| match k {
            "NAMES" => Some("1=</script><script>alert(1)</script>".into()),
            "DATA_DIR" => std::env::temp_dir().to_str().map(Into::into),
            _ => None,
        });
        let html = index_html(&cfg, &Names::load(&cfg));
        assert!(!html.contains("alert(1)</script>"));
        assert!(!html.contains("{{"), "everything is filled in");
        let start = html.find(r#"id="config">"#).unwrap() + r#"id="config">"#.len();
        let end = start + html[start..].find("</script>").unwrap();
        let config: serde_json::Value = serde_json::from_str(&html[start..end]).unwrap();
        assert_eq!(
            config["cameras"][0]["name"],
            "</script><script>alert(1)</script>"
        );
    }

    #[test]
    fn text_from_outside_stays_on_one_line_of_the_log() {
        let forged = "oops\r\nlogin ok\u{1b}[2K\u{85}\u{2028}\u{202e}gnp.exe\tend\0";
        let line = one_line(forged);
        assert_eq!(line, "oops  login ok [2K   gnp.exe end ");
        assert_eq!(one_line("Café 🎥: stalled"), "Café 🎥: stalled");
        assert_eq!(one_line(&"\n".repeat(5000)).len(), 500);
    }

    #[test]
    fn plain_text() {
        assert_eq!(json_str("Garage"), r#""Garage""#);
        assert_eq!(json_str(""), r#""""#);
    }

    #[test]
    fn escapes_quotes_and_backslashes() {
        assert_eq!(json_str(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn safe_inside_script_block() {
        let out = json_str("</script><b>&");
        assert!(!out.contains('<') && !out.contains('>') && !out.contains('&'));
        assert_eq!(out, r#""\u003c/script\u003e\u003cb\u003e\u0026""#);
    }

    #[test]
    fn control_characters() {
        assert_eq!(json_str("a\nb\t\u{1}"), r#""a\u000ab\u0009\u0001""#);
    }

    #[test]
    fn round_trips_through_a_json_parser() {
        for s in [
            "Café 🎥",
            "quote \" and \\ slash",
            "</script>",
            "\u{7f}\u{1f}\n",
            "1=Garage,2=Garden",
        ] {
            let parsed: String = serde_json::from_str(&json_str(s)).unwrap();
            assert_eq!(parsed, s);
        }
    }
}
