// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes as a tree with their targets, for those who write `apps_groups.conf`.

use std::{cmp::Reverse, fmt::Write as _};

use crate::{accounting::Accounting, process::Process, system::System};

pub fn tree<S: System>(accounting: &Accounting<S>) -> String {
    let table = &accounting.scanner.table;
    let mut children = vec![Vec::new(); table.len()];
    let mut roots = Vec::new();
    for (place, process) in table.iter().enumerate() {
        let siblings = process.parent.and_then(|parent| children.get_mut(parent));
        siblings.unwrap_or(&mut roots).push(place);
    }

    // the last one of a list is shown first
    let sort = |places: &mut Vec<usize>| {
        places.sort_by_key(|place| Reverse(table.at(*place).map(|process| process.id)));
    };
    sort(&mut roots);
    let mut waiting = roots;
    let mut text = String::new();
    while let Some(place) = waiting.pop() {
        if let Some(process) = table.at(place) {
            line(&mut text, accounting, process);
        }
        if let Some(children) = children.get_mut(place) {
            sort(children);
            waiting.append(children);
        }
    }
    text
}

fn line<S: System>(text: &mut String, accounting: &Accounting<S>, process: &Process) {
    if let Some(depth) = process.depth.checked_sub(1) {
        let _ = write!(text, "{:1$} \\_ ", "", depth as usize * 4);
    }
    let targets = &accounting.families.apps.targets;
    let target = process.member.app.and_then(|id| targets.get(id));
    let target = target.map_or("-", |target| &target.name);
    let command_line = if accounting.system.caller_may_see_arguments(process.user) {
        String::from_utf8_lossy(&process.identity.command_line)
    } else {
        "(only for its user and root)".into()
    };
    if S::KNOWN.titles {
        let (name, title) = (process.name(), process.identity.title_or_name());
        let _ = writeln!(
            text,
            "[{}] {name} (name: {title}) [{target}]: {command_line}",
            process.id
        );
        return;
    }
    let _ = writeln!(
        text,
        "[{}] orig: '{}' new: '{}' [target: {target}]: cmdline: {command_line}",
        process.id,
        String::from_utf8_lossy(&process.identity.command),
        process.name(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{function::tests::accounting, options::Settings};

    #[test]
    fn the_tree_shows_targets() {
        let text = tree(&accounting(Settings::DEFAULT));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "[1] orig: 'init' new: 'init' [target: init]: cmdline: init"
        );
        assert_eq!(
            lines[1],
            " \\_ [5] orig: 'web' new: 'web' [target: site]: cmdline: web"
        );
        assert!(
            lines[2].starts_with("     \\_ [6] orig: 'worker'"),
            "{}",
            lines[2]
        );
    }
}
