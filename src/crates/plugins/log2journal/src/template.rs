// SPDX-License-Identifier: GPL-3.0-or-later
//! Text with `${name}` variables, as the values of injections and rewrite rules have it.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Variable(String),
}

#[derive(Clone, Debug)]
pub struct Template {
    source: String,
    parts: Vec<Part>,
}

impl Template {
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut rest = source;
        while let Some((text, variable)) = rest.split_once("${") {
            let Some((name, after)) = variable.split_once('}') else {
                return Err(format!(
                    "Error: Missing closing brace in replacement pattern: {source}"
                ));
            };
            if !text.is_empty() {
                parts.push(Part::Text(text.to_owned()));
            }
            parts.push(Part::Variable(name.to_owned()));
            rest = after;
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_owned()));
        }

        Ok(Self {
            source: source.to_owned(),
            parts,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn parts(&self) -> &[Part] {
        &self.parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Part {
        Part::Text(s.to_owned())
    }

    fn variable(s: &str) -> Part {
        Part::Variable(s.to_owned())
    }

    #[test]
    fn splits_text_and_variables() {
        let t = Template::parse("$a ${B}-${}${C}$").unwrap();
        assert_eq!(
            t.parts(),
            [
                text("$a "),
                variable("B"),
                text("-"),
                variable(""),
                variable("C"),
                text("$")
            ]
        );
    }

    #[test]
    fn a_variable_has_to_be_closed() {
        assert!(Template::parse("x ${A").is_err());
        assert!(Template::parse("").unwrap().parts().is_empty());
    }
}
