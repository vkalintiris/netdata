// SPDX-License-Identifier: GPL-3.0-or-later

use super::arguments::{batch_line, command_line};
use super::line::{without_shell, words};
use super::paths::{Kind, kind, native};
use super::*;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn line_of(args: &[&str]) -> String {
    let args: Vec<_> = args.iter().map(|arg| wide(arg)).collect();
    let line = command_line(&wide(r"C:\a b\x.exe"), args.iter().map(Vec::as_slice));
    String::from_utf16(&line).unwrap()
}

/// Splits what follows the program as the C runtime of Microsoft does, by its documentation ("Parsing C command-line
/// arguments").
fn split_as_microsoft(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| " \t".contains(*c)).is_some() {}
        if chars.peek().is_none() {
            return words;
        }
        let (mut word, mut quoted) = (String::new(), false);
        while let Some(c) = chars.next_if(|c| quoted || !" \t".contains(*c)) {
            let mut backslashes = 0;
            let mut c = Some(c);
            while c == Some('\\') {
                backslashes += 1;
                c = chars.next_if(|c| "\\\"".contains(*c));
            }
            if c != Some('"') {
                word.extend(std::iter::repeat_n('\\', backslashes));
                word.extend(c);
                continue;
            }
            word.extend(std::iter::repeat_n('\\', backslashes / 2));
            if backslashes % 2 == 1 || (quoted && chars.next_if_eq(&'"').is_some()) {
                word.push('"');
            } else {
                quoted = !quoted;
            }
        }
        words.push(word);
    }
}

