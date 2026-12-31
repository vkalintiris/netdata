// SPDX-License-Identifier: GPL-3.0-or-later

use super::{delimiter, tag};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("the IPP message ends too early")]
    Truncated,
    #[error("the IPP message has a value outside of any attribute group")]
    NoGroup,
    #[error("the IPP message has too many attributes")]
    TooManyAttributes,
}

/// Groups and attributes together. Tiny ones would cost many times their bytes in memory; this
/// is room for tens of thousands of jobs.
const MAX_ENTRIES: usize = 200_000;

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub groups: Vec<Group>,
}

#[derive(Debug)]
pub struct Group {
    pub delimiter: u8,
    pub attributes: Vec<Attribute>,
}

/// An attribute with its first value. Further values (sets, members of collections) are dropped:
/// none of the attributes that we read has them.
#[derive(Debug)]
pub struct Attribute {
    pub name: String,
    pub tag: u8,
    pub value: Vec<u8>,
}

impl Response {
    pub fn parse(message: &[u8]) -> Result<Self, ParseError> {
        let mut rest = message;
        let _version = take(&mut rest, 2)?;
        let status = take_u16(&mut rest)?;
        let _request_id = take(&mut rest, 4)?;

        let mut groups: Vec<Group> = Vec::new();
        let mut entries = 0;
        loop {
            if entries > MAX_ENTRIES {
                return Err(ParseError::TooManyAttributes);
            }
            let value_tag = take_u8(&mut rest)?;
            if value_tag == delimiter::END {
                return Ok(Self { status, groups });
            }
            if value_tag < 0x10 {
                entries += 1;
                groups.push(Group {
                    delimiter: value_tag,
                    attributes: Vec::new(),
                });
                continue;
            }
            let name_length = take_u16(&mut rest)?;
            let name = take(&mut rest, usize::from(name_length))?;
            let value_length = take_u16(&mut rest)?;
            let value = take(&mut rest, usize::from(value_length))?;
            let group = groups.last_mut().ok_or(ParseError::NoGroup)?;
            if !name.is_empty() {
                entries += 1;
                group.attributes.push(Attribute {
                    name: String::from_utf8_lossy(name).into_owned(),
                    tag: value_tag,
                    value: value.to_vec(),
                });
            }
        }
    }

    /// The groups opened by one kind of delimiter.
    pub fn groups_of(&self, delimiter: u8) -> impl Iterator<Item = &Group> {
        self.groups
            .iter()
            .filter(move |group| group.delimiter == delimiter)
    }
}

impl Group {
    /// The first value of the attribute, if it is there with this value tag.
    fn value(&self, name: &str, value_tag: u8) -> Option<&[u8]> {
        self.attributes
            .iter()
            .find(|a| a.name == name && a.tag == value_tag)
            .map(|a| a.value.as_slice())
    }

    pub fn text(&self, name: &str, value_tag: u8) -> Option<String> {
        self.value(name, value_tag)
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    /// A `name` attribute, with or without a natural language of its own.
    pub fn name(&self, name: &str) -> Option<String> {
        self.text(name, tag::NAME).or_else(|| {
            // language length, language, name length, name
            let mut rest = self.value(name, tag::NAME_WITH_LANGUAGE)?;
            let language = take_u16(&mut rest).ok()?;
            take(&mut rest, usize::from(language)).ok()?;
            let length = take_u16(&mut rest).ok()?;
            let text = take(&mut rest, usize::from(length)).ok()?;
            Some(String::from_utf8_lossy(text).into_owned())
        })
    }

    /// An `integer` or `enum` attribute.
    pub fn integer(&self, name: &str, value_tag: u8) -> Option<i32> {
        let bytes = self.value(name, value_tag)?.try_into().ok()?;
        Some(i32::from_be_bytes(bytes))
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        self.value(name, tag::BOOLEAN)
            .and_then(|v| v.first())
            .map(|&b| b != 0)
    }
}

fn take<'a>(rest: &mut &'a [u8], length: usize) -> Result<&'a [u8], ParseError> {
    let (taken, left) = rest.split_at_checked(length).ok_or(ParseError::Truncated)?;
    *rest = left;
    Ok(taken)
}

fn take_u8(rest: &mut &[u8]) -> Result<u8, ParseError> {
    take(rest, 1)?.first().copied().ok_or(ParseError::Truncated)
}

fn take_u16(rest: &mut &[u8]) -> Result<u16, ParseError> {
    let bytes = take(rest, 2)?
        .try_into()
        .map_err(|_| ParseError::Truncated)?;
    Ok(u16::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_truncation_is_an_error() {
        let message =
            b"\x02\x00\x00\x00\x00\x00\x00\x01\x02\x21\x00\x06job-id\x00\x04\x00\x00\x00\x05\x03";
        let job = Response::parse(message).map(|r| {
            r.groups_of(delimiter::JOB)
                .filter_map(|g| g.integer("job-id", tag::INTEGER))
                .collect::<Vec<_>>()
        });
        assert_eq!(job, Ok(vec![5]));

        for length in 0..message.len() {
            let part = message.get(..length).unwrap_or_default();
            assert_eq!(
                Response::parse(part).err(),
                Some(ParseError::Truncated),
                "cut at {length}"
            );
        }
    }

    #[test]
    fn a_flood_of_empty_groups_is_refused() {
        let mut message = vec![2, 0, 0, 0, 0, 0, 0, 1];
        message.resize(message.len() + MAX_ENTRIES + 1, delimiter::JOB);
        message.push(delimiter::END);
        let refused = Response::parse(&message).err();
        assert_eq!(refused, Some(ParseError::TooManyAttributes));
    }

    #[test]
    fn reads_names_with_a_language_and_skips_further_values() {
        let mut message = b"\x02\x00\x00\x00\x00\x00\x00\x01\x04".to_vec();
        message.extend(b"\x36\x00\x01n\x00\x09\x00\x02de\x00\x03abc");
        message.extend(b"\x44\x00\x01k\x00\x01a\x44\x00\x00\x00\x01b\x03");
        let response = Response::parse(&message).ok();
        let group = response.as_ref().and_then(|r| r.groups.first());
        assert_eq!(group.and_then(|g| g.name("n")), Some("abc".to_string()));
        assert_eq!(group.map(|g| g.attributes.len()), Some(2));
    }
}
