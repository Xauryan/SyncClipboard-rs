//! Clipboard file lists use local file URIs only. When both formats are
//! present prefer the GNOME operation, so CUT can never fall through to text.
use super::Read;
use std::{
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

pub(super) const LIST: &str = "text/uri-list";
pub(super) const GNOME: &str = "x-special/gnome-copied-files";
pub(super) const KDE_CUT: &str = "application/x-kde-cutselection";
pub(super) const LIST_LIMIT: usize = 64 * 1024;
pub(super) const CUT_LIMIT: usize = 16;

pub(super) fn parse(bytes: &[u8], gnome: bool) -> Option<Read> {
    let mut lines = std::str::from_utf8(bytes)
        .ok()?
        .trim_end_matches('\0')
        .lines();
    if gnome && lines.next()? != "copy" {
        return None;
    }
    let mut lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    let raw = lines.next()?.strip_prefix("file://")?;
    if lines.next().is_some() {
        return None;
    }
    let path = raw.strip_prefix("localhost").unwrap_or(raw);
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#']) {
        return None;
    }
    let mut bytes = path.bytes();
    let mut out = Vec::with_capacity(path.len());
    while let Some(b) = bytes.next() {
        let b = if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        };
        if b == 0 {
            return None;
        }
        out.push(b);
    }
    Some(Read::File(std::ffi::OsString::from_vec(out).into()))
}

pub(super) fn encode(path: &Path) -> Vec<u8> {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            write!(uri, "%{b:02X}").expect("string");
        }
    }
    uri.push_str("\r\n");
    uri.into_bytes()
}

#[test]
fn local_single_file_only_and_cut_never_falls_back() {
    let path = Path::new("/tmp/中文 % #?.abc");
    assert!(matches!(parse(&encode(path),false),Some(Read::File(p)) if p==path));
    assert!(
        matches!(parse(b"copy\nfile://localhost/tmp/a",true),Some(Read::File(p)) if p==Path::new("/tmp/a"))
    );
    for raw in [
        "cut\nfile:///a",
        "copy\nfile:///a\nfile:///b",
        "copy\nfile://remote/a",
        "copy\nfile:///a%00",
        "copy\nfile:///a%",
    ] {
        assert!(parse(raw.as_bytes(), true).is_none());
    }
}