#[test]
fn arguments_become_a_command_line() {
    for (arg, written) in [
        ("1", "1"),
        ("-c", "-c"),
        ("", r#""""#),
        ("a b", r#""a b""#),
        ("a\tb", "\"a\tb\""),
        ("a\nb", "\"a\nb\""),
        (r"C:\dir\file", r"C:\dir\file"),
        (r"C:\dir\", r"C:\dir\"),
        (r"C:\my dir\", r#""C:\my dir\\""#),
        (r"C:\my dir\\", r#""C:\my dir\\\\""#),
        (r"\\server\share", r"\\server\share"),
        (r"\\server\my share", r#""\\server\my share""#),
        (r#"say "hi""#, r#""say \"hi\"""#),
        (r#"""#, r#""\"""#),
        (r#"\""#, r#""\\\"""#),
        (r#"a\\"b"#, r#""a\\\\\"b""#),
        (r#"{"a":1}"#, r#""{\"a\":1}""#),
        ("it's", "it's"),
        ("%PATH%", "%PATH%"),
        ("a&b|c>d^e", "a&b|c>d^e"),
        ("größe 1", r#""größe 1""#),
        ("🙂", "🙂"),
    ] {
        let line = line_of(&[arg]);
        let rest = line.strip_prefix(r#""C:\a b\x.exe" "#).unwrap();
        assert_eq!(rest, written, "{arg}");
        assert_eq!(split_as_microsoft(rest), [arg], "{arg}");
    }
    assert_eq!(line_of(&[]), r#""C:\a b\x.exe""#);
    let several = ["", r"a b\", r#""c"#, "d", " "];
    let line = line_of(&several);
    assert_eq!(split_as_microsoft(&line)[1..], several);
}

/// Every text of up to five of the characters that matter.
#[test]
fn every_short_argument_comes_back() {
    let mut texts = vec![String::new()];
    let mut from = 0;
    for _ in 0..5 {
        let until = texts.len();
        for at in from..until {
            for c in ['\\', '"', ' ', 'x'] {
                texts.push(format!("{}{c}", texts[at]));
            }
        }
        from = until;
    }
    assert!(texts.len() > 1000);
    for text in &texts {
        let line = line_of(&[text, "end"]);
        assert_eq!(split_as_microsoft(&line)[1..], [text.as_str(), "end"]);
    }
}

#[test]
fn arguments_of_batch_files_run_nothing() {
    let batch = |args: &[&str]| {
        let args: Vec<_> = args.iter().map(|arg| wide(arg)).collect();
        let args = args.iter().map(Vec::as_slice);
        let line = batch_line(&wide(r"C:\W\cmd.exe"), &wide(r"C:\a b\x.bat"), args)?;
        Some(String::from_utf16(&line).unwrap())
    };
    for (arg, written) in [
        ("1", "1"),
        (r"C:\dir\file", r"C:\dir\file"),
        (r"C:\dir\", r#""C:\dir\\""#),
        ("", r#""""#),
        ("a b", r#""a b""#),
        ("a&calc.exe", r#""a&calc.exe""#),
        ("a,b", r#""a,b""#),
        (r#""&calc.exe"#, r#""""&calc.exe""#),
        (r#"\""#, r#""\\""""#),
        ("%PATH%", r#""%%cd:~,%PATH%%cd:~,%""#),
        ("größe", r#""größe""#),
    ] {
        let expected = format!(r#""C:\W\cmd.exe" /e:ON /v:OFF /d /c ""C:\a b\x.bat" {written}""#);
        assert_eq!(batch(&[arg]), Some(expected), "{arg}");
    }
    let script = wide(r"C:\100%PATH%\x.bat");
    let line = batch_line(&wide("cmd.exe"), &script, std::iter::empty()).unwrap();
    assert_eq!(
        String::from_utf16(&line).unwrap(),
        r#""cmd.exe" /e:ON /v:OFF /d /c ""C:\100%%cd:~,%PATH%%cd:~,%\x.bat"""#
    );
    for arg in ["a\nb", "a\rb", "a\0b"] {
        assert_eq!(batch(&["1", arg]), None);
    }
}

#[test]
fn the_block_of_variables() {
    let block = |variables: &[(&str, &str)]| {
        let wide = variables
            .iter()
            .map(|(name, value)| (wide(name), wide(value)));
        environment::block(wide).map(|block| String::from_utf16(&block).unwrap())
    };
    assert_eq!(
        block(&[("b", "1"), ("Path", "old"), ("A", ""), ("PATH", "new")]).unwrap(),
        "A=\0b=1\0PATH=new\0\0"
    );
    // the directory of a drive, which Windows itself keeps there
    assert_eq!(block(&[("=C:", r"C:\x")]).unwrap(), "=C:=C:\\x\0\0");
    assert_eq!(block(&[("é", "1"), ("É", "2")]).unwrap(), "É=2\0\0");
    assert_eq!(block(&[]).unwrap(), "\0\0");
    assert_eq!(block(&[("a", "x\0y")]), None);
}

#[test]
fn exit_codes() {
    for (code, exit) in [
        (0, Exit::Code(0)),
        (1, Exit::Code(1)),
        (256, Exit::Code(256)),
        // exit(-1)
        (0xFFFF_FFFF, Exit::Code(-1)),
        (STOPPED, Exit::Stopped),
        // access violation, overrun of a buffer (also abort()), a DLL that is missing
        (0xC000_0005, Exit::Crashed),
        (0xC000_0409, Exit::Crashed),
        (0xC000_0135, Exit::Crashed),
        (0xE06D_7363, Exit::Crashed),
        (0x8000_0003, Exit::Crashed),
    ] {
        assert_eq!(exit_of(code), exit, "{code:#x}");
    }
}

#[test]
fn options_become_words() {
    for (line, expected) in [
        ("", &[][..]),
        ("  \t ", &[]),
        ("one 'two words'", &["one", "two words"]),
        (r#"-c "C:\My Files\" -d"#, &["-c", r"C:\My Files\", "-d"]),
        (r"-c C:\x\ -d", &["-c", r"C:\x\", "-d"]),
        (r#"--dir="C:\a b""#, &[r"--dir=C:\a b"]),
        (r#"'say "hi"' "it's""#, &[r#"say "hi""#, "it's"]),
        (r#"a "" b"#, &["a", "", "b"]),
        (r#"a "b c"#, &["a", "b c"]),
        ("$HOME * | x", &["$HOME", "*", "|", "x"]),
    ] {
        assert_eq!(words(line), expected, "{line}");
    }
}

#[test]
fn lines_that_need_no_shell() {
    let some = |words: &[&str]| Some(words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>());
    for (line, expected) in [
        (
            r"exec 'C:\my scripts\notify.ps1' 'root' 'it'\''s $5 & more' ''",
            some(&[r"C:\my scripts\notify.ps1", "root", "it's $5 & more", ""]),
        ),
        (r"C:\x\send.EXE -v", some(&[r"C:\x\send.EXE", "-v"])),
        (
            r#""C:\Program Files (x86)\x.cmd" "a&b""#,
            some(&[r"C:\Program Files (x86)\x.cmd", "a&b"]),
        ),
        // what only a shell can do
        (r"C:/x/send.exe -v | tee log", None),
        (r#"C:/x/send.exe "$HOME""#, None),
        (r"C:/x/send.exe $(date)", None),
        ("send.bat >log", None),
        // what only a shell finds or runs
        ("exec '/c/x/alarm-notify.sh' 'root'", None),
        ("mail -s x root", None),
        ("", None),
    ] {
        assert_eq!(without_shell(line), expected, "{line}");
    }
}

#[test]
fn one_form_of_a_path() {
    for (path, expected) in [
        (
            "c:/Program Files/Netdata/tmp/netdata/",
            r"C:\Program Files\Netdata\tmp\netdata",
        ),
        (r"C:\\a\\b\", r"C:\a\b"),
        (r"\\?\C:\a", r"C:\a"),
        (r"\\?\UNC\server\share\a", r"\\server\share\a"),
        ("//server/share/a/", r"\\server\share\a"),
        ("d:/", r"D:\"),
        (r"\a\", r"\a"),
        ("", ""),
        ("a/b", r"a\b"),
    ] {
        assert_eq!(native(path), expected, "{path}");
        assert_eq!(native(expected), expected);
    }
}

#[test]
fn how_files_are_started() {
    for (name, start, expected) in [
        ("go.d.plugin.exe", "MZ", Kind::Program),
        ("X.PS1", "", Kind::PowerShell),
        ("x.bat", "", Kind::Batch),
        ("x.cmd", "", Kind::Batch),
        ("alarm-notify.sh", "", Kind::Shell),
        ("charts.d.plugin", "#!/usr/bin/env bash", Kind::Shell),
        ("x.plugin", "MZ", Kind::Program),
        ("x", "#!/bin/sh", Kind::Shell),
    ] {
        let kind = kind(name, |with| start.as_bytes().starts_with(with));
        assert_eq!(kind, expected, "{name}");
    }
}
