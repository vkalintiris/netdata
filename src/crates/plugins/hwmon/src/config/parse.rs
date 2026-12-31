// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns the statements of one file into blocks.
//!
//! A `bus` statement holds only in its file, wherever it stands there, so the i2c bus numbers of
//! the patterns are replaced when the file is complete.

use std::path::Path;
use std::sync::Arc;

use super::expr::Expr;
use super::lex::{Keyword, Lexer, Token};
use super::select::{BusPattern, Selector};
use super::{Block, Config, Warning};
use crate::bus::BusKind;

/// The block that statements go into.
enum Current {
    /// No `chip` statement yet in this file.
    None,
    /// The `chip` statement was broken: what follows it is not meant for the chips before it.
    Broken,
    Block(Block, u32),
}

#[derive(Default)]
struct File {
    /// Bus number and adapter name.
    buses: Vec<(u32, String)>,
    /// Each with the line of its `chip` statement.
    blocks: Vec<(Block, u32)>,
}

impl Config {
    pub(super) fn parse(&mut self, path: &Path, text: &[u8], warnings: &mut Vec<Warning>) {
        let mut warn = |line, message: String| {
            warnings.push(Warning {
                file: path.to_owned(),
                line,
                message,
            });
        };
        let mut file = File::default();
        let mut current = Current::None;

        for statement in Lexer::new(text) {
            let line = statement.line;
            let result = match statement.content {
                Ok((keyword, words)) => file.statement(keyword, &words, line, &mut current),
                Err((keyword, message)) => {
                    if keyword == Some(Keyword::Chip) {
                        file.end_block(&mut current);
                    }
                    Err(message)
                }
            };
            if let Err(message) = result {
                warn(line, message.to_owned());
            }
        }
        if let Current::Block(block, line) = current {
            file.blocks.push((block, line));
        }

        for (mut block, line) in file.blocks {
            for selector in &mut block.chips {
                let BusPattern::Kind(BusKind::I2c, Some(number)) = selector.bus else {
                    continue;
                };
                selector.bus = match file.buses.iter().find(|(n, _)| *n == number) {
                    Some((_, adapter)) => BusPattern::Adapter(adapter.clone()),
                    None => {
                        warn(line, format!("no bus statement declares i2c-{number}"));
                        BusPattern::Nothing
                    }
                };
            }
            self.blocks.push(block);
        }
    }
}

impl File {
    /// What a `chip` line does first: the block above ends, whatever becomes of the line.
    fn end_block(&mut self, current: &mut Current) {
        if let Current::Block(block, line) = std::mem::replace(current, Current::Broken) {
            self.blocks.push((block, line));
        }
    }

    fn statement(
        &mut self,
        keyword: Keyword,
        words: &[Token],
        line: u32,
        current: &mut Current,
    ) -> Result<(), &'static str> {
        const ARGUMENTS: &str = "wrong arguments";

