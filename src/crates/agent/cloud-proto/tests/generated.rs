// SPDX-License-Identifier: GPL-3.0-or-later
//! `src/generated` is checked in, so that building needs neither protoc nor the submodule. This test writes it
//! again from `src/aclk/aclk-schemas/proto` and compares. It needs protoc, so it runs only when asked for:
//! `cargo test -p nd-cloud-proto --test generated -- --ignored`, with `UPDATE_GENERATED=1` to rewrite the files.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorSet};

const PROTOS: &[&str] = &[
    "aclk/v1/lib.proto",
    "agent/v1/cmds.proto",
    "agent/v1/connection.proto",
    "agent/v1/disconnect.proto",
    "alarm/v1/config.proto",
    "alarm/v1/stream.proto",
    "chart/v1/config.proto",
    "chart/v1/dimension.proto",
    "chart/v1/instance.proto",
    "chart/v1/stream.proto",
    "context/v1/context.proto",
    "context/v1/stream.proto",
    "nodeinstance/connection/v1/connection.proto",
    "nodeinstance/create/v1/creation.proto",
    "nodeinstance/info/v1/info.proto",
    "nodeinstance/manifest/v1/manifest.proto",
];

/// The messages the Agent writes. C++ sends their texts as they are, UTF-8 or not, so in the Rust types they are
/// bytes, which are the same on the wire.
const OUTGOING: &[&str] = &[
    "AlarmConfiguration",
    "AlarmLogEntry",
    "AlarmSnapshot",
    "Capability",
    "CollectorInfo",
    "ContextUpdated",
    "ContextsSnapshot",
    "ContextsUpdated",
    "CreateNodeInstance",
    "Function",
    "NodeInfo",
    "ProvideAlarmConfiguration",
    "UpdateAgentConnection",
    "UpdateNodeCollectors",
    "UpdateNodeInfo",
    "UpdateNodeInstanceConnection",
    "UpdateNodeInstanceManifest",
];

const LABELS_FIELD: &str = "map<string, string> host_labels = 21;";

