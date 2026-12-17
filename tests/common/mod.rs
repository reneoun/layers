//! Helpers shared by the integration tests: an in-process client for the app.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use layers::config::ConnConfig;
use tower::ServiceExt;

pub struct Client {
    pub app: axum::Router,
    pub cookie: Option<String>,
    pub csrf: String,
}

pub struct Resp {
    pub status: StatusCode,
    pub location: Option<String>,
    pub body: String,
    pub bytes: Vec<u8>,
    pub headers: axum::http::HeaderMap,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

impl Client {
    pub fn new(app: axum::Router) -> Client {
        Client {
            app,
            cookie: None,
            csrf: String::new(),
        }
    }

    pub async fn send(&mut self, req: Request<Body>) -> Resp {
        let resp = self.app.clone().oneshot(req).await.unwrap();
        if let Some(c) = resp.headers().get(header::SET_COOKIE) {
            let c = c.to_str().unwrap();
            let kv = c.split(';').next().unwrap().to_string();
            self.cookie = Some(kv);
        }
        let status = resp.status();
        let headers = resp.headers().clone();
        let location = resp
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&bytes).into_owned();
        if let Some(c) = regex::Regex::new(r#"name="_csrf" value="([0-9a-f]+)""#)
            .unwrap()
            .captures(&body)
        {
            self.csrf = c[1].to_string();
        }
        Resp {
            status,
            location,
            body,
            bytes: bytes.to_vec(),
            headers,
        }
    }

    pub fn req(&self, method: &str, uri: &str) -> axum::http::request::Builder {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "localhost:7290");
        if let Some(c) = &self.cookie {
            b = b.header(header::COOKIE, c);
        }
        b
    }

    pub async fn get(&mut self, uri: &str) -> Resp {
        let r = self.req("GET", uri).body(Body::empty()).unwrap();
        self.send(r).await
    }

    /// POST a form; the CSRF token is added unless `with_csrf` is false.
    pub async fn post(&mut self, uri: &str, pairs: &[(&str, &str)], with_csrf: bool) -> Resp {
        let mut s = form_urlencoded::Serializer::new(String::new());
        if with_csrf {
            s.append_pair("_csrf", &self.csrf.clone());
        }
        for (k, v) in pairs {
            s.append_pair(k, v);
        }
        let r = self
            .req("POST", uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(s.finish()))
            .unwrap();
        self.send(r).await
    }
}

pub fn app_for(cfg: &ConnConfig, token: Option<&str>) -> axum::Router {
    let state = layers::AppState::new(
        vec![cfg.clone()],
        token.map(str::to_string),
        Some(layers::loopback_hosts()),
    );
    layers::app(state)
}
