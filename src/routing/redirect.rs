//! Validate the raw query independently of decoded, single-value route conditions.
use crate::model::Route;
use axum::{
    body::Bytes,
    http::{HeaderValue, StatusCode},
};

pub(super) const MAX_LOCATION_BYTES: usize = 16_384;

/// The simulator uses the same decision without ever constructing a Location.
pub(super) fn query<'q>(
    route: &Route,
    raw: Option<&'q str>,
) -> Result<Option<&'q str>, StatusCode> {
    let Some(query) = raw.filter(|q| route.redirect_keep_query && !q.is_empty()) else {
        return Ok(None);
    };
    if route.redirect.len() + 1 + query.len() > MAX_LOCATION_BYTES {
        return Err(StatusCode::URI_TOO_LONG);
    }
    // RFC 3986 §3.4: pchar, "/" and "?". Validate percent triplets in
    // place, without decoding '+' or changing the case of escaped octets.
    let mut bytes = query.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            for _ in 0..2 {
                if !bytes.next().is_some_and(|digit| digit.is_ascii_hexdigit()) {
                    return Err(StatusCode::BAD_REQUEST);
                }
            }
        } else if !b.is_ascii_alphanumeric() && !b"-._~!$&'()*+,;=:@/?".contains(&b) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(Some(query))
}

pub(crate) fn location(route: &Route, raw: Option<&str>) -> Result<HeaderValue, StatusCode> {
    let Some(query) = query(route, raw)? else {
        return HeaderValue::from_str(&route.redirect).map_err(|_| StatusCode::BAD_REQUEST);
    };
    let mut target = String::with_capacity(route.redirect.len() + 1 + query.len());
    target.push_str(&route.redirect);
    target.push('?');
    target.push_str(query);
    let mut header =
        HeaderValue::from_maybe_shared(Bytes::from(target)).map_err(|_| StatusCode::BAD_REQUEST)?;
    header.set_sensitive(true);
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route() -> Route {
        Route {
            action: "redirect".into(),
            redirect: "/api/".into(),
            redirect_keep_query: true,
            ..Default::default()
        }
    }

    #[test]
    fn preserve_the_wire_query_only_when_enabled_and_nonempty() {
        let mut route = route();
        for empty in [None, Some("")] {
            assert_eq!(location(&route, empty).unwrap(), "/api/");
        }
        let raw = "flag&x=&x=A+b&x=%2f%2F&name=%E6%9D%BE&y=-._~!$'()*+,;=:@/??";
        let header = location(&route, Some(raw)).unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header.as_bytes(), format!("/api/?{raw}").as_bytes());

        route.redirect_keep_query = false;
        route.redirect = "https://other.example/new?fixed=1#section".into();
        for input in [raw, "malformed=%", &"x".repeat(MAX_LOCATION_BYTES)] {
            assert_eq!(
                location(&route, Some(input)).unwrap(),
                route.redirect.as_str()
            );
        }
    }

    #[test]
    fn bound_the_entire_header_and_reject_invalid_query_bytes() {
        let route = route();
        let mut raw = "a".repeat(MAX_LOCATION_BYTES - route.redirect.len() - 1);
        assert_eq!(
            location(&route, Some(&raw)).unwrap().len(),
            MAX_LOCATION_BYTES
        );
        raw.push('a');
        assert_eq!(location(&route, Some(&raw)), Err(StatusCode::URI_TOO_LONG));
        for invalid in [
            "%",
            "%F",
            "%gf",
            "%fg",
            "#fragment",
            "\\",
            "[]",
            "q=a b",
            "q=松",
            "\0",
            "\r\n",
            "\t",
            "\u{7f}",
            "a\"b",
            "q=%20%2",
        ] {
            assert_eq!(
                location(&route, Some(invalid)),
                Err(StatusCode::BAD_REQUEST),
                "{invalid:?}"
            );
        }
    }
}
