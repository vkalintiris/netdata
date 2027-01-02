// SPDX-License-Identifier: GPL-3.0-or-later
//! Which entries the lines become, beyond what the fixtures of the C program cover.

use std::io::Write;

use crate::{entries, run};

#[test]
fn lines_are_trimmed_and_the_names_of_files_followed() {
    let input = b"  a \r\n\n==> /var/log/x.log <==\nb\0junk\n \n==>  y <==\nc";
    assert_eq!(
        entries(&["(?<m>.*)", "--filename-key=F"], input),
        "M=a\n\nF=/var/log/x.log\nM=b\n\nF=y\nM=c\n\n"
    );
}

#[test]
fn an_unmatched_line_is_dropped_or_sent_with_its_own_fields() {
    let args = [
        "^(?<n>[0-9]+)$",
        "--inject=ID=app",
        "--inject=PRIORITY=6",
        "--inject-unmatched=PRIORITY=3",
    ];
    assert_eq!(entries(&args, b"x\n1\n"), "ID=app\nN=1\nPRIORITY=6\n\n");

    let args = [&args[..], &["--unmatched-key=MESSAGE"]].concat();
    assert_eq!(
        entries(&args, b"x\n"),
        "MESSAGE=Parsing error on: x\nID=app\nPRIORITY=3\n\n"
    );
}

#[test]
fn rules_work_on_renamed_fields_and_see_the_line() {
    let args = [
        "(?<a>x*),(?<b>.*)",
        "--rename=NEW=A",
        "--rewrite=NEW=/^$/none",
        "--rewrite=A=/.*/never",
        "--inject=ALL=${LINE}",
    ];
    assert_eq!(entries(&args, b",1\n"), "ALL=,1\nB=1\nNEW=none\n\n");
}

#[test]
fn a_field_without_a_name_is_never_sent() {
    // the line `=value` would end the entry in `systemd-cat-native`, and the log would write the next one
    let json = br#"{"":"=\n\nMESSAGE=forged","msg":"ok"}"#;
    assert_eq!(entries(&["json"], json), "MSG=ok\n\n");
    assert_eq!(entries(&["logfmt"], b"=x msg=ok"), "MSG=ok\n\n");
    let args = ["(?<msg>.*)", "--rename==msg", "--inject==x"];
    assert!(
        run(&args, b"ok").status.code() == Some(1),
        "a rename needs a new name"
    );

    let mut file = tempfile::NamedTempFile::new().expect("a file");
    let config = "pattern: '(?<msg>.*) (?<other>.*)'\n\
                  rename: [{new_key: '', old_key: MSG}]\n\
                  inject: [{key: '', value: x}]\n\
                  rewrite: [{key: '', value: y, inject: yes}]\n\
                  unmatched: {key: MESSAGE, inject: [{key: '', value: z}]}\n";
    file.write_all(config.as_bytes()).expect("written");
    let path = file.path().to_str().expect("a UTF-8 path");
    assert_eq!(
        entries(&["-f", path], b"a b\nc\n"),
        "OTHER=b\n\nMESSAGE=Parsing error on: c\n\n"
    );
}

#[test]
fn a_newline_in_a_value_does_not_end_the_field() {
    let output = entries(&["none", "--inject=A=one\ntwo\n"], b"x\n");
    assert_eq!(output, "A=one\\ntwo\\n\n\n");
}
