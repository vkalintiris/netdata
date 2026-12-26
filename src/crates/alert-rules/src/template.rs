// SPDX-License-Identifier: GPL-3.0-or-later
//! The texts of a rule: the part of Go's `text/template` that rules use, with the functions of Prometheus for numbers.
//!
//! `{{ $labels.device }} is {{ $value | humanize }}% full`, and `{{ with ... }}` or `{{ if ... }}` with `{{ else }}` and `{{ end }}`.
use std::fmt::Write;

#[derive(Clone, Debug)]
pub struct Template(Vec<Part>);

#[derive(Clone, Debug)]
enum Part {
    Text(String),
    Print(Pipeline),
    Branch {
        /// `with` gives the value of the condition to its body as the dot.
        with: bool,
        condition: Pipeline,
        then: Vec<Part>,
        otherwise: Vec<Part>,
    },
}

/// Each command gets the value of the one before as its last argument.
type Pipeline = Vec<Command>;

#[derive(Clone, Debug)]
struct Command {
    function: Option<Function>,
    arguments: Vec<Term>,
}

#[derive(Clone, Debug)]
enum Term {
    Text(String),
    Number(f64),
    Integer(i64),
    Bool(bool),
    /// The dot, and names after it.
    Dot(Vec<String>),
    /// `$`, which is what the dot is at the start, and names after it.
    Root(Vec<String>),
    Pipeline(Pipeline),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Function {
    Humanize,
    Humanize1024,
    HumanizeDuration,
    HumanizePercentage,
    Printf,
    ToUpper,
    ToLower,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    And,
    Or,
    Not,
}

/// The name, and the fewest and the most arguments.
const FUNCTIONS: [(&str, Function, usize, usize); 16] = {
    use Function::*;
    [
        ("humanize", Humanize, 1, 1),
        ("humanize1024", Humanize1024, 1, 1),
        ("humanizeDuration", HumanizeDuration, 1, 1),
        ("humanizePercentage", HumanizePercentage, 1, 1),
        ("printf", Printf, 1, usize::MAX),
        ("toUpper", ToUpper, 1, 1),
        ("toLower", ToLower, 1, 1),
        ("eq", Equal, 2, 2),
        ("ne", NotEqual, 2, 2),
        ("lt", Less, 2, 2),
        ("le", LessOrEqual, 2, 2),
        ("gt", Greater, 2, 2),
        ("ge", GreaterOrEqual, 2, 2),
        ("and", And, 1, usize::MAX),
        ("or", Or, 1, usize::MAX),
        ("not", Not, 1, 1),
    ]
};

/// What a text can speak of.
pub struct Context<'a> {
    /// In the order of the names.
    pub labels: &'a [(String, String)],
    pub value: f64,
}

#[derive(Clone, Debug)]
enum Datum<'a> {
    Text(String),
    Number(f64),
    Integer(i64),
    Bool(bool),
    Labels(&'a [(String, String)]),
    Everything,
}

impl Template {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut pieces = split(text)?.into_iter();
        let (parts, end) = block(&mut pieces, 0)?;
        match end {
            Stop::Text => Ok(Self(parts)),
            Stop::Else(_) => Err("{{ else }} without {{ if }} or {{ with }}".into()),
            Stop::End => Err("{{ end }} without {{ if }} or {{ with }}".into()),
        }
    }

    /// Whether the text changes with the value of the alert.
    pub fn uses_value(&self) -> bool {
        fn term(term: &Term) -> bool {
            match term {
                // Inside `with` the dot can be a label, but also the value.
                Term::Dot(names) | Term::Root(names) => {
                    names.first().is_none_or(|name| name == "Value")
                }
                Term::Pipeline(commands) => pipeline(commands),
                _ => false,
            }
        }
        fn pipeline(commands: &Pipeline) -> bool {
            commands
                .iter()
                .flat_map(|command| &command.arguments)
                .any(term)
        }
        fn parts(all: &[Part]) -> bool {
            all.iter().any(|part| match part {
                Part::Text(_) => false,
                Part::Print(commands) => pipeline(commands),
                Part::Branch {
                    condition,
                    then,
                    otherwise,
                    ..
                } => pipeline(condition) || parts(then) || parts(otherwise),
            })
        }
        parts(&self.0)
    }

    pub fn expand(&self, context: &Context<'_>) -> Result<String, String> {
        let mut out = String::new();
        write_parts(&self.0, context, &Datum::Everything, &mut out)?;
        Ok(out)
    }
}

