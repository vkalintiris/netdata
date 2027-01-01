// SPDX-License-Identifier: GPL-3.0-or-later
//! How Windows divides the processors into groups of at most 64, and which belong to which node of memory.

use std::mem::offset_of;
use std::{io, ptr};

use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::System::SystemInformation::{
    GROUP_AFFINITY, GROUP_RELATIONSHIP, GetLogicalProcessorInformationEx, NUMA_NODE_RELATIONSHIP,
    PROCESSOR_GROUP_INFO, RelationAll, RelationGroup, RelationNumaNode,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX as Record,
};

/// The processors of the machine.
#[derive(Clone, Debug, Default)]
pub struct ProcessorTopology {
    /// The active processors of each active group, a bit for each.
    pub groups: Vec<u64>,
    /// In the order in which Windows gives them.
    pub nodes: Vec<NumaNode>,
}

/// A node of memory with its processors.
#[derive(Clone, Debug, Default)]
pub struct NumaNode {
    pub number: u32,
    /// A group, and the processors of it that belong to the node. Old versions of Windows give one group only.
    pub masks: Vec<(u16, u64)>,
}

/// The groups and the nodes now; processors can be added to a running machine.
pub fn processor_topology() -> Option<ProcessorTopology> {
    Some(parse(&records()?))
}

fn records() -> Option<Vec<u8>> {
    let mut size = 0;
    loop {
        // the records hold numbers of 8 bytes
        let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        let place = if buffer.is_empty() {
            ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        // SAFETY: the buffer has room for `size` bytes, which is none at first
        if unsafe { GetLogicalProcessorInformationEx(RelationAll, place, &raw mut size) } != 0 {
            let bytes = buffer.into_iter().flat_map(u64::to_ne_bytes);
            return Some(bytes.take(size as usize).collect());
        }
        // `size` is now what it takes
        let error = io::Error::last_os_error().raw_os_error()?;
        if error.cast_unsigned() != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
}

fn parse(mut records: &[u8]) -> ProcessorTopology {
    let mut topology = ProcessorTopology::default();
    while let Some(size) = u32_at(records, offset_of!(Record, Size)) {
        let Some((record, rest)) = records.split_at_checked(size as usize) else {
            break;
        };
        if record.is_empty() {
            break;
        }
        records = rest;
        let kind = u32_at(record, offset_of!(Record, Relationship)).map(u32::cast_signed);
        let body = record
            .get(offset_of!(Record, Anonymous)..)
            .unwrap_or_default();
        #[allow(non_upper_case_globals)] // names of Windows
        match kind {
            Some(RelationGroup) => topology.groups.extend(groups(body)),
            Some(RelationNumaNode) => topology.nodes.extend(node(body)),
            _ => {}
        }
    }
    topology
}

fn groups(body: &[u8]) -> impl Iterator<Item = u64> {
    let active = u16_at(body, offset_of!(GROUP_RELATIONSHIP, ActiveGroupCount)).unwrap_or(0);
    body.get(offset_of!(GROUP_RELATIONSHIP, GroupInfo)..)
        .unwrap_or_default()
        .chunks(size_of::<PROCESSOR_GROUP_INFO>())
        .take(active.into())
        .filter_map(|group| u64_at(group, offset_of!(PROCESSOR_GROUP_INFO, ActiveProcessorMask)))
}

fn node(body: &[u8]) -> Option<NumaNode> {
    // zero is from a Windows that does not know the field, and has one mask
    let count = u16_at(body, offset_of!(NUMA_NODE_RELATIONSHIP, GroupCount))?.max(1);
    let masks = body
        .get(offset_of!(NUMA_NODE_RELATIONSHIP, Anonymous)..)?
        .chunks(size_of::<GROUP_AFFINITY>())
        .take(count.into())
        .filter_map(|mask| {
            let group = u16_at(mask, offset_of!(GROUP_AFFINITY, Group))?;
            Some((group, u64_at(mask, offset_of!(GROUP_AFFINITY, Mask))?))
        });
    Some(NumaNode {
        number: u32_at(body, offset_of!(NUMA_NODE_RELATIONSHIP, NodeNumber))?,
        masks: masks.collect(),
    })
}

fn at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    at(bytes, offset).map(u16::from_ne_bytes)
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    at(bytes, offset).map(u32::from_ne_bytes)
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    at(bytes, offset).map(u64::from_ne_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_processor_is_in_one_group_and_one_node() {
        let topology = processor_topology().unwrap();
        let processors = super::super::machine::cpus().unwrap() as u32;
        let in_groups: u32 = topology.groups.iter().map(|mask| mask.count_ones()).sum();
        let masks = topology.nodes.iter().flat_map(|node| &node.masks);
        let in_nodes: u32 = masks.map(|(_, mask)| mask.count_ones()).sum();
        assert_eq!((in_groups, in_nodes), (processors, processors));
    }

    #[test]
    fn records_that_are_cut_end_the_list() {
        let records = records().unwrap();
        for end in 0..records.len() {
            parse(&records[..end]);
        }
        assert!(parse(&[0; 64]).groups.is_empty());
    }
}
