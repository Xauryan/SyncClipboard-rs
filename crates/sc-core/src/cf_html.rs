//! Windows "HTML Format" clipboard framing. Offsets are absolute UTF-8 byte
//! positions, excluding the terminating NUL. This codec does not sanitize HTML.
//! <https://learn.microsoft.com/en-us/windows/win32/dataxchg/html-clipboard-format>

const PREFIX: &str = "<html><body><!--StartFragment-->";
const SUFFIX: &str = "<!--EndFragment--></body></html>";

pub fn encode_cf_html(sanitized_fragment: &str) -> Vec<u8> {
    fn header(start: usize, end: usize, from: usize, to: usize) -> String {
        format!(
            "Version:1.0\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\n\
             StartFragment:{from:010}\r\nEndFragment:{to:010}\r\n"
        )
    }

    let start = header(0, 0, 0, 0).len();
    let from = start + PREFIX.len();
    let to = from + sanitized_fragment.len();
    let end = to + SUFFIX.len();
    if end as u64 > 9_999_999_999 || sanitized_fragment.contains('\0') {
        return Vec::new();
    }
    let mut bytes = Vec::with_capacity(end + 1);
    bytes.extend_from_slice(header(start, end, from, to).as_bytes());
    bytes.extend_from_slice(PREFIX.as_bytes());
    bytes.extend_from_slice(sanitized_fragment.as_bytes());
    bytes.extend_from_slice(SUFFIX.as_bytes());
    bytes.push(0);
    bytes
}

fn line<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let tail = data.get(*pos..)?;
    let len = tail.iter().position(|b| matches!(b, b'\r' | b'\n'))?;
    *pos += len
        + if tail[len..].starts_with(b"\r\n") {
            2
        } else {
            1
        };
    std::str::from_utf8(&tail[..len]).ok()
}

fn offset(value: &str) -> Option<usize> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Extract an untrusted fragment by offsets, never by scanning the HTML for
/// marker text. Supports 0.9 and 1.0, optional context (-1/-1) and selection.
pub fn extract_cf_html_fragment(raw: &[u8]) -> Option<String> {
    let raw = raw.split(|&b| b == 0).next()?;
    let mut pos = 0;
    match line(raw, &mut pos)? {
        "Version:0.9" | "Version:1.0" => {}
        _ => return None,
    }
    let mut start = None;
    let mut end = None;
    let mut from = None;
    let mut to = None;
    let mut selection_start = None;
    let mut selection_end = None;
    let mut boundary = raw.len();
    while pos < boundary {
        if start == Some(None) && (Some(pos) == from || raw[pos] == b'<') {
            break;
        }
        let field = line(raw.get(..boundary)?, &mut pos)?;
        if field.is_empty() {
            continue;
        }
        let (key, value) = field.split_once(':')?;
        let value = value.trim_ascii();
        let context = || {
            if value == "-1" {
                Some(None)
            } else {
                offset(value).map(Some)
            }
        };
        match key {
            "StartHTML" if start.is_none() => {
                start = Some(context()?);
                if let Some(n) = start? {
                    boundary = n;
                }
            }
            "EndHTML" if end.is_none() => end = Some(context()?),
            "StartFragment" if from.is_none() => from = Some(offset(value)?),
            "EndFragment" if to.is_none() => to = Some(offset(value)?),
            "StartSelection" if selection_start.is_none() => selection_start = Some(offset(value)?),
            "EndSelection" if selection_end.is_none() => selection_end = Some(offset(value)?),
            "SourceURL" => {}
            _ => return None,
        }
    }

    let (start, end) = match (start?, end?) {
        (Some(a), Some(b)) if a == pos => (a, b),
        (None, None) => (pos, raw.len()),
        _ => return None,
    };
    let (from, to) = (from?, to?);
    if !(start <= from && from <= to && to <= end) {
        return None;
    }
    let text = std::str::from_utf8(raw.get(..end)?).ok()?;
    match (selection_start, selection_end) {
        (None, None) => {}
        (Some(a), Some(b)) if from <= a && b <= to => {
            text.get(a..b)?;
        }
        _ => return None,
    }
    Some(text.get(from..to)?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_decimal_bytes_even_for_surrogate_pairs_and_embedded_markers() {
        for fragment in [
            "",
            "<b>ready</b>",
            "<i>同步 ABC</i>",
            "😀🦀",
            "a<!--EndFragment-->b",
        ] {
            let raw = encode_cf_html(fragment);
            let end = raw.len() - 1;
            assert_eq!(raw[end], 0);
            let header = std::str::from_utf8(&raw[..105]).expect("ASCII header");
            let values: Vec<_> = header
                .lines()
                .skip(1)
                .map(|line| {
                    let (_, n) = line.split_once(':').expect("offset");
                    assert_eq!(n.len(), 10);
                    n.parse::<usize>().expect("decimal")
                })
                .collect();
            assert_eq!(values, [105, end, 105 + PREFIX.len(), end - SUFFIX.len()]);
            assert_eq!(extract_cf_html_fragment(&raw).as_deref(), Some(fragment));
            assert_eq!(
                extract_cf_html_fragment(&raw[..end]).as_deref(),
                Some(fragment)
            );
        }
    }

    #[test]
    fn optional_context_selection_and_line_breaks() {
        for sep in ["\n", "\r", "\r\n"] {
            let fields = [
                "Version:0.9",
                "StartHTML:-1",
                "EndHTML:-1",
                "StartFragment:FFF",
                "EndFragment:TTT",
                "StartSelection:FFF",
                "EndSelection:TTT",
                "SourceURL:https://example.org/",
                "",
            ]
            .join(sep);
            let n = fields.len();
            let raw = fields
                .replace("FFF", &n.to_string())
                .replace("TTT", &(n + 4).to_string())
                + "🦀";
            assert_eq!(
                extract_cf_html_fragment(raw.as_bytes()).as_deref(),
                Some("🦀")
            );
            let broken = raw.replace("StartSelection", "StartFragment");
            assert_eq!(extract_cf_html_fragment(broken.as_bytes()), None);
        }
    }

    #[test]
    fn rejects_truncation_reversed_ranges_duplicates_and_utf8_splits() {
        let raw = encode_cf_html("🦀");
        for n in 0..raw.len() - 1 {
            assert_eq!(extract_cf_html_fragment(&raw[..n]), None);
        }
        let text = String::from_utf8(raw).expect("UTF-8");
        let from = text.find('🦀').expect("marker");
        for (key, value) in [
            ("StartHTML", "0000000000"),
            ("EndHTML", "9999999999"),
            ("StartFragment", "0000000001"),
            ("StartFragment", &format!("{:010}", from + 1)),
            ("EndFragment", &format!("{:010}", from + 3)),
            ("EndFragment", &format!("{:010}", from - 1)),
            ("EndFragment", "000000000x"),
        ] {
            let mut bad = text.clone();
            let pos = text.find(key).expect("field") + key.len() + 1;
            bad.replace_range(pos..pos + 10, value);
            assert_eq!(extract_cf_html_fragment(bad.as_bytes()), None);
        }
        let mut bad = text.into_bytes();
        bad[from] = 0xff;
        assert_eq!(extract_cf_html_fragment(&bad), None);
    }
}
