// SPDX-License-Identifier: GPL-3.0-or-later
//! The three ways to find the fields of a line. Each puts what it finds into [`Fields`] as it goes, so a line that
//! fails in the middle leaves what was before the failure.

mod json;
mod logfmt;
mod regex;

use crate::fields::Fields;

/// The longest name of a field, with its prefix.
const MAX_KEY: usize = 1023;
/// The longest string value of JSON and logfmt.
const MAX_VALUE: usize = 48 * 1024 - 1;

pub enum Extractor {
    /// `none`: only injections make the entry.
    Nothing,
    Json(json::Json),
    Logfmt(logfmt::Logfmt),
    Regex(regex::Groups),
}

impl Extractor {
    pub fn new(pattern: &str, prefix: &str, fields: &mut Fields) -> Result<Self, String> {
        let prefix = prefix.as_bytes();
        let prefix = prefix.get(..MAX_KEY).unwrap_or(prefix);
        Ok(match pattern {
            "none" => Self::Nothing,
            "json" => Self::Json(json::Json::new(prefix)),
            "logfmt" => Self::Logfmt(logfmt::Logfmt::new(prefix)),
            _ => Self::Regex(regex::Groups::new(pattern, prefix, fields)?),
        })
    }

    pub fn extract(&mut self, line: &[u8], fields: &mut Fields) -> Result<(), String> {
        match self {
            Self::Nothing => Ok(()),
            Self::Json(json) => json.extract(line, fields),
            Self::Logfmt(logfmt) => logfmt.extract(line, fields),
            Self::Regex(groups) => groups.extract(line, fields),
        }
    }
}

/// A character of a key as journald accepts it: capitals, digits and `_`.
fn journal_byte(c: u8) -> u8 {
    if c.is_ascii_alphanumeric() {
        c.to_ascii_uppercase()
    } else {
        b'_'
    }
}

/// Appends one level of a key, with runs of `_` made one.
struct KeyPart<'k> {
    key: &'k mut Vec<u8>,
    last: u8,
}

impl<'k> KeyPart<'k> {
    fn new(key: &'k mut Vec<u8>) -> Self {
        Self { key, last: 0 }
    }

    fn push(&mut self, c: u8) -> Result<(), ()> {
        if c == b'_' && self.last == b'_' {
            return Ok(());
        }
        if self.key.len() >= MAX_KEY {
            return Err(());
        }
        self.key.push(c);
        self.last = c;
        Ok(())
    }
}

