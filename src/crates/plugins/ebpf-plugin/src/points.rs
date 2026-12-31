// SPDX-License-Identifier: GPL-3.0-or-later
//! Where programs are attached.

/// A place in the kernel. Whether the program runs before or after a function is a property of the program, not of the place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook<'a> {
    Function(&'a str),
    /// The larger half of a function that the compiler split. Where that exists, the kernel calls it in place of the whole.
    Part(&'a str),
    /// The function behind a system call: its name depends on the kernel.
    Syscall(&'a str),
    Tracepoint {
        category: &'a str,
        name: &'a str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice<'a> {
    pub program: &'a str,
    pub hook: Hook<'a>,
}

/// One thing to count. Kernels name the same function differently over the years, so a point has alternatives: the first that can be attached
/// is taken, the others are left out, since two at a time would count twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Point<'a> {
    pub required: bool,
    pub one_of: Vec<Choice<'a>>,
}

impl<'a> Point<'a> {
    pub fn required(program: &'a str, hook: Hook<'a>) -> Self {
        Self {
            required: true,
            one_of: vec![Choice { program, hook }],
        }
    }

    pub fn optional(program: &'a str, hook: Hook<'a>) -> Self {
        Self {
            required: false,
            one_of: vec![Choice { program, hook }],
        }
    }

    pub fn or(mut self, program: &'a str, hook: Hook<'a>) -> Self {
        self.one_of.push(Choice { program, hook });
        self
    }
}
