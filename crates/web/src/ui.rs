//! The browser UI: static files compiled into the binary (no build step,
//! no CDN), plus the security headers every response carries.
//!
//! The UI is plain HTML, CSS and JavaScript under `crates/web/ui/`. It only
//! talks to `/api/v1`, so anything it does can also be done with a token.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// The UI script, served as one file (one URL and one content hash, see
/// [`bodies`]) but kept as a file per part of the UI under `ui/js/`, in
/// order: they share one scope, so a later part can use what an earlier one
/// declares, and code that runs at load may only use what comes before it.
/// There is still no build step: this is plain concatenation.
const APP_JS: &str = concat!(
    "// Scanner web UI. Plain JavaScript, no build step: it talks only to /api/v1\n",
    "// and the /api/v1/live WebSocket. Text from the server is always set with\n",
    "// textContent, never parsed as HTML.\n",
    "'use strict';\n\n(() => {\n",
    include_str!("../ui/js/01-core.js"),
    include_str!("../ui/js/02-socket.js"),
    include_str!("../ui/js/03-listen.js"),
    include_str!("../ui/js/04-onair.js"),
    include_str!("../ui/js/05-player.js"),
    include_str!("../ui/js/06-views.js"),
    include_str!("../ui/js/07-live.js"),
    include_str!("../ui/js/08-timeline.js"),
    include_str!("../ui/js/09-recordings.js"),
    include_str!("../ui/js/09-qsos.js"),
    include_str!("../ui/js/09-nets.js"),
    include_str!("../ui/js/09-sites.js"),
    include_str!("../ui/js/10-data.js"),
    include_str!("../ui/js/10-packets.js"),
    include_str!("../ui/js/11-channels.js"),
    include_str!("../ui/js/11-node.js"),
    include_str!("../ui/js/12-account.js"),
    include_str!("../ui/js/12-admin.js"),
    include_str!("../ui/js/12-help.js"),
    include_str!("../ui/js/13-main.js"),
    "})();\n",
);

struct Asset {
    path: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

const ASSETS: &[Asset] = &[
    Asset {
        path: "/",
        content_type: "text/html; charset=utf-8",
        body: include_bytes!("../ui/index.html"),
    },
    Asset {
        path: "/assets/app.js",
        content_type: "text/javascript; charset=utf-8",
        body: APP_JS.as_bytes(),
    },
    Asset {
        path: "/assets/app.css",
        content_type: "text/css; charset=utf-8",
        body: include_bytes!("../ui/app.css"),
    },
    Asset {
        path: "/assets/icon.svg",
        content_type: "image/svg+xml",
        body: include_bytes!("../ui/icon.svg"),
    },
];

/// Paths the UI is served at.
pub fn paths() -> impl Iterator<Item = &'static str> {
    ASSETS.iter().map(|a| a.path)
}

/// Short content hash of a body, used both as its ETag and as the `?v=`
/// version in the URLs `index.html` links to.
fn hash(body: &[u8]) -> String {
    let d = Sha256::digest(body);
    d[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Each file's `?v=` version: the hash of its embedded content.
fn versions() -> &'static [String] {
    static V: OnceLock<Vec<String>> = OnceLock::new();
    V.get_or_init(|| ASSETS.iter().map(|a| hash(a.body)).collect())
}

/// Bodies as served. `index.html` is rewritten once so every link to an
/// asset carries that asset's content hash (`/assets/app.js?v=…`): a
/// deploy that changes a file changes its URL, so neither a browser nor
/// Cloudflare can hand back the old copy.
fn bodies() -> &'static [Vec<u8>] {
    static BODIES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    BODIES.get_or_init(|| {
        ASSETS
            .iter()
            .map(|a| {
                if a.path != "/" {
                    return a.body.to_vec();
                }
                let mut html = String::from_utf8(a.body.to_vec()).expect("index.html is UTF-8");
                for (other, v) in ASSETS.iter().zip(versions()).filter(|(o, _)| o.path != "/") {
                    let quoted = format!("\"{}\"", other.path);
                    let versioned = format!("\"{}?v={v}\"", other.path);
                    html = html.replace(&quoted, &versioned);
                }
                html.into_bytes()
            })
            .collect()
    })
}

fn etags() -> &'static [String] {
    static TAGS: OnceLock<Vec<String>> = OnceLock::new();
    TAGS.get_or_init(|| {
        bodies()
            .iter()
            .map(|b| format!("\"{}\"", hash(b)))
            .collect()
    })
}

/// One year: the most any cache honours, for URLs whose content can't change.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Serve one embedded file.
///
/// A request whose `?v=` matches the file's current hash gets a one-year
/// immutable lifetime, so repeat visits cost nothing on the metered uplink.
/// Everything else, `index.html` above all, is `no-cache`: revalidated each
/// time and answered `304 Not Modified` while unchanged. Cloudflare adds a
/// 4-hour browser lifetime to `.js`/`.css` responses below that, which is
/// why the bare asset URLs went stale after a deploy and why `index.html`
/// links only to versioned ones.
pub async fn asset(uri: axum::http::Uri, headers: HeaderMap) -> Response {
    let Some(i) = ASSETS.iter().position(|a| a.path == uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let a = &ASSETS[i];
    let tag = &etags()[i];
    let versioned = a.path != "/"
        && uri.query().is_some_and(|q| {
            q.split('&')
                .any(|kv| kv.strip_prefix("v=") == Some(versions()[i].as_str()))
        });
    let mut h = HeaderMap::new();
    h.insert(header::ETAG, HeaderValue::from_str(tag).expect("ascii"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if versioned { IMMUTABLE } else { "no-cache" }),
    );
    // Weak comparison (RFC 9110 13.1.2): Cloudflare marks the tag weak
    // (`W/"…"`) when it compresses, and browsers send that back.
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(|t| t.trim())
                .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == tag)
        });
    if matches {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(a.content_type),
    );
    (StatusCode::OK, h, bodies()[i].as_slice()).into_response()
}

/// `index.html` again, for the pages of another site (`/site/<name>/`): the
/// script reads which one from the address.
pub async fn site_page(headers: HeaderMap) -> Response {
    asset(axum::http::Uri::from_static("/"), headers).await
}

/// Content Security Policy: only this origin's own scripts, styles, media
/// and connections; no inline script, no framing.
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
    img-src 'self' data:; media-src 'self'; connect-src 'self'; object-src 'none'; \
    base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// [`CSP`], and with `turnstile` also Cloudflare's script and the frame it
/// opens (see [`crate::turnstile`]).
pub fn csp(turnstile: bool) -> HeaderValue {
    if !turnstile {
        return HeaderValue::from_static(CSP);
    }
    let theirs = "https://challenges.cloudflare.com";
    let own = "script-src 'self'";
    let csp = CSP.replace(own, &format!("{own} {theirs}; frame-src {theirs}"));
    HeaderValue::from_str(&csp).expect("ascii")
}

/// Adds the security headers to every response.
pub async fn security_headers(
    State(csp): State<HeaderValue>,
    req: Request,
    next: Next,
) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY, csp);
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    resp
}
