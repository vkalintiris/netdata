// SPDX-License-Identifier: GPL-3.0-or-later
//! A YAML document as a tree in which each value knows its place. All scalars stay text: the reader of a field knows what it
//! has to be.
use crate::{Position, Problem};
use saphyr_parser::{Event, Marker, Parser, ScalarStyle, ScanError, Span};
use std::collections::HashMap;

/// Aliases are copies, and a few lines of them can ask for more nodes than there is memory.
const MOST_NODES: usize = 1_000_000;
const DEEPEST: usize = 100;

#[derive(Clone, Debug)]
pub struct Node {
    pub position: Position,
    pub value: Value,
}

#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Text(String),
    List(Vec<Node>),
    Map(Vec<Entry>),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: String,
    pub position: Position,
    pub value: Node,
}

fn position(at: &Marker) -> Position {
    Position {
        line: at.line(),
        column: at.col() + 1,
    }
}

fn problem(position: Position, message: impl Into<String>) -> Problem {
    Problem {
        position,
        message: message.into(),
    }
}

/// The first document of the text, as in Prometheus. None when it is empty.
pub fn parse(text: &str) -> Result<Option<Node>, Problem> {
    let mut reader = Reader {
        parser: Parser::new_from_str(text),
        anchors: HashMap::new(),
        nodes: 0,
    };
    loop {
        match reader.event()?.0 {
            Event::DocumentStart(_) => {
                let (event, span) = reader.event()?;
                return reader.node(event, span, 0).map(Some);
            }
            Event::StreamEnd => return Ok(None),
            _ => {}
        }
    }
}

struct Reader<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    /// The values with an anchor, and how many nodes each has.
    anchors: HashMap<usize, (Node, usize)>,
    nodes: usize,
}

impl<'a> Reader<'a> {
    fn event(&mut self) -> Result<(Event<'a>, Span), Problem> {
        let broken = |error: ScanError| problem(position(error.marker()), error.info());
        let end = || Ok((Event::StreamEnd, Span::empty(Marker::new(0, 1, 0))));
        self.parser.next_event().unwrap_or_else(end).map_err(broken)
    }

    fn count(&mut self, nodes: usize, at: Position) -> Result<(), Problem> {
        self.nodes += nodes;
        if self.nodes > MOST_NODES {
            return Err(problem(at, "the document is too large"));
        }
        Ok(())
    }

    fn node(&mut self, event: Event<'a>, span: Span, depth: usize) -> Result<Node, Problem> {
        let at = position(&span.start);
        let before = self.nodes;
        self.count(1, at)?;
        if depth > DEEPEST {
            return Err(problem(at, "the document is too deep"));
        }
        let (value, anchor) = match event {
            Event::Scalar(text, style, anchor, _) => {
                let null = matches!(&*text, "" | "~" | "null" | "Null" | "NULL");
                let value = if null && style == ScalarStyle::Plain {
                    Value::Null
                } else {
                    Value::Text(text.into_owned())
                };
                (value, anchor)
            }
            Event::SequenceStart(anchor, _) => (Value::List(self.list(depth)?), anchor),
            Event::MappingStart(anchor, _) => (Value::Map(self.map(depth)?), anchor),
            Event::Alias(id) => {
                let Some((node, nodes)) = self.anchors.get(&id).cloned() else {
                    return Err(problem(at, "an alias inside the value that it names"));
                };
                self.count(nodes, at)?;
                return Ok(node);
            }
            _ => return Err(problem(at, "a value is missing")),
        };
        let node = Node {
            position: at,
            value,
        };
        if anchor != 0 {
            let nodes = self.nodes - before;
            self.anchors.insert(anchor, (node.clone(), nodes));
        }
        Ok(node)
    }

    fn list(&mut self, depth: usize) -> Result<Vec<Node>, Problem> {
        let mut nodes = Vec::new();
        loop {
            match self.event()? {
                (Event::SequenceEnd, _) => return Ok(nodes),
                (event, span) => nodes.push(self.node(event, span, depth + 1)?),
            }
        }
    }

    fn map(&mut self, depth: usize) -> Result<Vec<Entry>, Problem> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut lines: HashMap<String, usize> = HashMap::new();
        let mut merged = Vec::new();
        loop {
            let (event, span) = self.event()?;
            if event == Event::MappingEnd {
                break;
            }
            let merge =
                matches!(&event, Event::Scalar(text, ScalarStyle::Plain, ..) if text == "<<");
            let key = self.node(event, span, depth + 1)?;
            let (event, span) = self.event()?;
            let value = self.node(event, span, depth + 1)?;
            let name = match key.value {
                Value::Text(text) => text,
                Value::Null => String::new(),
                _ => return Err(problem(key.position, "a key must be text")),
            };
            if merge {
                merged.push(value);
                continue;
            }
            if let Some(line) = lines.insert(name.clone(), key.position.line) {
                let message = format!("the key \"{name}\" is already on line {line}");
                return Err(problem(key.position, message));
            }
            entries.push(Entry {
                key: name,
                position: key.position,
                value,
            });
        }
        for node in merged {
            merge(&mut entries, &mut lines, node)?;
        }
        Ok(entries)
    }
}

/// `<<: *name`: the keys that the map does not have itself. Of several maps the first one with a key counts.
fn merge(
    entries: &mut Vec<Entry>,
    lines: &mut HashMap<String, usize>,
    node: Node,
) -> Result<(), Problem> {
    match node.value {
        Value::Map(more) => {
            for entry in more {
                if !lines.contains_key(&entry.key) {
                    lines.insert(entry.key.clone(), entry.position.line);
                    entries.push(entry);
                }
            }
            Ok(())
        }
        Value::List(nodes) => nodes.into_iter().try_for_each(|node| match node.value {
            Value::Map(_) => merge(entries, lines, node),
            _ => Err(problem(node.position, "only a map can be merged")),
        }),
        _ => Err(problem(node.position, "only a map can be merged")),
    }
}