enum Piece<'a> {
    Text(&'a str),
    Action(&'a str),
}

/// The texts between the actions, and the actions without their braces.
fn split(mut text: &str) -> Result<Vec<Piece<'_>>, String> {
    let blank = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    let mut pieces = Vec::new();
    while let Some(start) = text.find("{{") {
        let (mut before, mut rest) = (&text[..start], &text[start + 2..]);
        if let Some(after) = rest
            .strip_prefix('-')
            .filter(|rest| rest.starts_with(blank))
        {
            (before, rest) = (before.trim_end_matches(blank), &after[1..]);
        }
        pieces.push(Piece::Text(before));
        // Between the marks of a comment, neither quotes nor braces mean anything.
        let comment = match rest.strip_prefix("/*") {
            Some(inner) => 4 + inner.find("*/").ok_or("a comment without its end")?,
            None => 0,
        };
        let end = comment + action_end(&rest[comment..]).ok_or("an action without }}")?;
        let (mut action, mut after) = (&rest[..end], &rest[end + 2..]);
        if let Some(inner) = action
            .strip_suffix('-')
            .filter(|inner| inner.ends_with(blank))
        {
            (action, after) = (inner, after.trim_start_matches(blank));
        }
        if comment == 0 {
            pieces.push(Piece::Action(action));
        } else if action.len() != comment && !action[comment..].trim_matches(blank).is_empty() {
            return Err("a comment is the whole action".into());
        }
        text = after;
    }
    pieces.push(Piece::Text(text));
    Ok(pieces)
}

/// The place of the braces that end an action, which can also be in a quoted text.
fn action_end(text: &str) -> Option<usize> {
    let (mut quote, mut escaped) = (None, false);
    for (at, byte) in text.bytes().enumerate() {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(b'"') if byte == b'\\' => escaped = true,
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if matches!(byte, b'"' | b'`') => quote = Some(byte),
            None if text[at..].starts_with("}}") => return Some(at),
            None => {}
        }
    }
    None
}

/// What ended a block.
enum Stop {
    Text,
    End,
    /// The branch that follows, as in `{{ else if ... }}`, or None for a plain `{{ else }}`.
    Else(Option<(bool, Pipeline)>),
}

type Pieces<'a> = std::vec::IntoIter<Piece<'a>>;

const DEEPEST: usize = 50;

/// The parts up to the action that ends the block.
fn block(pieces: &mut Pieces<'_>, depth: usize) -> Result<(Vec<Part>, Stop), String> {
    if depth > DEEPEST {
        return Err("the text is nested too deep".into());
    }
    let mut parts = Vec::new();
    while let Some(piece) = pieces.next() {
        let action = match piece {
            Piece::Text("") => continue,
            Piece::Text(text) => {
                parts.push(Part::Text(text.into()));
                continue;
            }
            Piece::Action(action) => action,
        };
        let mut words = words(action)?.into_iter().peekable();
        let word = match words.peek() {
            Some(Word::Name(name)) => name.clone(),
            _ => String::new(),
        };
        match &*word {
            "if" | "with" => {
                words.next();
                let condition = pipeline(&mut words, 0)?;
                parts.push(branch(word == "with", condition, pieces, depth)?);
            }
            "else" => {
                words.next();
                let next = match words.next() {
                    None => None,
                    Some(Word::Name(name)) if name == "if" || name == "with" => {
                        Some((name == "with", pipeline(&mut words, 0)?))
                    }
                    Some(_) => return Err("{{ else }} takes only if or with".into()),
                };
                return Ok((parts, Stop::Else(next)));
            }
            "end" if words.len() == 1 => return Ok((parts, Stop::End)),
            "range" | "define" | "template" | "block" | "break" | "continue" => {
                return Err(format!("{{{{ {word} }}}} is not supported"));
            }
            _ => parts.push(Part::Print(pipeline(&mut words, 0)?)),
        }
    }
    Ok((parts, Stop::Text))
}

