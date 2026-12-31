// SPDX-License-Identifier: GPL-3.0-or-later

use super::{delimiter, tag};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    GetJobs = 0x000a,
    CupsGetPrinters = 0x4002,
}

/// A request with operation attributes only.
pub struct Request {
    bytes: Vec<u8>,
}

impl Request {
    /// `version` is major and minor number, e.g. `(2, 0)`.
    pub fn new(version: (u8, u8), operation: Operation, request_id: u32) -> Self {
        let mut bytes = vec![version.0, version.1];
        bytes.extend((operation as u16).to_be_bytes());
        bytes.extend(request_id.to_be_bytes());
        bytes.push(delimiter::OPERATION);
        let mut request = Self { bytes };
        // RFC 8011: these two come first
        request.attribute(tag::CHARSET, "attributes-charset", &["utf-8"]);
        request.attribute(tag::LANGUAGE, "attributes-natural-language", &["en"]);
        request
    }

    /// Adds a string attribute with one or more values.
    pub fn attribute(&mut self, value_tag: u8, name: &str, values: &[&str]) {
        let mut name = name;
        for value in values {
            self.bytes.push(value_tag);
            self.string(name);
            self.string(value);
            // further values of the same attribute have an empty name
            name = "";
        }
    }

    fn string(&mut self, text: &str) {
        // the length field has 16 bits; what we send is far shorter
        let length = text.len().min(usize::from(u16::MAX));
        self.bytes.extend((length as u16).to_be_bytes());
        self.bytes.extend(text.bytes().take(length));
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.bytes.push(delimiter::END);
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_header_and_multi_valued_attributes() {
        let mut request = Request::new((2, 0), Operation::CupsGetPrinters, 7);
        request.attribute(tag::KEYWORD, "k", &["a", "bc"]);
        let bytes = request.finish();

        let mut expected = vec![2, 0, 0x40, 0x02, 0, 0, 0, 7, 0x01];
        expected.extend(b"\x47\x00\x12attributes-charset\x00\x05utf-8");
        expected.extend(b"\x48\x00\x1battributes-natural-language\x00\x02en");
        expected.extend(b"\x44\x00\x01k\x00\x01a\x44\x00\x00\x00\x02bc\x03");
        assert_eq!(bytes, expected);
    }
}