        match keyword {
            Keyword::Bus => {
                let [Token::Name(id), Token::Name(adapter)] = words else {
                    return Err(ARGUMENTS);
                };
                let number = id
                    .strip_prefix("i2c-")
                    .and_then(|n| n.parse().ok())
                    .ok_or("a bus id has the form i2c-N")?;
                self.buses.push((number, adapter.clone()));
            }
            Keyword::Chip => {
                self.end_block(current);
                let chips = words
                    .iter()
                    .map(|word| match word {
                        Token::Name(name) => Selector::parse(name),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
                    .filter(|chips| !chips.is_empty())
                    .ok_or("broken chip name; the statements of this block are ignored")?;
                *current = Current::Block(
                    Block {
                        chips,
                        ..Block::default()
                    },
                    line,
                );
            }
            _ => {
                let block = match current {
                    Current::None => return Err("statement before the first chip statement"),
                    Current::Broken => return Ok(()),
                    Current::Block(block, _) => block,
                };
                let Some((Token::Name(feature), mut rest)) = words.split_first() else {
                    return Err(ARGUMENTS);
                };
                match keyword {
                    Keyword::Label => {
                        let [Token::Name(label)] = rest else {
                            return Err(ARGUMENTS);
                        };
                        block.labels.push((feature.clone(), label.clone()));
                    }
                    Keyword::Ignore => {
                        if !rest.is_empty() {
                            return Err(ARGUMENTS);
                        }
                        block.ignores.push(feature.clone());
                    }
                    Keyword::Compute => {
                        let read = Expr::parse(&mut rest)?;
                        let Some((Token::Symbol(b','), mut write)) = rest.split_first() else {
                            return Err(ARGUMENTS);
                        };
                        Expr::parse(&mut write)?;
                        if !write.is_empty() {
                            return Err(ARGUMENTS);
                        }
                        block.computes.push((feature.clone(), Arc::new(read)));
                    }
                    // Checked, so that mistakes are told, but nothing is ever written to a chip.
                    Keyword::Set => {
                        Expr::parse(&mut rest)?;
                        if !rest.is_empty() {
                            return Err(ARGUMENTS);
                        }
                    }
                    Keyword::Bus | Keyword::Chip => {}
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::config::ChipName;

    fn parse(text: &str) -> (Config, Vec<u32>) {
        let mut config = Config::default();
        let mut warnings = Vec::new();
        config.parse(Path::new("test.conf"), text.as_bytes(), &mut warnings);
        (config, warnings.iter().map(|w| w.line).collect())
    }

    const ADAPTERS: &[(u32, String)] = &[];

    fn chip(driver: &str) -> ChipName<'_> {
        let bus = Bus {
            kind: BusKind::Isa,
            number: 0,
            address: 0x290,
        };
        ChipName {
            driver,
            bus,
            adapters: ADAPTERS,
        }
    }

    fn value(config: &Config, raw: f64) -> Option<f64> {
        let expr = config.compute(&chip("a"), "in0")?;
        expr.eval(raw, &mut |_| Ok(100.0)).ok()
    }

    #[test]
    fn expressions_bind_as_in_sensors_conf() {
        let cases = [
            ("@*((6.8/10)+1)", 2.0, 3.36),
            ("-@*(240/60)", 2.0, -8.0),
            ("@ - 1 - 2", 10.0, 7.0),
            ("1+2*@", 3.0, 7.0),
            ("^@*2", 0.0, 2.0),
            ("`^@", 3.0, 3.0),
            ("--@", 4.0, 4.0),
            (".5*in1_input", 0.0, 50.0),
        ];
        for (expr, raw, expected) in cases {
            let (config, warnings) = parse(&format!("chip \"a-*\"\ncompute in0 {expr}, @\n"));
            assert_eq!(warnings, Vec::<u32>::new(), "{expr}");
            let got = value(&config, raw).unwrap_or(f64::NAN);
            assert!((got - expected).abs() < 1e-9, "{expr}: {got}");
        }
    }

    #[test]
    fn a_broken_line_costs_only_itself() {
        let text = "label in0 early\n\
                    chip \"a-*\"\n\
                    frobnicate in0\n\
                    label in0 10.\n\
                    label in1 \"open\n\
                    label in2 \"two\"\"words\"\n\
                    compute in0 (@, @\n\
                    ignore in3 in4\n\
                    label in5 12V # comment \\\n\
                    label in6 12\n\
                    set in0_min 3 * 0.9\n\
                    label in7 \"\\\"quoted\\\"\"";
        let (config, warnings) = parse(text);

        assert_eq!(warnings, [1, 3, 4, 5, 6, 7, 8, 10]);
        assert_eq!(config.label(&chip("a"), "in5"), Some("12V"));
        assert_eq!(config.label(&chip("a"), "in7"), Some("\"quoted\""));
        assert_eq!(config.label(&chip("a"), "in0"), None);
    }

    #[test]
    fn a_broken_chip_statement_takes_its_block_with_it() {
        let (config, warnings) =
            parse("chip \"a-*\"\nlabel in0 kept\nchip \"nodash\"\nlabel in0 lost\nignore in1\n");

        assert_eq!(warnings, [3]);
        assert_eq!(config.label(&chip("a"), "in0"), Some("kept"));
        assert!(!config.ignores(&chip("a"), "in1"));
    }

    #[test]
    fn a_chip_line_that_cannot_be_read_takes_its_block_with_it_too() {
        for broken in [
            "chip \"a-*",
            "chip \"a-*\" $",
            "chip 10.",
            "chip \"a-*\" \\ x",
        ] {
            let text =
                format!("chip \"a-*\"\nlabel in0 kept\n{broken}\nlabel in0 lost\nignore in1\n");
            let (config, warnings) = parse(&text);

            assert_eq!(warnings, [3], "{broken}");
            assert_eq!(config.label(&chip("a"), "in0"), Some("kept"), "{broken}");
            assert!(!config.ignores(&chip("a"), "in1"), "{broken}");
        }
    }

    #[test]
    fn addresses_may_be_written_with_0x() {
        for address in ["290", "0x290", "0X0290"] {
            let (config, warnings) = parse(&format!("chip \"a-isa-{address}\"\nlabel in0 found\n"));

            assert_eq!(warnings, Vec::<u32>::new(), "{address}");
            assert_eq!(config.label(&chip("a"), "in0"), Some("found"), "{address}");
        }
    }

    #[test]
    fn later_blocks_win_and_lines_continue() {
        let text = "chip \"a-*\" \\\n \"b-*\"\n\
                    label in0 first\n\
                    ignore in1\n\
                    chip \"*-isa-0290\"\n\
                    label in0 \\\n second\n\
                    label in0 third\n\
                    chip \"a-isa-0291\" \"a-pci-*\"\n\
                    label in0 other\n";
        let (config, warnings) = parse(text);

        assert_eq!(warnings, Vec::<u32>::new());
        assert_eq!(config.label(&chip("a"), "in0"), Some("second"));
        assert!(config.ignores(&chip("b"), "in1"));
        assert!(!config.ignores(&chip("c"), "in1"));
    }

    #[test]
    fn bus_numbers_go_by_the_name_of_the_adapter() {
        let text = "chip \"a-i2c-0-48\"\nlabel in0 declared\n\
                    chip \"a-i2c-7-48\"\nlabel in1 undeclared\n\
                    chip \"a-scsi-0-48\"\nlabel in2 literal\n\
                    bus \"i2c-0\" \"SMBus adapter\"\n";
        let (config, warnings) = parse(text);
        assert_eq!(warnings, [3]);

        let adapters = [(3, "SMBus adapter".to_owned()), (7, "other".to_owned())];
        let on = |kind, number| ChipName {
            driver: "a",
            bus: Bus {
                kind,
                number,
                address: 0x48,
            },
            adapters: &adapters,
        };
        assert_eq!(config.label(&on(BusKind::I2c, 3), "in0"), Some("declared"));
        assert_eq!(config.label(&on(BusKind::I2c, 0), "in0"), None);
        assert_eq!(config.label(&on(BusKind::I2c, 7), "in1"), None);
        assert_eq!(config.label(&on(BusKind::Scsi, 0), "in2"), Some("literal"));
    }

    #[test]
    fn the_stock_file_of_netdata_is_understood() {
        // The file comes with a submodule, which need not be checked out.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../collectors/debugfs.plugin/libsensors/vendored/etc/sensors.conf.default"
        );
        let Ok(text) = std::fs::read_to_string(path) else {
            eprintln!("skipped: no {path}");
            return;
        };
        let (config, warnings) = parse(&text);

        assert_eq!(warnings, Vec::<u32>::new());
        assert_eq!(config.label(&chip("it8718"), "in8"), Some("Vbat"));
    }
}