fn branch(
    with: bool,
    condition: Pipeline,
    pieces: &mut Pieces<'_>,
    depth: usize,
) -> Result<Part, String> {
    let open = || "{{ if }} or {{ with }} without {{ end }}".to_string();
    let (then, end) = block(pieces, depth + 1)?;
    let otherwise = match end {
        Stop::Text => return Err(open()),
        Stop::End => Vec::new(),
        Stop::Else(Some((with, condition))) => vec![branch(with, condition, pieces, depth + 1)?],
        Stop::Else(None) => match block(pieces, depth + 1)? {
            (parts, Stop::End) => parts,
            (_, Stop::Else(_)) => return Err("a second {{ else }}".into()),
            (_, Stop::Text) => return Err(open()),
        },
    };
    Ok(Part::Branch {
        with,
        condition,
        then,
        otherwise,
    })
}

#[derive(Clone, Debug)]
enum Word {
    Term(Term),
    Name(String),
    Pipe,
    Open,
    Close,
}

fn words(action: &str) -> Result<Vec<Word>, String> {
    let mut words = Vec::new();
    let mut rest = action.trim_start();
    while let Some(first) = rest.chars().next() {
        let length = match first {
            '|' | '(' | ')' => {
                words.push(match first {
                    '|' => Word::Pipe,
                    '(' => Word::Open,
                    _ => Word::Close,
                });
                1
            }
            '"' | '`' => {
                let (text, length) = quoted(rest)?;
                words.push(Word::Term(Term::Text(text)));
                length
            }
            _ => {
                let ends = |c: char| c.is_whitespace() || matches!(c, '|' | '(' | ')' | '"' | '`');
                let length = rest.find(ends).unwrap_or(rest.len());
                words.push(word(&rest[..length])?);
                length
            }
        };
        rest = rest[length..].trim_start();
    }
    Ok(words)
}

/// The text between quotes, and its length with them. Between backquotes nothing has a special meaning.
fn quoted(source: &str) -> Result<(String, usize), String> {
    let open = || "a text without its end quote".to_string();
    if let Some(raw) = source.strip_prefix('`') {
        let end = raw.find('`').ok_or_else(open)?;
        return Ok((raw[..end].into(), end + 2));
    }
    let mut text = String::new();
    let mut characters = source.char_indices().skip(1);
    while let Some((at, c)) = characters.next() {
        match c {
            '"' => return Ok((text, at + 1)),
            '\\' => text.push(match characters.next().ok_or_else(open)?.1 {
                'n' => '\n',
                't' => '\t',
                same @ ('"' | '\\') => same,
                other => return Err(format!("\\{other} in a text is not supported")),
            }),
            _ => text.push(c),
        }
    }
    Err(open())
}

