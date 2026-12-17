//! Sessions, the optional token gate, CSRF tokens, the Host check and
//! security headers.

use crate::AppState;
use crate::config::ConnConfig;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use std::sync::Arc;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub const COOKIE: &str = "layers_sid";
const MAX_SESSIONS: usize = 1000;
const IDLE_LIMIT: Duration = Duration::from_secs(12 * 3600);

pub struct Session {
    pub csrf: String,
    pub authed: bool,
    /// Connections opened from the login form, private to this session.
    pub manual: Vec<(String, ConnConfig)>,
    pub last_seen: Instant,
    /// Message for the next page: (success, text).
    pub flash: Option<(bool, String)>,
}

impl Session {
    pub(crate) fn new() -> Session {
        Session {
            csrf: random_token(),
            authed: false,
            manual: Vec::new(),
            last_seen: Instant::now(),
            flash: None,
        }
    }
}

/// The session id of the current request, set by [`guard`].
#[derive(Clone)]
pub struct Sid(pub String);

pub fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn eq_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn cookie_sid(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
}

pub fn set_cookie_header(sid: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={sid}; Path=/; HttpOnly; SameSite=Strict"
    ))
    .expect("cookie is ascii")
}

/// Host names allowed in the Host header. Blocks DNS rebinding: a web page
/// on another site that rebinds its name to 127.0.0.1 still sends its own name.
fn host_allowed(allowed: &[String], headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let name = if let Some(rest) = host.strip_prefix('[') {
        // [::1]:port
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    allowed.iter().any(|a| a.eq_ignore_ascii_case(name))
}

/// Runs on every request: Host check, session, token gate, security headers.
pub async fn guard(State(state): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    if let Some(allowed) = &state.allowed_hosts
        && !host_allowed(allowed, req.headers())
    {
        return secure(
            (
                StatusCode::FORBIDDEN,
                "Host not allowed. Start layers with --allow-host <name> to permit it.",
            )
                .into_response(),
            false,
        );
    }

    let path = req.uri().path().to_string();
    let mut new_cookie = None;
    let (sid, authed) = {
        let mut sessions = state.sessions.lock().unwrap();
        let existing = cookie_sid(req.headers()).filter(|s| sessions.contains_key(s));
        let sid = match existing {
            Some(s) => s,
            None => {
                if sessions.len() >= MAX_SESSIONS {
                    let now = Instant::now();
                    sessions.retain(|_, s| now.duration_since(s.last_seen) < IDLE_LIMIT);
                }
                if sessions.len() >= MAX_SESSIONS {
                    return secure(
                        (StatusCode::SERVICE_UNAVAILABLE, "too many sessions").into_response(),
                        false,
                    );
                }
                let s = random_token();
                sessions.insert(s.clone(), Session::new());
                new_cookie = Some(s.clone());
                s
            }
        };
        let session = sessions.get_mut(&sid).expect("session exists");
        session.last_seen = Instant::now();
        (sid, session.authed)
    };

    let open_path = path == "/login" || path.starts_with("/static/");
    let mut resp = if state.token.is_some() && !authed && !open_path {
        Redirect::to("/login").into_response()
    } else {
        req.extensions_mut().insert(Sid(sid));
        next.run(req).await
    };
    if let Some(s) = new_cookie {
        resp.headers_mut()
            .append(header::SET_COOKIE, set_cookie_header(&s));
    }
    let remote_images = state.connections.iter().any(|c| c.show_remote_images);
    secure(resp, remote_images)
}

/// Pages may load images from any host only when a connection has
/// `show_remote_images = true`; otherwise `img-src` stays at this server.
fn secure(mut resp: Response, remote_images: bool) -> Response {
    let h = resp.headers_mut();
    // A response that set its own policy (served images) keeps it.
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        let csp = format!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:{}; \
             connect-src 'self'; \
             form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
            if remote_images { " https: http:" } else { "" }
        );
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&csp).expect("policy is ascii"),
        );
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hm(host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        h
    }

    #[test]
    fn checks_host() {
        let allowed = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
        assert!(host_allowed(&allowed, &hm("localhost:7290")));
        assert!(host_allowed(&allowed, &hm("127.0.0.1:7290")));
        assert!(host_allowed(&allowed, &hm("[::1]:7290")));
        assert!(host_allowed(&allowed, &hm("LOCALHOST")));
        assert!(!host_allowed(&allowed, &hm("evil.example:7290")));
        assert!(!host_allowed(&allowed, &HeaderMap::new()));
    }

    #[test]
    fn compares_secrets() {
        assert!(eq_secret("abc", "abc"));
        assert!(!eq_secret("abc", "abd"));
        assert!(!eq_secret("abc", "abcd"));
    }
}
