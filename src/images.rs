//! Image previews: decide which cell values look like images, and read the
//! local ones safely.
//!
//! Local files are only ever served from the folders in a connection's
//! `image_roots`. Every request is resolved to a canonical path (`..` and
//! symlinks followed) and refused unless that path is inside a canonical root,
//! is a regular file of at most [`MAX_BYTES`], and starts with the magic bytes
//! of a raster image. SVG is never served: it can carry script.

use std::io::Read;
use std::path::{Path, PathBuf};

pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Longest cell value looked at; real paths and URLs are far shorter.
const MAX_VALUE: usize = 2048;
const EXTENSIONS: [&str; 8] = ["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "jfif"];

/// The image type of a file's first bytes, as a content type.
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else if head.len() >= 12
        && &head[4..8] == b"ftyp"
        && (&head[8..12] == b"avif" || &head[8..12] == b"avis")
    {
        Some("image/avif")
    } else if head.len() >= 18
        && head.starts_with(b"BM")
        && matches!(
            u32::from_le_bytes([head[14], head[15], head[16], head[17]]),
            12 | 40 | 52 | 56 | 64 | 108 | 124
        )
    {
        Some("image/bmp")
    } else {
        None
    }
}

fn plain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_VALUE
        && !value.contains(['\0', '\n', '\r'])
        && value == value.trim()
}

/// `http://` or `https://` followed by a host.
pub fn is_remote(value: &str) -> bool {
    plain(value)
        && !value.contains(char::is_whitespace)
        && (value.starts_with("http://") || value.starts_with("https://"))
        && value.split("://").nth(1).is_some_and(|r| !r.is_empty())
}

/// Does the text end in an image file extension? A query or fragment after a
/// URL is ignored. SVG is not one of them.
pub fn has_image_ext(value: &str) -> bool {
    let path = value.split(['?', '#']).next().unwrap_or("");
    path.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.contains('/')
            && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

/// How a cell value should be shown, if it is a picture.
#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    /// A file under an image root, served by layers.
    Local,
    /// An `http(s)` URL the browser fetches itself.
    Remote,
}

pub fn classify(roots: &[PathBuf], remote: bool, value: &str) -> Option<Kind> {
    if !has_image_ext(value) || !plain(value) {
        return None;
    }
    if is_remote(value) {
        return remote.then_some(Kind::Remote);
    }
    // Other schemes (data:, file:, javascript:) are never local paths.
    if value.contains("://") || value.starts_with("data:") {
        return None;
    }
    (!roots.is_empty()).then_some(Kind::Local)
}

/// Resolve a cell value to a file inside one of the roots.
fn resolve(roots: &[PathBuf], value: &str) -> Option<PathBuf> {
    if !plain(value) {
        return None;
    }
    let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    let given = Path::new(value);
    let candidates: Vec<PathBuf> = if given.is_absolute() {
        vec![given.to_path_buf()]
    } else {
        roots.iter().map(|r| r.join(given)).collect()
    };
    candidates
        .into_iter()
        .filter_map(|c| c.canonicalize().ok())
        .find(|c| roots.iter().any(|r| c.starts_with(r)))
}

/// Read the image a cell value names. `None` for every kind of failure, so the
/// caller cannot tell a missing file from a refused one.
pub fn load(roots: &[PathBuf], value: &str) -> Option<(&'static str, Vec<u8>)> {
    let path = resolve(roots, value)?;
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut head = Vec::new();
    (&mut file).take(32).read_to_end(&mut head).ok()?;
    let kind = sniff(&head)?;
    let mut body = head;
    // The size can change after the check above; stop at the limit anyway.
    (&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut body)
        .ok()?;
    (body.len() as u64 <= MAX_BYTES).then_some((kind, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_types() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"\0\0\0\x1cftypavif\0\0\0\0"), Some("image/avif"));
        let mut bmp = b"BM\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        bmp.extend_from_slice(&40u32.to_le_bytes());
        assert_eq!(sniff(&bmp), Some("image/bmp"));
        assert_eq!(sniff(b"BM is not a bitmap"), None);
        assert_eq!(sniff(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), None);
        assert_eq!(sniff(b"<?xml version='1.0'?><svg/>"), None);
        assert_eq!(sniff(b"hello"), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn recognises_extensions() {
        for ok in [
            "a.png",
            "dir/a.JPG",
            "x.jpeg",
            "https://h/p.webp?w=3#x",
            ".hidden/a.gif",
        ] {
            assert!(has_image_ext(ok), "{ok}");
        }
        for bad in [
            "a.svg",
            "a.png.txt",
            "png",
            ".png",
            "https://h/a.svg?x=.png",
            "a.png/b",
            "",
        ] {
            assert!(!has_image_ext(bad), "{bad}");
        }
    }

    #[test]
    fn classifies_values() {
        let roots = [PathBuf::from("/tmp")];
        assert_eq!(classify(&roots, false, "a/b.png"), Some(Kind::Local));
        assert_eq!(classify(&[], false, "a/b.png"), None);
        assert_eq!(classify(&roots, false, "https://h/b.png"), None);
        assert_eq!(classify(&[], true, "https://h/b.png"), Some(Kind::Remote));
        assert_eq!(classify(&roots, true, "http://h/b.png"), Some(Kind::Remote));
        assert_eq!(classify(&roots, true, "javascript://x/b.png"), None);
        assert_eq!(classify(&roots, true, "file:///etc/b.png"), None);
        assert_eq!(classify(&roots, true, "a b\n.png"), None);
    }
}
