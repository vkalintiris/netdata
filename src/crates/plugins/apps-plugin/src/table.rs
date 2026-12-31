// SPDX-License-Identifier: GPL-3.0-or-later
//! The tree of processes, as a list in which each parent is before its children.
//!
//! With this order one pass from the front can hand something down from parents, and one from the back can hand something
//! up to them.

use rustc_hash::FxHashMap;

use crate::process::Process;

#[derive(Default)]
#[expect(
    clippy::vec_box,
    reason = "they are large, and the list is sorted often"
)]
pub struct Table {
    list: Vec<Box<Process>>,
    places: FxHashMap<u32, usize>,
}

impl Table {
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Process> + ExactSizeIterator {
        self.list.iter().map(|process| &**process)
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Process> {
        self.list.iter_mut().map(|process| &mut **process)
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn at(&self, place: usize) -> Option<&Process> {
        self.list.get(place).map(|process| &**process)
    }

    pub fn at_mut(&mut self, place: usize) -> Option<&mut Process> {
        self.list.get_mut(place).map(|process| &mut **process)
    }

    pub fn get(&self, id: u32) -> Option<&Process> {
        self.at(*self.places.get(&id)?)
    }

    #[cfg(test)]
    pub fn get_mut(&mut self, id: u32) -> Option<&mut Process> {
        self.at_mut(*self.places.get(&id)?)
    }

    pub fn has(&self, id: u32) -> bool {
        self.places.contains_key(&id)
    }

    pub fn parent_of(&self, process: &Process) -> Option<&Process> {
        self.at(process.parent?)
    }

    /// Adds a process at the end. The order holds again after [`Self::arrange`].
    pub fn push(&mut self, process: Process) {
        self.places.insert(process.id, self.list.len());
        self.list.push(Box::new(process));
    }

    /// Removes the processes that `keep` refuses. The order holds again after [`Self::arrange`].
    pub fn retain(&mut self, mut keep: impl FnMut(&mut Process) -> bool) {
        self.list.retain_mut(|process| keep(process));
    }

    /// Finds the parents, and brings the list into its order.
    pub fn arrange(&mut self) {
        self.index();
        self.find_depths();
        // most are in order already, which this sort makes use of
        self.list.sort_by_key(|process| process.depth);
        self.index();
        for place in 0..self.list.len() {
            let parent = self.at(place).and_then(|process| {
                let parent = *self.places.get(&process.parent_id)?;
                // the first of a loop has none
                (parent < place).then_some(parent)
            });
            if let Some(process) = self.at_mut(place) {
                process.parent = parent;
            }
        }
    }

    fn index(&mut self) {
        self.places.clear();
        let places = self.list.iter().enumerate();
        self.places
            .extend(places.map(|(place, process)| (process.id, place)));
    }

    fn find_depths(&mut self) {
        const UNKNOWN: u32 = u32::MAX;
        for process in self.iter_mut() {
            process.depth = UNKNOWN;
        }
        let mut path = Vec::new();
        for place in 0..self.list.len() {
            // up to an ancestor whose depth is known, or to one without a parent
            let mut next = Some(place);
            let mut depth = 0;
            while let Some(here) = next.and_then(|place| self.at(place)) {
                if here.depth != UNKNOWN {
                    depth = here.depth + 1;
                    break;
                }
                // ids that changed hands during the scan can seem to be ancestors of each other
                if path.len() > self.list.len() {
                    break;
                }
                path.extend(next);
                next = self.places.get(&here.parent_id).copied();
            }
            while let Some(place) = path.pop() {
                if let Some(process) = self.at_mut(place) {
                    process.depth = depth;
                }
                depth += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(processes: &[(u32, u32)]) -> Table {
        let mut table = Table::default();
        for (id, parent_id) in processes {
            let mut process = Process::new(*id);
            process.parent_id = *parent_id;
            table.push(process);
        }
        table.arrange();
        table
    }

    fn check(table: &Table) {
        for (place, process) in table.iter().enumerate() {
            assert!(process.parent.is_none_or(|parent| parent < place));
            assert_eq!(
                table.get(process.id).map(|found| found.id),
                Some(process.id)
            );
        }
    }

    #[test]
    fn parents_come_before_children() {
        // ids can begin again at low numbers, so that a child has a lower one than its parent
        let table = table(&[(5, 900), (900, 1), (7, 5), (1, 0), (2, 0), (30, 2)]);
        check(&table);
        let seven = table.get(7).unwrap();
        assert_eq!(seven.depth, 3);
        assert_eq!(table.parent_of(seven).unwrap().id, 5);
        assert_eq!(table.parent_of(table.get(1).unwrap()).map(|p| p.id), None);
    }

    #[test]
    fn a_parent_that_is_not_there_is_none() {
        let table = table(&[(5, 4), (6, 5)]);
        check(&table);
        assert!(table.get(5).unwrap().parent.is_none());
        assert_eq!(table.get(6).unwrap().depth, 1);
    }

    #[test]
    fn a_loop_is_cut() {
        let table = table(&[(5, 6), (6, 7), (7, 5), (8, 7), (9, 9)]);
        check(&table);
        assert_eq!(table.len(), 5);
        assert!(table.get(9).unwrap().parent.is_none());
    }

    #[test]
    fn removed_processes_are_not_found() {
        let mut table = table(&[(1, 0), (2, 1), (3, 2)]);
        table.retain(|process| process.id != 2);
        table.arrange();
        check(&table);
        assert!(!table.has(2));
        assert!(table.get(3).unwrap().parent.is_none());
    }
}
