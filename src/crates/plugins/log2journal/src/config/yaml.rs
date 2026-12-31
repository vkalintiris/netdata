// SPDX-License-Identifier: GPL-3.0-or-later
//! The first document of a YAML text as a tree. Every scalar stays the text that was written, whatever it looks like:
//! `value: 007` and `value: yes` are these characters.
//!
//! The parser underneath is a translation of libyaml, which decides what the files of users mean. It hands out the
//! text of a scalar only to a reader that already knows that a scalar comes, so the document is read twice: first
//! for its shape, then for its text.

use serde::Deserializer;
use serde::de::{DeserializeSeed, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess, Visitor};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Scalar(String),
    List(Vec<Node>),
    Map(Vec<(String, Node)>),
}

impl Node {
    /// The value of a key of a map. Of a key that is written twice, the last one counts.
    pub fn get(&self, name: &str) -> Option<&Node> {
        match self {
            Node::Map(entries) => entries
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v),
            _ => None,
        }
    }
}

enum Shape {
    Scalar,
    List(Vec<Shape>),
    Map(Vec<Shape>),
}

struct ShapeOf;

impl<'de> DeserializeSeed<'de> for ShapeOf {
    /// None when there is no document.
    type Value = Option<Shape>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

/// A value inside a document is there, even when it is empty.
fn inner(shape: Option<Shape>) -> Shape {
    shape.unwrap_or(Shape::Scalar)
}

impl<'de> Visitor<'de> for ShapeOf {
    type Value = Option<Shape>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a YAML value")
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_i128<E: Error>(self, _: i128) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_u128<E: Error>(self, _: u128) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_str<E: Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(Some(Shape::Scalar))
    }

    fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(ShapeOf)? {
            items.push(inner(item));
        }
        Ok(Some(Shape::List(items)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(key) = map.next_key_seed(ShapeOf)? {
            if !matches!(inner(key), Shape::Scalar) {
                return Err(A::Error::custom("Mapping key must be a scalar"));
            }
            values.push(inner(map.next_value_seed(ShapeOf)?));
        }
        Ok(Some(Shape::Map(values)))
    }

    /// A value with a tag of its own; the tag means nothing here.
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        let (_, value) = data.variant::<String>()?;
        value.newtype_variant_seed(ShapeOf)
    }
}

struct TextOf<'s>(&'s Shape);

impl<'de> DeserializeSeed<'de> for TextOf<'_> {
    type Value = Node;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Node, D::Error> {
        match self.0 {
            Shape::Scalar => d.deserialize_str(self),
            Shape::List(_) => d.deserialize_seq(self),
            Shape::Map(_) => d.deserialize_map(self),
        }
    }
}

impl<'de> Visitor<'de> for TextOf<'_> {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a YAML value")
    }

    fn visit_str<E: Error>(self, s: &str) -> Result<Node, E> {
        Ok(Node::Scalar(s.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        if let Shape::List(shapes) = self.0 {
            for shape in shapes {
                let Some(item) = seq.next_element_seed(TextOf(shape))? else {
                    break;
                };
                items.push(item);
            }
        }
        Ok(Node::List(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries = Vec::new();
        if let Shape::Map(shapes) = self.0 {
            for shape in shapes {
                let Some(Node::Scalar(key)) = map.next_key_seed(TextOf(&Shape::Scalar))? else {
                    break;
                };
                entries.push((key, map.next_value_seed(TextOf(shape))?));
            }
        }
        Ok(Node::Map(entries))
    }
}

/// None when there is no document.
pub fn parse(text: &str) -> Result<Option<Node>, String> {
    // later documents are not looked at
    let first = || serde_yaml::Deserializer::from_str(text).next();
    let failed = |e: serde_yaml::Error| format!("YAML parse error: {e}");

    let Some(document) = first() else {
        return Ok(None);
    };
    let Some(shape) = ShapeOf.deserialize(document).map_err(failed)? else {
        return Ok(None);
    };
    let Some(document) = first() else {
        return Ok(None);
    };
    TextOf(&shape)
        .deserialize(document)
        .map(Some)
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(s: &str) -> Node {
        Node::Scalar(s.to_owned())
    }

    #[test]
    fn scalars_stay_text_and_the_last_key_counts() {
        let text = "a: 007\na: yes\nb: ~\nc:\nd: 0xFF\ne: !x [1.50, null]\n---\nf: 1\n";
        let doc = parse(text).unwrap().unwrap();
        assert_eq!(doc.get("a"), Some(&scalar("yes")));
        assert_eq!(doc.get("b"), Some(&scalar("~")));
        assert_eq!(doc.get("c"), Some(&scalar("")));
        assert_eq!(doc.get("d"), Some(&scalar("0xFF")));
        assert_eq!(
            doc.get("e"),
            Some(&Node::List(vec![scalar("1.50"), scalar("null")]))
        );
        assert_eq!(doc.get("f"), None);
    }

    #[test]
    fn layouts_that_libyaml_accepts() {
        // continuation lines that are not indented
        let doc = parse("a: \"x\ny\"\nb:\n- {k: v,\nl: w}\n")
            .unwrap()
            .unwrap();
        assert_eq!(doc.get("a"), Some(&scalar("x y")));
        assert!(matches!(doc.get("b"), Some(Node::List(items)) if items.len() == 1));
    }

    #[test]
    fn aliases_are_copies_but_not_without_end() {
        let doc = parse("a: &x foo\nb: *x\n").unwrap().unwrap();
        assert_eq!(doc.get("b"), Some(&scalar("foo")));

        let mut bomb = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..8 {
            let p = i - 1;
            let list = vec![format!("*a{p}"); 10].join(", ");
            bomb.push_str(&format!("a{i}: &a{i} [{list}]\n"));
        }
        assert!(parse(&bomb).is_err());
    }

    #[test]
    fn nothing_is_no_document() {
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse("# only a comment\n").unwrap(), None);
        assert!(parse("a: 'open").is_err());
        assert!(parse("? [a]\n: b\n").is_err());
    }
}
