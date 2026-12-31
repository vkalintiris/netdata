// SPDX-License-Identifier: GPL-3.0-or-later
//! The netfilter accounting objects, which the administrator creates with `nfacct` and fills
//! with firewall rules.

use netlink::{Error, attributes};

use crate::kernel::{self, Kernel, Query};

/// `NFNL_MSG_ACCT_GET` of `NFNL_SUBSYS_ACCT`.
pub const OBJECTS: Query = Query {
    subsystem: 7,
    message: 1,
};

const NFACCT_NAME: u16 = 1;
const NFACCT_PKTS: u16 = 2;
const NFACCT_BYTES: u16 = 3;

#[derive(Debug, PartialEq, Eq)]
pub struct Object {
    pub name: String,
    pub packets: u64,
    pub bytes: u64,
}

pub fn objects(kernel: &mut dyn Kernel) -> Result<Vec<Object>, Error> {
    let mut objects = Vec::new();
    kernel.records(OBJECTS, &mut |_, record| {
        objects.push(parse(kernel::attributes(record)?)?);
        Ok(())
    })?;
    Ok(objects)
}

fn parse(record: &[u8]) -> Result<Object, Error> {
    let (mut name, mut packets, mut bytes) = (None, None, None);
    for attribute in attributes(record) {
        let attribute = attribute?;
        match attribute.kind {
            NFACCT_NAME => name = Some(String::from_utf8_lossy(attribute.string()?).into_owned()),
            NFACCT_PKTS => packets = Some(attribute.be64()?),
            NFACCT_BYTES => bytes = Some(attribute.be64()?),
            _ => {}
        }
    }
    match (name, packets, bytes) {
        (Some(name), Some(packets), Some(bytes)) if !name.is_empty() => Ok(Object {
            name,
            packets,
            bytes,
        }),
        _ => Err(Error::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netlink::testing::attribute;

    /// The attributes in the order of the kernel's `nfnl_acct_fill_info`.
    fn object(name: &[u8]) -> Vec<u8> {
        [
            attribute(NFACCT_NAME, name),
            attribute(NFACCT_PKTS, &5u64.to_be_bytes()),
            attribute(NFACCT_BYTES, &(1u64 << 40).to_be_bytes()),
            // the number of rules that use the object
            attribute(4, &1u32.to_be_bytes()),
        ]
        .concat()
    }

    #[test]
    fn an_object() {
        let parsed = parse(&object(b"web in\0")).unwrap();
        let expected = Object {
            name: "web in".to_string(),
            packets: 5,
            bytes: 1 << 40,
        };
        assert_eq!(parsed, expected);
    }

    #[test]
    fn a_name_without_end_or_a_missing_counter_is_malformed() {
        for attributes in [
            object(b"open"),
            object(b"\0"),
            attribute(NFACCT_NAME, b"alone\0"),
        ] {
            assert_eq!(parse(&attributes), Err(Error::Malformed));
        }
    }
}