fn word(source: &str) -> Result<Word, String> {
    let names = |rest: &str| -> Result<Vec<String>, String> {
        let correct = |name: &str| {
            !name.is_empty()
                && name.chars().all(|c| c == '_' || c.is_alphanumeric())
                && !name.starts_with(|c: char| c.is_numeric())
        };
        match rest.strip_prefix('.') {
            None if rest.is_empty() => Ok(Vec::new()),
            Some(rest) if rest.split('.').all(correct) => {
                Ok(rest.split('.').map(Into::into).collect())
            }
            _ => Err(format!("{source} is not a name")),
        }
    };
    if source == "." {
        return Ok(Word::Term(Term::Dot(Vec::new())));
    }
    if source.starts_with('.') && !source[1..].starts_with(|c: char| c.is_ascii_digit()) {
        return Ok(Word::Term(Term::Dot(names(source)?)));
    }
    if let Some(variable) = source.strip_prefix('$') {
        let (name, rest) = variable.split_at(variable.find('.').unwrap_or(variable.len()));
        let mut path = match name {
            "" => Vec::new(),
            "labels" => vec!["Labels".into()],
            "value" => vec!["Value".into()],
            _ => {
                return Err(format!(
                    "${name} is not known; there are $labels and $value"
                ));
            }
        };
        path.extend(names(rest)?);
        let known = match &path[..] {
            [] => true,
            [first, rest @ ..] => match &**first {
                "Labels" => rest.len() <= 1,
                "Value" => rest.is_empty(),
                _ => false,
            },
        };
        if !known {
            return Err(format!(
                "{source} is not known; there are $labels and $value"
            ));
        }
        return Ok(Word::Term(Term::Root(path)));
    }
    if source.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) {
        if let Ok(number) = source.parse() {
            return Ok(Word::Term(Term::Integer(number)));
        }
        let number = source
            .parse()
            .map_err(|_| format!("{source} is not a number"))?;
        return Ok(Word::Term(Term::Number(number)));
    }
    Ok(match source {
        "true" | "false" => Word::Term(Term::Bool(source == "true")),
        _ => Word::Name(source.into()),
    })
}

type Words = std::iter::Peekable<std::vec::IntoIter<Word>>;

/// `depth`: how many parentheses are open. This reads the closing one of the last.
fn pipeline(words: &mut Words, depth: usize) -> Result<Pipeline, String> {
    if depth > DEEPEST {
        return Err("the text is nested too deep".into());
    }
    let inside = depth > 0;
    let mut commands: Pipeline = Vec::new();
    loop {
        let mut function = None;
        let mut arguments = Vec::new();
        let more = loop {
            match words.next() {
                Some(Word::Term(term)) => arguments.push(term),
                Some(Word::Open) => arguments.push(Term::Pipeline(pipeline(words, depth + 1)?)),
                Some(Word::Name(name)) if function.is_none() && arguments.is_empty() => {
                    let known = FUNCTIONS.iter().find(|known| known.0 == name);
                    function = Some(known.ok_or(format!("the function {name} is not supported"))?);
                }
                Some(Word::Name(name)) => return Err(format!("{name} is not a value")),
                Some(Word::Pipe) => break true,
                Some(Word::Close) if inside => break false,
                Some(Word::Close) => return Err("a ) without its (".into()),
                None if inside => return Err("a ( without its )".into()),
                None => break false,
            }
        };
        let given = arguments.len() + usize::from(!commands.is_empty());
        match function {
            None if commands.is_empty() && given == 0 => return Err("a value is missing".into()),
            None if !commands.is_empty() => return Err("only a function can follow a |".into()),
            None if given > 1 => return Err("only a function takes arguments".into()),
            Some((name, _, fewest, most)) if given < *fewest || given > *most => {
                return Err(format!("{name} has a wrong number of arguments"));
            }
            _ => {}
        }
        if let (Some((_, Function::Printf, ..)), Some(Term::Text(format))) =
            (function, arguments.first())
        {
            printf(format, &[])?;
        }
        commands.push(Command {
            function: function.map(|known| known.1),
            arguments,
        });
        if !more {
            return Ok(commands);
        }
    }
}

