// SPDX-License-Identifier: GPL-3.0-or-later
//! What `sensors.conf` says, and the questions that a scan asks about it.
//!
//! A configuration is a list of blocks, each headed by a `chip` statement with patterns of chip
//! names. All blocks that match a chip count. For `label` and `compute` a later block wins over an
//! earlier one; an `ignore` of any block counts.

mod expr;
mod files;
mod lex;
mod parse;
mod select;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) use expr::Expr;
pub use files::ConfigDirs;
pub(crate) use select::ChipName;
use select::Selector;

#[derive(Debug, Default)]
pub struct Config {
    blocks: Vec<Block>,
}

/// The statements under one `chip` statement.
#[derive(Debug, Default)]
struct Block {
    chips: Vec<Selector>,
    labels: Vec<(String, String)>,
    ignores: Vec<String>,
    /// Feature and the expression for reading; the one for writing is of no use here.
    computes: Vec<(String, Arc<Expr>)>,
}

/// Something in the configuration that was left out. The rest of it counts.
#[derive(Debug)]
pub struct Warning {
    pub file: PathBuf,
    /// 0 if it is about the whole file.
    pub line: u32,
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.file.display())?;
        if self.line > 0 {
            write!(f, ":{}", self.line)?;
        }
        write!(f, ": {}", self.message)
    }
}

impl Config {
    fn matching<'s, 'c>(
        &'s self,
        chip: &'c ChipName<'c>,
    ) -> impl DoubleEndedIterator<Item = &'s Block> {
        self.blocks
            .iter()
            .filter(move |block| block.chips.iter().any(|selector| selector.matches(chip)))
    }

    pub(crate) fn label(&self, chip: &ChipName<'_>, feature: &str) -> Option<&str> {
        self.matching(chip).rev().find_map(|block| {
            let (_, label) = block.labels.iter().find(|(name, _)| name == feature)?;
            Some(label.as_str())
        })
    }

    pub(crate) fn ignores(&self, chip: &ChipName<'_>, feature: &str) -> bool {
        self.matching(chip)
            .any(|block| block.ignores.iter().any(|name| name == feature))
    }

    pub(crate) fn compute(&self, chip: &ChipName<'_>, feature: &str) -> Option<Arc<Expr>> {
        self.matching(chip).rev().find_map(|block| {
            let (_, expr) = block.computes.iter().find(|(name, _)| name == feature)?;
            Some(Arc::clone(expr))
        })
    }
}
