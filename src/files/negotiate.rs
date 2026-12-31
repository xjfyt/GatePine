//! Select pre-compressed representations without buffering or compressing the file.
use axum::http::{HeaderMap, header};

fn quality(item: &str) -> (&str, u16) {
    let mut parts = item.split(';');
    let name = parts.next().unwrap_or_default().trim();
    for part in parts {
        if let Some((key, value)) = part.split_once('=')
            && key.trim().eq_ignore_ascii_case("q")
        {
            let q = value.trim().parse::<f32>().unwrap_or(0.);
            return (
                name,
                if (0.0..=1.0).contains(&q) {
                    (q * 1000.0).round() as u16
                } else {
                    0
                },
            );
        }
    }
    (name, 1000)
}

pub(super) fn navigation(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(quality)
        .any(|(mime, q)| mime.eq_ignore_ascii_case("text/html") && q > 0)
}

/// Higher client preference wins. For equal q, prefer br, gzip, then identity.
/// Implicit identity remains a fallback unless explicitly excluded.
pub(super) fn codings(headers: &HeaderMap) -> impl Iterator<Item = &'static str> + use<> {
    let (mut br, mut gzip, mut identity, mut wildcard) = (None, None, None, None);
    for (name, q) in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(quality)
    {
        if name.eq_ignore_ascii_case("br") {
            br = Some(q);
        } else if name.eq_ignore_ascii_case("gzip") {
            gzip = Some(q);
        } else if name.eq_ignore_ascii_case("identity") {
            identity = Some(q);
        } else if name == "*" {
            wildcard = Some(q);
        }
    }
    let mut choices = [
        (br.or(wildcard).unwrap_or(0), "br"),
        (gzip.or(wildcard).unwrap_or(0), "gzip"),
        (
            identity.unwrap_or(u16::from(wildcard != Some(0))),
            "identity",
        ),
    ];
    choices.sort_by_key(|c| std::cmp::Reverse(c.0));
    choices.into_iter().filter(|c| c.0 != 0).map(|c| c.1)
}