fn write_parts<'a>(
    parts: &[Part],
    context: &Context<'a>,
    dot: &Datum<'a>,
    out: &mut String,
) -> Result<(), String> {
    for part in parts {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Print(commands) => out.push_str(&run(commands, context, dot)?.text()?),
            Part::Branch {
                with,
                condition,
                then,
                otherwise,
            } => {
                let value = run(condition, context, dot)?;
                if !value.is_true() {
                    write_parts(otherwise, context, dot, out)?;
                } else {
                    write_parts(then, context, if *with { &value } else { dot }, out)?;
                }
            }
        }
    }
    Ok(())
}

fn run<'a>(
    commands: &Pipeline,
    context: &Context<'a>,
    dot: &Datum<'a>,
) -> Result<Datum<'a>, String> {
    let mut last = None;
    for command in commands {
        let mut arguments = Vec::new();
        for term in &command.arguments {
            arguments.push(evaluate(term, context, dot)?);
        }
        arguments.extend(last.take());
        last = Some(match command.function {
            None => arguments.remove(0),
            Some(function) => call(function, arguments)?,
        });
    }
    Ok(last.expect("a pipeline has a command"))
}

fn evaluate<'a>(term: &Term, context: &Context<'a>, dot: &Datum<'a>) -> Result<Datum<'a>, String> {
    let (mut value, names) = match term {
        Term::Text(text) => return Ok(Datum::Text(text.clone())),
        Term::Number(number) => return Ok(Datum::Number(*number)),
        Term::Integer(number) => return Ok(Datum::Integer(*number)),
        Term::Bool(value) => return Ok(Datum::Bool(*value)),
        Term::Pipeline(commands) => return run(commands, context, dot),
        Term::Dot(names) => (dot.clone(), names),
        Term::Root(names) => (Datum::Everything, names),
    };
    for name in names {
        value = match (value, &**name) {
            (Datum::Everything, "Labels") => Datum::Labels(context.labels),
            (Datum::Everything, "Value") => Datum::Number(context.value),
            (Datum::Labels(labels), _) => {
                let found = labels.iter().find(|label| label.0 == *name);
                Datum::Text(found.map_or_else(String::new, |label| label.1.clone()))
            }
            _ => return Err(format!(".{name} is not known here")),
        };
    }
    Ok(value)
}