/// Changes the schema of the outgoing messages where prost cannot write what C++ writes.
fn for_encoding(source: &str) -> String {
    let mut out = String::new();
    let mut outgoing = false;
    let mut labels = false;
    for line in source.lines() {
        if let Some(rest) = line.strip_prefix("message ") {
            let name = rest.split([' ', '{']).next().unwrap();
            outgoing = OUTGOING.contains(&name);
        }
        let trimmed = line.trim_start();
        let mut line = line.to_string();
        if outgoing {
            if trimmed.starts_with("string ") || trimmed.starts_with("repeated string ") {
                line = line.replacen("string ", "bytes ", 1);
            } else if trimmed.starts_with("double ") {
                // C++ leaves out a double whose bits are all zero; prost would leave out -0.0 too.
                line = line.replacen("double ", "optional double ", 1);
            } else if trimmed == LABELS_FIELD {
                // C++ writes both halves of a map entry, even when empty.
                line = line.replace(LABELS_FIELD, "repeated HostLabel host_labels = 21;");
                labels = true;
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    if labels {
        out.push_str("message HostLabel { optional bytes key = 1; optional bytes value = 2; }\n");
    }
    out
}

fn load(dir: &Path) -> FileDescriptorSet {
    let files: Vec<PathBuf> = PROTOS.iter().map(|p| dir.join(p)).collect();
    prost_build::Config::new()
        .load_fds(&files, &[dir])
        .expect("protoc")
}

fn screaming(full_name: &str) -> String {
    let mut out = String::new();
    let mut lower = false;
    for c in full_name.chars() {
        if c == '.' {
            out.push('_');
            lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && lower {
            out.push('_');
        }
        lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(c.to_ascii_uppercase());
    }
    out
}

struct Types<'a> {
    messages: BTreeMap<String, &'a DescriptorProto>,
    enums: HashMap<String, Vec<(i32, String)>>,
}

fn collect<'a>(scope: &str, message: &'a DescriptorProto, types: &mut Types<'a>) {
    let name = format!("{scope}.{}", message.name());
    for nested in &message.nested_type {
        collect(&name, nested, types);
    }
    types.messages.insert(name, message);
}

fn kind(field: &FieldDescriptorProto, types: &Types) -> String {
    match field.r#type() {
        Type::Bool => "Kind::Bool".into(),
        Type::Int32 => "Kind::Int32".into(),
        Type::Uint32 => "Kind::Uint32".into(),
        Type::Int64 => "Kind::Int64".into(),
        Type::Uint64 => "Kind::Uint64".into(),
        Type::Double => "Kind::Double".into(),
        Type::String => "Kind::String".into(),
        Type::Bytes => "Kind::Bytes".into(),
        Type::Enum => {
            let values: Vec<String> = types.enums[field.type_name()]
                .iter()
                .map(|(number, name)| format!("({number}, {name:?})"))
                .collect();
            format!("Kind::Enum(&[{}])", values.join(", "))
        }
        Type::Message => match field.type_name() {
            ".google.protobuf.Timestamp" => "Kind::Timestamp(&TIMESTAMP)".into(),
            ".google.protobuf.Duration" => "Kind::Duration(&TIMESTAMP)".into(),
            name => format!("Kind::Message(&{})", screaming(&name[1..])),
        },
        other => panic!("no support for {other:?}"),
    }
}

/// The table that the reader of incoming messages and the JSON writer work from: the schema as the .proto files
/// give it.
fn schema(set: &FileDescriptorSet) -> String {
    let mut types = Types {
        messages: BTreeMap::new(),
        enums: HashMap::new(),
    };
    for file in set.file.iter().filter(|f| f.package() != "google.protobuf") {
        let scope = format!(".{}", file.package());
        for message in &file.message_type {
            collect(&scope, message, &mut types);
        }
        for e in &file.enum_type {
            let values = e
                .value
                .iter()
                .map(|v| (v.number(), v.name().to_string()))
                .collect();
            types.enums.insert(format!("{scope}.{}", e.name()), values);
        }
    }

    let mut out = String::from(
        "// Written by tests/generated.rs. Do not edit.\n\
         use crate::wire::{Field, Kind, Message};\n\n\
         pub(crate) static TIMESTAMP: Message = Message {\n    fields: &[\n        \
         Field { number: 1, json: \"seconds\", repeated: false, map: false, presence: false, kind: Kind::Int64 },\n        \
         Field { number: 2, json: \"nanos\", repeated: false, map: false, presence: false, kind: Kind::Int32 },\n    ],\n};\n",
    );
    for (name, message) in &types.messages {
        // A map entry is always written with both halves.
        let entry = message.options.as_ref().is_some_and(|o| o.map_entry());
        let mut fields: Vec<&FieldDescriptorProto> = message.field.iter().collect();
        fields.sort_by_key(|f| f.number());
        writeln!(
            out,
            "\npub(crate) static {}: Message = Message {{\n    fields: &[",
            screaming(&name[1..])
        )
        .unwrap();
        for field in fields {
            let map = field.r#type() == Type::Message
                && types
                    .messages
                    .get(field.type_name())
                    .is_some_and(|m| m.options.as_ref().is_some_and(|o| o.map_entry()));
            writeln!(
                out,
                "        Field {{ number: {}, json: {:?}, repeated: {}, map: {map}, presence: {}, kind: {} }},",
                field.number(),
                field.json_name(),
                field.label() == Label::Repeated,
                entry || field.oneof_index.is_some(),
                kind(field, &types),
            )
            .unwrap();
        }
        out.push_str("    ],\n};\n");
    }
    out
}

#[test]
#[ignore = "needs protoc and the aclk-schemas submodule"]
fn generated_code_is_current() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let protos = manifest.join("../../../aclk/aclk-schemas/proto");
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("generated");
    let rewritten = work.join("proto");
    let out = work.join("out");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&out).unwrap();
    for proto in PROTOS {
        let target = rewritten.join(proto);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let source = fs::read_to_string(protos.join(proto)).unwrap();
        fs::write(target, for_encoding(&source)).unwrap();
    }

    prost_build::Config::new()
        .out_dir(&out)
        .include_file("mod.rs")
        .disable_comments(["."])
        .compile_fds(load(&rewritten))
        .unwrap();
    fs::write(out.join("schema.rs"), schema(&load(&protos))).unwrap();

    let checked_in = manifest.join("src/generated");
    let names = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    if std::env::var_os("UPDATE_GENERATED").is_some() {
        fs::create_dir_all(&checked_in).unwrap();
        for name in names(&out) {
            fs::copy(out.join(&name), checked_in.join(&name)).unwrap();
        }
    }
    assert_eq!(names(&out), names(&checked_in));
    for name in names(&out) {
        assert!(
            fs::read(out.join(&name)).unwrap() == fs::read(checked_in.join(&name)).unwrap(),
            "{name:?} differs from what the .proto files give"
        );
    }
}