/// Appends to a string value, up to [`MAX_VALUE`].
fn append(value: &mut Vec<u8>, bytes: &[u8]) -> Result<(), ()> {
    if value.len() + bytes.len() > MAX_VALUE {
        return Err(());
    }
    value.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entry that one line gives, or why it gives none.
    fn entry(pattern: &str, prefix: &str, line: &str) -> Result<String, String> {
        let mut fields = Fields::default();
        let mut extractor = Extractor::new(pattern, prefix, &mut fields)?;
        extractor.extract(line.as_bytes(), &mut fields)?;
        let mut out = Vec::new();
        fields.write(&mut out);
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn json(line: &str) -> Result<String, String> {
        entry("json", "", line)
    }

    fn logfmt(line: &str) -> Result<String, String> {
        entry("logfmt", "", line)
    }

    #[test]
    fn json_names_fields_by_their_path() {
        let line = r#"{ "a-b.c": 1, "o": {"x__y": true, "l": [null, false, "s"]}, "e": "", "n": -1.5e+3 }"#;
        assert_eq!(
            json(line).unwrap(),
            "A_B_C=1\nN=-1.5e+3\nO_L_0=null\nO_L_1=false\nO_L_2=s\nO_X_Y=true\n"
        );
        assert_eq!(entry("json", "P__", r#"{"_a":1}"#).unwrap(), "P___A=1\n");
        assert_eq!(json(r#"{ }"#).unwrap(), "");
        assert_eq!(json(r#"{"a": [ ], "b": {  } }"#).unwrap(), "");
        assert_eq!(json(r#"{"a\nb\"c\u0041d":1}"#).unwrap(), "A_B_C_D=1\n");
    }

    #[test]
    fn json_strings_are_decoded() {
        let line = r#"{"a":"q\" s\\ \/ n\n t\t r\r f\f b\b x\x u\u00e9 \ud83d\ude80"}"#;
        assert_eq!(
            json(line).unwrap(),
            "A=q\" s\\ / n\\n t\\t r  f  b  xx ué 🚀\n"
        );
        // what is no character stays as it was written
        let line = r#"{"a":"\u12 \ud800 \udc00 \ud800\u0041"}"#;
        assert_eq!(json(line).unwrap(), "A=\\u12 \\ud800 \\udc00 \\ud800A\n");
        assert_eq!(
            json("{\"a\":\"\\u000a \\u0009 \\u0000x\"}").unwrap(),
            "A=\\n \\t  x\n"
        );
    }

    #[test]
    fn json_refuses_what_is_broken() {
        for line in [
            "x",
            "{",
            "{\"a\"}",
            "{\"a\":}",
            "{\"a\":1",
            "{\"a\":1}x",
            "{\"a\":tru}",
            "{\"a\":.5}",
            "{\"a\":\"open}",
            "{\"a\":\"\\",
            "{\"a\":[1,]}",
            "{a:1}",
        ] {
            assert!(json(line).is_err(), "{line}");
        }
    }

    #[test]
    fn json_has_limits() {
        let deep = |n: usize| format!("{}1{}", "{\"a\":".repeat(n), "}".repeat(n));
        assert!(json(&deep(99)).is_ok());
        assert!(json(&deep(100)).unwrap_err().contains("too deep"));

        let key = |n: usize| format!("{{\"{}\":1}}", "k".repeat(n));
        assert!(json(&key(MAX_KEY)).is_ok());
        assert!(
            json(&key(MAX_KEY + 1))
                .unwrap_err()
                .contains("keys are too long")
        );

        let value = |n: usize| format!("{{\"a\":\"{}\"}}", "v".repeat(n));
        assert!(json(&value(MAX_VALUE)).is_ok());
        assert!(
            json(&value(MAX_VALUE + 1))
                .unwrap_err()
                .contains("truncated string")
        );

        let number = |n: usize| format!("{{\"a\":{}}}", "1".repeat(n));
        assert!(json(&number(8191)).is_ok());
        assert!(json(&number(8192)).is_err());
    }

    #[test]
    fn logfmt_pairs() {
        let line =
            r#"a=1 b="two words" c='x "y"'  d= e="" some key=v f="n\n t\t r\r q\" z\z"g=2 h=t\"#;
        assert_eq!(
            logfmt(line).unwrap(),
            "A=1\nB=two words\nC=x \"y\"\nF=n\\n t\\t r  q\" zz\nG=2\nH=t\\\nSOME_KEY=v\n"
        );
        assert_eq!(entry("logfmt", "P_", "a=1").unwrap(), "P_A=1\n");
        assert_eq!(logfmt("=v").unwrap(), "=v\n");
    }

    #[test]
    fn logfmt_refuses_what_is_broken() {
        assert!(logfmt("a=1 b").unwrap_err().contains("equal sign"));
        assert!(logfmt("a=\"open").unwrap_err().contains("missing quote"));
        assert!(logfmt(&format!("a={}", "v".repeat(MAX_VALUE + 1))).is_err());
        assert!(logfmt(&format!("{}=1", "k".repeat(MAX_KEY + 1))).is_err());
    }

    #[test]
    fn groups_are_fields() {
        let pattern = r"(?<a>\d+)? ?(?<b_1>x*)";
        assert_eq!(entry(pattern, "", "12 xx").unwrap(), "A=12\nB_1=xx\n");
        assert_eq!(entry(pattern, "N_", "x").unwrap(), "N_B_1=x\n");
        // of groups with one name, the one that matched
        assert_eq!(entry(r"(?J)(?<a>1)|(?<a>2)", "", "1").unwrap(), "A=1\n");
        assert_eq!(entry(r"(?J)(?<a>1)|(?<a>2)", "", "2").unwrap(), "A=2\n");
        assert!(entry("y", "", "x").unwrap_err().contains("no match"));
        assert!(entry("(", "", "x").is_err());
    }
}
