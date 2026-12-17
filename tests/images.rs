//! Image previews: the file route and how cells render. Run against SQLite,
//! which needs no server; the route itself does not depend on the engine.

mod common;

use axum::http::StatusCode;
use common::{Client, app_for};
use layers::config::ConnConfig;
use layers::db::{Pool, Scope};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "layers-img-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Resolve /var -> /private/var and the like, so paths compare equal.
        TempDir(dir.canonicalize().unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-fake-png-body";
const JPG: &[u8] = b"\xFF\xD8\xFF\xE0\0\x10JFIF-fake-jpeg-body";

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn url(path: &str) -> String {
    format!(
        "/img/t?{}",
        form_urlencoded::Serializer::new(String::new())
            .append_pair("path", path)
            .finish()
    )
}

/// Layout: `<tmp>/root` is the image root; `<tmp>/outside` is not.
struct Fx {
    _dir: TempDir,
    root: PathBuf,
    outside: PathBuf,
    cfg: ConnConfig,
    pool: Pool,
}

async fn fixture(remote: bool, roots: bool) -> Fx {
    let dir = TempDir::new();
    let root = dir.path("root");
    let outside = dir.path("outside");
    write(&root.join("cat.png"), PNG);
    write(&root.join("sub/dir/dog.jpg"), JPG);
    write(&root.join("with space/é.png"), PNG);
    write(&outside.join("secret.png"), PNG);
    let mut cfg = ConnConfig::sqlite("t", dir.path("app.db"));
    cfg.create = true;
    if roots {
        cfg.image_roots = vec![root.clone()];
    }
    cfg.show_remote_images = remote;
    let pool = Pool::new(&cfg, None);
    let out = pool
        .script(
            &Scope::default(),
            "CREATE TABLE pics (id INTEGER PRIMARY KEY, file TEXT);".into(),
            10,
        )
        .await;
    assert!(out.error.is_none());
    Fx {
        _dir: dir,
        root,
        outside,
        cfg,
        pool,
    }
}

impl Fx {
    async fn insert(&self, values: &[&str]) {
        for v in values {
            let sql = format!(
                "INSERT INTO pics (file) VALUES ('{}')",
                v.replace('\'', "''")
            );
            let out = self.pool.script(&Scope::default(), sql, 10).await;
            assert!(out.error.is_none(), "{:?}", out.error);
        }
    }
    fn client(&self) -> Client {
        Client::new(app_for(&self.cfg, None))
    }
}

async fn assert_404(c: &mut Client, path: &str) {
    let r = c.get(&url(path)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
    assert_eq!(r.body, "Not found", "{path}");
    assert!(
        !r.body.contains("png") && !r.body.contains("root"),
        "{path}"
    );
}

#[tokio::test]
async fn serves_images_from_a_root() {
    let fx = fixture(false, true).await;
    let mut c = fx.client();

    for (path, kind, bytes) in [
        ("cat.png", "image/png", PNG),
        ("sub/dir/dog.jpg", "image/jpeg", JPG),
        ("./sub/../cat.png", "image/png", PNG),
        ("with space/é.png", "image/png", PNG),
    ] {
        let r = c.get(&url(path)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_eq!(r.header("content-type"), Some(kind), "{path}");
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(
            r.header("content-security-policy"),
            Some("default-src 'none'")
        );
        assert!(r.header("cache-control").unwrap().starts_with("private"));
        assert_eq!(r.bytes, bytes, "{path}");
    }

    // An absolute path works when it is inside the root.
    let abs = fx.root.join("cat.png");
    let r = c.get(&url(abs.to_str().unwrap())).await;
    assert_eq!(r.status, StatusCode::OK);

    // The type comes from the content, not the name.
    write(&fx.root.join("really-a-jpeg.png"), JPG);
    let r = c.get(&url("really-a-jpeg.png")).await;
    assert_eq!(r.header("content-type"), Some("image/jpeg"));
}

#[tokio::test]
async fn refuses_everything_else_with_a_bare_404() {
    let fx = fixture(false, true).await;
    let mut c = fx.client();

    // Traversal, plain and percent-encoded (the encoded form arrives decoded).
    assert_404(&mut c, "../outside/secret.png").await;
    assert_404(&mut c, "sub/../../outside/secret.png").await;
    let r = c.get("/img/t?path=..%2foutside%2fsecret.png").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = c.get("/img/t?path=%2e%2e/outside/secret.png").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Absolute path outside the root, and a sibling folder sharing a name prefix.
    assert_404(&mut c, fx.outside.join("secret.png").to_str().unwrap()).await;
    write(&fx.root.with_file_name("root-evil").join("x.png"), PNG);
    assert_404(
        &mut c,
        fx.root
            .with_file_name("root-evil")
            .join("x.png")
            .to_str()
            .unwrap(),
    )
    .await;
    assert_404(&mut c, "/etc/passwd").await;

    // Not an image, whatever the extension says.
    write(&fx.root.join("fake.jpg"), b"just some text, not a picture");
    assert_404(&mut c, "fake.jpg").await;
    write(&fx.root.join("empty.png"), b"");
    assert_404(&mut c, "empty.png").await;
    write(&fx.root.join("notes.txt"), PNG);
    // Content decides, so a real image with an odd name is still served.
    assert_eq!(c.get(&url("notes.txt")).await.status, StatusCode::OK);

    // SVG is never served, with either extension.
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
    write(&fx.root.join("pic.svg"), svg);
    write(&fx.root.join("pic-svg.png"), svg);
    assert_404(&mut c, "pic.svg").await;
    assert_404(&mut c, "pic-svg.png").await;

    // Missing, a directory, empty and odd values.
    assert_404(&mut c, "nope.png").await;
    assert_404(&mut c, "sub").await;
    assert_404(&mut c, "").await;
    assert_404(&mut c, "bad\0name.png").await;
    assert_404(&mut c, &"a/".repeat(5000)).await;
    assert_eq!(c.get("/img/t").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        c.get("/img/nope?path=cat.png").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.get("/img/~abc?path=cat.png").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn refuses_files_over_the_size_limit() {
    let fx = fixture(false, true).await;
    let mut c = fx.client();
    for (name, len, status) in [
        ("exact.png", 20 * 1024 * 1024, StatusCode::OK),
        ("big.png", 20 * 1024 * 1024 + 1, StatusCode::NOT_FOUND),
    ] {
        let file = std::fs::File::create(fx.root.join(name)).unwrap();
        use std::io::Write;
        (&file).write_all(PNG).unwrap();
        file.set_len(len).unwrap();
        let r = c.get(&url(name)).await;
        assert_eq!(r.status, status, "{name}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn follows_symlinks_only_inside_the_root() {
    use std::os::unix::fs::symlink;
    let fx = fixture(false, true).await;
    let mut c = fx.client();
    symlink(fx.outside.join("secret.png"), fx.root.join("escape.png")).unwrap();
    symlink(&fx.outside, fx.root.join("escape-dir")).unwrap();
    symlink(fx.root.join("cat.png"), fx.root.join("alias.png")).unwrap();
    // A link that points outside, a link to a folder outside, and one inside.
    assert_404(&mut c, "escape.png").await;
    assert_404(&mut c, "escape-dir/secret.png").await;
    assert_404(&mut c, fx.root.join("escape.png").to_str().unwrap()).await;
    assert_eq!(c.get(&url("alias.png")).await.status, StatusCode::OK);
}

#[tokio::test]
async fn feature_is_off_without_image_roots() {
    let fx = fixture(false, false).await;
    let mut c = fx.client();
    // Even a perfectly good file, by relative or absolute path.
    write(&fx.outside.join("a.png"), PNG);
    assert_404(&mut c, "cat.png").await;
    assert_404(&mut c, fx.root.join("cat.png").to_str().unwrap()).await;
    assert_404(&mut c, fx.outside.join("a.png").to_str().unwrap()).await;

    // And the pages show no pictures.
    fx.insert(&["cat.png"]).await;
    let r = c.get("/c/t/main/main/pics/data").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        !r.body.contains("class=\"thumb\"") && !r.body.contains("/img/"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn one_connection_cannot_read_another_ones_roots() {
    let fx = fixture(false, true).await;
    let mut plain = ConnConfig::sqlite("plain", fx._dir.path("other.db"));
    plain.create = true;
    let state = layers::AppState::new(
        vec![fx.cfg.clone(), plain],
        None,
        Some(layers::loopback_hosts()),
    );
    let mut c = Client::new(layers::app(state));
    assert_eq!(c.get(&url("cat.png")).await.status, StatusCode::OK);
    let r = c.get("/img/plain?path=cat.png").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn needs_the_token_when_one_is_set() {
    let fx = fixture(false, true).await;
    let mut c = Client::new(app_for(&fx.cfg, Some("s3cret")));
    let r = c.get(&url("cat.png")).await;
    assert_eq!(r.location.as_deref(), Some("/login"));
    assert!(r.bytes.is_empty());
    // Wrong Host header: refused before anything else.
    let req = axum::http::Request::builder()
        .uri(url("cat.png"))
        .header("host", "evil.example")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(c.send(req).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn grid_and_row_page_show_pictures() {
    let fx = fixture(false, true).await;
    fx.insert(&[
        "cat.png",
        "sub/dir/dog.jpg",
        "plain words",
        "drawing.svg",
        "https://example.com/remote.png",
        "with space/é.png",
    ])
    .await;
    let mut c = fx.client();
    let r = c.get("/c/t/main/main/pics/data").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let thumbs = r.body.matches("class=\"thumb\"").count();
    assert_eq!(thumbs, 3, "{}", r.body);
    assert!(r.body.contains("src=\"/img/t?path=cat.png\""), "{}", r.body);
    assert!(r.body.contains("path=sub%2Fdir%2Fdog.jpg"), "{}", r.body);
    assert!(
        r.body.contains("path=with+space%2F%C3%A9.png"),
        "{}",
        r.body
    );
    assert!(r.body.contains("loading=\"lazy\""));
    // The text stays available on hover.
    assert!(r.body.contains("title=\"sub/dir/dog.jpg\""), "{}", r.body);
    // Remote images are off, so that URL is plain text, and no host is allowed.
    assert!(!r.body.contains("src=\"https://example.com"), "{}", r.body);
    let csp = r.header("content-security-policy").unwrap();
    assert!(csp.contains("img-src 'self' data:;"), "{csp}");

    // The thumbnail's own URL works.
    let r = c.get("/img/t?path=cat.png").await;
    assert_eq!(r.status, StatusCode::OK);

    // The row page: a larger preview beside the field.
    let r = c.get("/c/t/main/main/pics/edit?k=1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("class=\"preview\""), "{}", r.body);
    assert!(r.body.contains("/img/t?path=cat.png"), "{}", r.body);
    let r = c.get("/c/t/main/main/pics/edit?k=3").await;
    assert!(!r.body.contains("class=\"preview\""), "{}", r.body);
    let r = c.get("/c/t/main/main/pics/edit?k=4").await;
    assert!(
        !r.body.contains("class=\"preview\""),
        "svg is never previewed"
    );
}

#[tokio::test]
async fn remote_images_only_when_asked() {
    for on in [false, true] {
        // Remote images work without any local root.
        let fx = fixture(on, false).await;
        fx.insert(&[
            "https://example.com/a/b.PNG?w=2",
            "http://h.test/x.gif",
            "ftp://h/x.png",
            "javascript://x/a.png",
        ])
        .await;
        let mut c = fx.client();
        let r = c.get("/c/t/main/main/pics/data").await;
        let csp = r.header("content-security-policy").unwrap();
        if on {
            assert_eq!(r.body.matches("class=\"thumb\"").count(), 2, "{}", r.body);
            assert!(
                r.body.contains("src=\"https://example.com/a/b.PNG?w=2\""),
                "{}",
                r.body
            );
            assert!(r.body.contains("referrerpolicy=\"no-referrer\""));
            assert!(csp.contains("img-src 'self' data: https: http:;"), "{csp}");
            let r = c.get("/c/t/main/main/pics/edit?k=1").await;
            assert!(r.body.contains("class=\"preview\""), "{}", r.body);
        } else {
            assert!(!r.body.contains("class=\"thumb\""), "{}", r.body);
            assert!(!csp.contains("http"), "{csp}");
            let r = c.get("/c/t/main/main/pics/edit?k=1").await;
            assert!(!r.body.contains("class=\"preview\""), "{}", r.body);
        }
        // Remote URLs are never fetched by layers.
        assert_404(&mut c, "https://example.com/a/b.png").await;
    }
}