fn call(function: Function, arguments: Vec<Datum<'_>>) -> Result<Datum<'_>, String> {
    use std::cmp::Ordering::{Equal, Less};
    let first = &arguments[0];
    let ordered = |expected: &[std::cmp::Ordering]| {
        let order = match (first, &arguments[1]) {
            (Datum::Text(a), Datum::Text(b)) => Some(a.cmp(b)),
            (Datum::Bool(a), Datum::Bool(b)) => Some(a.cmp(b)),
            (a, b) => a.number()?.partial_cmp(&b.number()?),
        };
        Ok::<_, String>(Datum::Bool(
            order.is_some_and(|order| expected.contains(&order)),
        ))
    };
    Ok(match function {
        Function::Humanize => Datum::Text(humanize(first.number()?)),
        Function::Humanize1024 => Datum::Text(humanize_1024(first.number()?)),
        Function::HumanizeDuration => Datum::Text(humanize_duration(first.number()?)),
        Function::HumanizePercentage => {
            Datum::Text(general(first.number()? * 100.0, Some(4)) + "%")
        }
        Function::ToUpper => Datum::Text(first.text()?.to_uppercase()),
        Function::ToLower => Datum::Text(first.text()?.to_lowercase()),
        Function::Printf => Datum::Text(printf(&first.text()?, &arguments[1..])?),
        Function::Equal => ordered(&[Equal])?,
        Function::NotEqual => ordered(&[Equal])?.negated(),
        Function::Less => ordered(&[Less])?,
        Function::LessOrEqual => ordered(&[Less, Equal])?,
        // Go defines these two as the opposite of the others, so they are true for NaN.
        Function::Greater => ordered(&[Less, Equal])?.negated(),
        Function::GreaterOrEqual => ordered(&[Less])?.negated(),
        Function::Not => first.clone().negated(),
        // The value that decides, or the last one.
        Function::And | Function::Or => {
            let decides = |value: &Datum<'_>| value.is_true() == (function == Function::Or);
            let at = arguments.iter().position(decides);
            arguments[at.unwrap_or(arguments.len() - 1)].clone()
        }
    })
}

impl Datum<'_> {
    fn is_true(&self) -> bool {
        match self {
            Datum::Text(text) => !text.is_empty(),
            Datum::Number(number) => *number != 0.0,
            Datum::Integer(number) => *number != 0,
            Datum::Bool(value) => *value,
            Datum::Labels(labels) => !labels.is_empty(),
            Datum::Everything => true,
        }
    }

    fn negated(self) -> Self {
        Datum::Bool(!self.is_true())
    }

    fn number(&self) -> Result<f64, String> {
        match self {
            Datum::Number(number) => Ok(*number),
            Datum::Integer(number) => Ok(*number as f64),
            Datum::Text(text) => text
                .parse()
                .map_err(|_| format!("\"{text}\" is not a number")),
            _ => Err("a number is expected".into()),
        }
    }

    /// As Go writes a value that does not fit.
    fn with_type(&self) -> Result<String, String> {
        let kind = match self {
            Datum::Text(_) => "string",
            Datum::Number(_) => "float64",
            Datum::Integer(_) => "int",
            Datum::Bool(_) => "bool",
            Datum::Labels(_) | Datum::Everything => return Err("printf takes one value".into()),
        };
        Ok(format!("{kind}={}", self.text()?))
    }

    fn text(&self) -> Result<String, String> {
        Ok(match self {
            Datum::Text(text) => text.clone(),
            Datum::Number(number) => general(*number, None),
            Datum::Integer(number) => number.to_string(),
            Datum::Bool(value) => value.to_string(),
            Datum::Labels(labels) => {
                let all: Vec<_> = labels
                    .iter()
                    .map(|(name, value)| format!("{name}:{value}"))
                    .collect();
                format!("map[{}]", all.join(" "))
            }
            Datum::Everything => return Err("the dot is no text here".into()),
        })
    }
}

/// Go's `%g`, with a number of digits or with as many as the number needs.
fn general(value: f64, digits: Option<usize>) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    let scientific = match digits {
        Some(digits) => format!("{value:.*e}", digits.max(1) - 1),
        None => format!("{value:e}"),
    };
    let (mantissa, exponent) = scientific.split_once('e').expect("an exponent");
    let exponent: i32 = exponent.parse().expect("an exponent");
    let mantissa = match mantissa.contains('.') {
        true => mantissa.trim_end_matches('0').trim_end_matches('.'),
        false => mantissa,
    };
    if exponent < -4 || exponent >= digits.map_or(6, |digits| digits.max(1) as i32) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    let significant = mantissa.bytes().filter(u8::is_ascii_digit).count() as i32;
    format!("{value:.*}", (significant - 1 - exponent).max(0) as usize)
}

fn scaled(mut value: f64, base: f64, prefixes: &[&str]) -> (f64, String) {
    let mut prefix = "";
    for next in prefixes {
        if value.abs() < base {
            break;
        }
        prefix = next;
        value /= base;
    }
    (value, prefix.into())
}

fn small(mut value: f64) -> (f64, String) {
    let mut prefix = "";
    for next in ["m", "u", "n", "p", "f", "a", "z", "y"] {
        if value.abs() >= 1.0 {
            break;
        }
        prefix = next;
        value *= 1000.0;
    }
    (value, prefix.into())
}

fn humanize(value: f64) -> String {
    let (value, prefix) = if value == 0.0 || !value.is_finite() {
        (value, String::new())
    } else if value.abs() >= 1.0 {
        scaled(value, 1000.0, &["k", "M", "G", "T", "P", "E", "Z", "Y"])
    } else {
        small(value)
    };
    general(value, Some(4)) + &prefix
}

