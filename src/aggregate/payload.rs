//! Validate the source bytes in place. Only keys in open objects are retained.
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor},
};
use std::{borrow::Cow, collections::HashSet, fmt};

pub(super) const MAX_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 32;
const MAX_VALUES: usize = 4096;

pub(super) fn valid(input: &[u8]) -> bool {
    if input.len() > MAX_BYTES || !matches!(input.trim_ascii_start().first(), Some(b'{' | b'[')) {
        return false;
    }
    let mut json = serde_json::Deserializer::from_slice(input);
    let mut check = Check {
        depth: 0,
        remaining: MAX_VALUES,
    };
    check.deserialize(&mut json).is_ok() && json.end().is_ok()
}

struct Check {
    depth: usize,
    remaining: usize,
}

impl Check {
    fn enter<E: Error>(&mut self) -> Result<(), E> {
        if self.depth == MAX_DEPTH {
            return Err(E::custom("too many nested containers"));
        }
        self.depth += 1;
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for &mut Check {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        if self.remaining == 0 {
            return Err(D::Error::custom("too many values"));
        }
        self.remaining -= 1;
        // Visit even the scalar values so serde_json checks UTF-8, escapes and number range.
        deserializer.deserialize_any(self)
    }
}

#[derive(Deserialize)]
struct Key<'a>(#[serde(borrow)] Cow<'a, str>);

impl<'de> Visitor<'de> for &mut Check {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        self.enter::<M::Error>()?;
        let mut keys = HashSet::new();
        while let Some(Key(key)) = map.next_key::<Key<'de>>()? {
            if !keys.insert(key) {
                return Err(M::Error::custom("duplicate key"));
            }
            map.next_value_seed(&mut *self)?;
        }
        self.depth -= 1;
        Ok(())
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        self.enter::<S::Error>()?;
        while seq.next_element_seed(&mut *self)?.is_some() {}
        self.depth -= 1;
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::valid;

    #[test]
    fn one_complete_array_or_object_with_json_whitespace() {
        assert!(valid(b" \t\r\n{} \n"));
        assert!(valid(b"[]"));
        assert!(valid(
            r#"[{"松":"\uD83C\uDF32"},null,true,false,-2,18446744073709551616,1.7e308]"#.as_bytes()
        ));
        for text in [
            "",
            " ",
            "null",
            "true",
            "42",
            r#""{}""#,
            "[]{}",
            "{} x",
            "[]\0",
            "\x0c[]",
            "[]\u{a0}",
            "[,]",
            "[1,]",
            "[",
            r#"{"x":}"#,
            r#"{"x":0"#,
        ] {
            assert!(!valid(text.as_bytes()), "{text:?}");
        }
    }

    #[test]
    fn nested_strings_keys_and_numbers_are_parsed() {
        assert!(!valid(b"[\"\xff\"]"));
        assert!(!valid(b"{\"\xff\":0}"));
        for text in [
            r#"["\uD800"]"#,
            r#"{"\uDC00":1}"#,
            r#"["\z"]"#,
            "[01]",
            "[1.]",
            "[NaN]",
            r#"{"n":[1e309]}"#,
            "[-1e4000]",
        ] {
            assert!(!valid(text.as_bytes()), "{text:?}");
        }
    }

    #[test]
    fn unique_decoded_keys_per_object() {
        assert!(valid(br#"{"x":[{"x":1},{"\u0078":2}],"X":3}"#));
        for text in [
            r#"{"":0,"":1}"#,
            r#"[{"x":0,"a":[],"\u0078":1}]"#,
            r#"{"🌲":null,"\uD83C\uDF32":false}"#,
            r#"{"\n":1,"\u000a":2}"#,
        ] {
            assert!(!valid(text.as_bytes()), "{text:?}");
        }
    }

    #[test]
    fn only_containers_add_depth() {
        let wrap = |leaf: &str| format!("{}{}{}", r#"{"a":["#.repeat(16), leaf, "]}".repeat(16));
        assert!(valid(wrap("0,1").as_bytes()));
        assert!(!valid(wrap("[]").as_bytes()));
        assert!(!valid(wrap("{}").as_bytes()));
    }

    #[test]
    fn count_root_and_nested_values_but_not_keys() {
        let fields: String = (0..4094).map(|i| format!(r#""{i}":0,"#)).collect();
        assert!(valid(format!(r#"{{{fields}"last":[]}}"#).as_bytes()));
        assert!(!valid(format!(r#"{{{fields}"last":[0]}}"#).as_bytes()));
        assert!(!valid(format!("[{}null]", "0,".repeat(4095)).as_bytes()));
    }

    #[test]
    fn byte_limit_includes_whitespace() {
        let mut input = b"[]".to_vec();
        input.resize(65536, b' ');
        assert!(valid(&input));
        input.push(b' ');
        assert!(!valid(&input));
    }
}
