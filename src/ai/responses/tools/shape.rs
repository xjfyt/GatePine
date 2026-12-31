//! Validate nested JSON without constructing a second tree inside an argument
//! string. Visiting each value preserves the usual number, Unicode and depth
//! checks. Simply discarding unknown fields would skip some of these checks.
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use std::fmt;

pub(super) fn object(text: &str) -> bool {
    matches!(serde_json::from_str::<Shape>(text), Ok(Shape::Object))
}

enum Shape {
    Object,
    Other,
}

impl<'de> Deserialize<'de> for Shape {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Check)
    }
}

struct Check;

impl<'de> Visitor<'de> for Check {
    type Value = Shape;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Shape, M::Error> {
        while map.next_entry::<Shape, Shape>()?.is_some() {}
        Ok(Shape::Object)
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Shape, S::Error> {
        while seq.next_element::<Shape>()?.is_some() {}
        Ok(Shape::Other)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_str<E>(self, _: &str) -> Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_unit<E>(self) -> Result<Shape, E> {
        Ok(Shape::Other)
    }
}

#[cfg(test)]
mod tests {
    use super::object;

    fn check(s: &str) {
        let expected = serde_json::from_str::<serde_json::Value>(s).is_ok_and(|v| v.is_object());
        assert_eq!(object(s), expected, "{s:?}");
    }

    #[test]
    fn object_check_has_the_same_nested_syntax_as_value() {
        for input in [
            r#"{"args":[true,false,0,null,-2,4.5,0.5e10,{"松":"🌲"}]}"#,
            r#"{"a\nb":"\uD83C\uDF32\t\""}"#,
            r#"{"x":1,"x":false}"#,
            r#"{"x":1e10000}"#,
            r#"{"x":"\uDC00"}"#,
            r#"{"\uDC00":1}"#,
            r#"{"x":"\uD800"}"#,
            r#"{"x":"\u003"}"#,
            r#"{"x":"\z"}"#,
            r#"{"x":[1,]}"#,
            r#"{"x":01}"#,
            r#"{"x":1.}"#,
            "{\"x\":\"a\nb\"}",
            "{} {}",
            " {} \n",
            "[{}]",
            "123",
            "\"{}\"",
            "null",
            "true",
            "",
        ] {
            check(input);
        }
    }

    #[test]
    fn depth_limit_matches_the_provider_and_history_decoder() {
        for depth in 122..=130 {
            let nested = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            check(&format!("{{\"a\":{nested}}}"));
        }
    }
}