fn humanize_1024(value: f64) -> String {
    if value.abs() <= 1.0 || !value.is_finite() {
        return general(value, Some(4));
    }
    let (value, prefix) = scaled(
        value,
        1024.0,
        &["ki", "Mi", "Gi", "Ti", "Pi", "Ei", "Zi", "Yi"],
    );
    general(value, Some(4)) + &prefix
}

fn humanize_duration(value: f64) -> String {
    if !value.is_finite() {
        return general(value, Some(4));
    }
    if value == 0.0 || value.abs() < 1.0 {
        let (value, prefix) = if value == 0.0 {
            (value, String::new())
        } else {
            small(value)
        };
        return general(value, Some(4)) + &prefix + "s";
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let whole = value.abs() as i64;
    let (days, hours) = (whole / 86_400, whole / 3600 % 24);
    let (minutes, seconds) = (whole / 60 % 60, whole % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{sign}{}s", general(value.abs(), Some(4))),
        (0, 0, _) => format!("{sign}{minutes}m {seconds}s"),
        (0, ..) => format!("{sign}{hours}h {minutes}m {seconds}s"),
        _ => format!("{sign}{days}d {hours}h {minutes}m {seconds}s"),
    }
}

/// A value that does not fit its verb, or is missing, is written as Go writes it. Only a wrong format is an error.
fn printf(format: &str, arguments: &[Datum<'_>]) -> Result<String, String> {
    let mut out = String::new();
    let mut arguments = arguments.iter();
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let flags = rest.len() - rest.trim_start_matches(['+', '-', '0', ' ']).len();
        let (flags, after) = rest.split_at(flags);
        let (width, after) = digits(after)?;
        let (precision, after) = match after.strip_prefix('.') {
            Some(after) => {
                digits(after).map(|(digits, after)| (Some(digits.unwrap_or(0)), after))?
            }
            None => (None, after),
        };
        let verb = after.chars().next().ok_or("a % without its letter")?;
        rest = &after[verb.len_utf8()..];
        if verb == '%' {
            out.push('%');
            continue;
        }
        if !"vsdgf".contains(verb) {
            return Err(format!("printf does not know %{verb} here"));
        }
        let Some(argument) = arguments.next() else {
            write!(out, "%!{verb}(MISSING)").expect("a String takes all");
            continue;
        };
        let numeric = !matches!(argument, Datum::Text(_));
        let mut text = match (verb, argument) {
            ('v' | 's', Datum::Text(text)) => match precision {
                Some(most) => text.chars().take(most).collect(),
                None => text.clone(),
            },
            ('v' | 'd', Datum::Integer(number)) => number.to_string(),
            ('v' | 'g', Datum::Number(number)) => general(*number, precision),
            ('f', Datum::Number(number)) if number.is_finite() => {
                format!("{number:.*}", precision.unwrap_or(6))
            }
            ('f', Datum::Number(number)) => general(*number, None),
            ('v', _) => argument.text()?,
            _ => {
                write!(out, "%!{verb}({})", argument.with_type()?).expect("a String takes all");
                continue;
            }
        };
        if numeric && flags.contains('+') && !text.starts_with(['+', '-']) {
            text.insert(0, '+');
        } else if numeric && flags.contains(' ') && !text.starts_with(['+', '-']) {
            text.insert(0, ' ');
        }
        let missing = width.unwrap_or(0).saturating_sub(text.chars().count());
        let finite = text.ends_with(|c: char| c.is_ascii_digit());
        if flags.contains('-') {
            write!(out, "{text}{:missing$}", "").expect("a String takes all");
        } else if flags.contains('0') && numeric && finite {
            let sign = usize::from(text.starts_with(['+', '-', ' ']));
            text.insert_str(sign, &"0".repeat(missing));
            out.push_str(&text);
        } else {
            write!(out, "{:missing$}{text}", "").expect("a String takes all");
        }
    }
    out.push_str(rest);
    let extra = arguments.map(Datum::with_type);
    let extra = extra.collect::<Result<Vec<_>, _>>()?;
    if !extra.is_empty() {
        write!(out, "%!(EXTRA {})", extra.join(", ")).expect("a String takes all");
    }
    Ok(out)
}

/// The number at the start of the text, and what follows it. A text must not ask for more characters than anybody reads.
fn digits(text: &str) -> Result<(Option<usize>, &str), String> {
    let count = text.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, rest) = text.split_at(count);
    match digits.parse() {
        _ if digits.is_empty() => Ok((None, rest)),
        Ok(number) if number <= 1000 => Ok((Some(number), rest)),
        _ => Err("printf has a number above 1000".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, Template};

    fn expand(text: &str, value: f64) -> String {
        let labels = [("device", "sda"), ("mount_point", "/")]
            .map(|(name, value)| (name.into(), value.into()));
        let context = Context {
            labels: &labels,
            value,
        };
        Template::parse(text)
            .and_then(|text| text.expand(&context))
            .unwrap_or_else(|error| format!("error: {error}"))
    }

    #[test]
    fn what_rules_use() {
        for (text, value, expected) in [
            (
                "Disk {{ $labels.device }} is {{ $value | printf \"%.1f\" }}% full",
                91.25,
                "Disk sda is 91.2% full",
            ),
            (
                "{{ .Labels.device }} {{.Value}} {{ $.Labels.none }}.",
                0.1,
                "sda 0.1 .",
            ),
            ("{{ with $labels }}{{ .mount_point }}{{ end }}", 1.0, "/"),
            (
                "{{ with $labels.none }}{{ . }}{{ else }}no{{ end }}",
                1.0,
                "no",
            ),
            (
                "{{ if gt $value 5.0 }}much{{ else if eq $value 5.0 }}five{{ else }}little{{ end }}",
                5.0,
                "five",
            ),
            ("a {{- /* a comment */ -}} b", 1.0, "ab"),
            ("a {{- $value -}} b", 1.0, "a1b"),
            ("{{/* }} and \" are nothing here */}}a", 1.0, "a"),
            (
                "{{ printf \"%d %s\" $value }}",
                95.0,
                "%!d(float64=95) %!s(MISSING)",
            ),
            (
                "{{ printf \"%s\" $labels.device 3 true }}",
                1.0,
                "sda%!(EXTRA int=3, bool=true)",
            ),
            ("{{ $labels }}", 1.0, "map[device:sda mount_point:/]"),
            ("{{ \"}}\" }}", 1.0, "}}"),
            ("{{ (printf \"%05.1f\" $value) | toUpper }}", -2.5, "-02.5"),
        ] {
            assert_eq!(expand(text, value), expected, "{text}");
        }
    }

    #[test]
    fn what_is_refused() {
        for text in [
            "{{ $value",
            "{{ end }}",
            "{{ if $value }}",
            "{{ else }}",
            "{{ }}",
            "{{ query \"up\" }}",
            "{{ range $labels }}{{ end }}",
            "{{ $other }}",
            "{{ $value | 5 }}",
            "{{ humanize }}",
            "{{ $labels.a.b }}",
            "{{ ( $value }}",
            "{{ \"a }}",
            "{{ $value | printf \"%x\" }}",
            "{{ printf \"%2000d\" $value }}",
            "{{/* a",
            "{{/* a */ $value }}",
        ] {
            assert!(Template::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn which_texts_change_with_the_value() {
        for (text, uses) in [
            ("{{ $value }}", true),
            ("{{ $labels.device }}", false),
            (
                "{{ if $labels.device }}{{ (printf \"%f\" .Value) }}{{ end }}",
                true,
            ),
            ("{{ . }}", true),
        ] {
            assert_eq!(
                Template::parse(text).expect("a correct text").uses_value(),
                uses,
                "{text}"
            );
        }
    }
}
