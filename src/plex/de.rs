//! Plex is inconsistent about int-vs-string and about which fields exist at all.
//! Every tolerant deserializer lives here so the model structs stay readable.

use serde::{Deserialize, Deserializer};

#[derive(Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

pub fn opt_i64<'de, D>(d: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Scalar>::deserialize(d)? {
        None => None,
        Some(Scalar::Bool(b)) => Some(b as i64),
        Some(Scalar::Int(i)) => Some(i),
        Some(Scalar::Float(f)) => Some(f as i64),
        Some(Scalar::Str(s)) => s.trim().parse::<f64>().ok().map(|f| f as i64),
    })
}

pub fn opt_bool<'de, D>(d: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Scalar>::deserialize(d)? {
        None => None,
        Some(Scalar::Bool(b)) => Some(b),
        Some(Scalar::Int(i)) => Some(i != 0),
        Some(Scalar::Float(f)) => Some(f != 0.0),
        Some(Scalar::Str(s)) => match s.trim() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        },
    })
}

pub fn opt_f64<'de, D>(d: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Scalar>::deserialize(d)? {
        None => None,
        Some(Scalar::Bool(b)) => Some(f64::from(u8::from(b))),
        Some(Scalar::Int(i)) => Some(i as f64),
        Some(Scalar::Float(f)) => Some(f),
        Some(Scalar::Str(s)) => s.trim().parse::<f64>().ok(),
    })
}

pub fn opt_string<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Scalar>::deserialize(d)? {
        None => None,
        Some(Scalar::Bool(b)) => Some(b.to_string()),
        Some(Scalar::Int(i)) => Some(i.to_string()),
        Some(Scalar::Float(f)) => Some(f.to_string()),
        Some(Scalar::Str(s)) => Some(s),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Probe {
        #[serde(default, deserialize_with = "opt_i64")]
        int: Option<i64>,
        #[serde(default, deserialize_with = "opt_bool")]
        flag: Option<bool>,
        #[serde(default, deserialize_with = "opt_string")]
        text: Option<String>,
    }

    fn probe(json: &str) -> Probe {
        serde_json::from_str(json).expect("probe should deserialize")
    }

    #[test]
    fn ints_tolerate_every_shape_plex_sends() {
        assert_eq!(probe(r#"{"int":42}"#).int, Some(42));
        assert_eq!(probe(r#"{"int":"42"}"#).int, Some(42));
        assert_eq!(probe(r#"{"int":"  42  "}"#).int, Some(42));
        assert_eq!(probe(r#"{"int":42.9}"#).int, Some(42));
        assert_eq!(probe(r#"{"int":"42.9"}"#).int, Some(42));
        assert_eq!(probe(r#"{"int":true}"#).int, Some(1));
        assert_eq!(probe(r#"{"int":-7}"#).int, Some(-7));
    }

    #[test]
    fn ints_degrade_to_none_rather_than_failing() {
        assert_eq!(probe("{}").int, None);
        assert_eq!(probe(r#"{"int":null}"#).int, None);
        assert_eq!(probe(r#"{"int":"not a number"}"#).int, None);
    }

    #[test]
    fn bools_tolerate_numeric_and_string_forms() {
        assert_eq!(probe(r#"{"flag":true}"#).flag, Some(true));
        assert_eq!(probe(r#"{"flag":1}"#).flag, Some(true));
        assert_eq!(probe(r#"{"flag":0}"#).flag, Some(false));
        assert_eq!(probe(r#"{"flag":"1"}"#).flag, Some(true));
        assert_eq!(probe(r#"{"flag":"true"}"#).flag, Some(true));
        assert_eq!(probe(r#"{"flag":"0"}"#).flag, Some(false));
        assert_eq!(probe(r#"{"flag":"false"}"#).flag, Some(false));
    }

    #[test]
    fn bools_degrade_to_none_rather_than_failing() {
        assert_eq!(probe("{}").flag, None);
        assert_eq!(probe(r#"{"flag":null}"#).flag, None);
        assert_eq!(probe(r#"{"flag":"maybe"}"#).flag, None);
    }

    #[test]
    fn strings_stringify_scalars() {
        assert_eq!(probe(r#"{"text":"hi"}"#).text.as_deref(), Some("hi"));
        assert_eq!(probe(r#"{"text":7}"#).text.as_deref(), Some("7"));
        assert_eq!(probe(r#"{"text":true}"#).text.as_deref(), Some("true"));
        assert_eq!(probe(r#"{"text":""}"#).text.as_deref(), Some(""));
        assert_eq!(probe("{}").text, None);
        assert_eq!(probe(r#"{"text":null}"#).text, None);
    }
}
