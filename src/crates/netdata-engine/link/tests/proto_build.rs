//! Regeneration check for the committed protobuf code.
//!
//! This test compiles `proto/link.proto`, `proto/lab.proto`,
//! `proto/census_v1.proto` and `proto/census_v2.proto` and compares the output
//! against `src/generated/`, which the crate includes so ordinary
//! builds need no `protoc`.
//!
//! - Locally: if there is a diff, the test **overwrites** the committed file
//!   and fails with instructions to re-run and commit.
//! - In CI (`CI` env var set): the test fails without overwriting.
//!
//! Run with: `cargo test -p netdata-engine-link --test proto_build`

use std::path::Path;

fn configure_protoc() {
    if std::env::var_os("PROTOC").is_some() {
        return;
    }
    let protoc = protoc_bin_vendored::protoc_bin_path()
        .expect("vendored protoc not available and PROTOC not set");
    unsafe {
        std::env::set_var("PROTOC", protoc);
    }
}

#[test]
fn generated_proto_code_is_up_to_date() {
    configure_protoc();

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let proto_root = manifest_dir.join("proto");
    let generated_dir = manifest_dir.join("src/generated");

    let tmp_dir = tempfile::tempdir().expect("create temp dir");

    // LinkHello carries the API key; the crate writes its Debug by hand.
    tonic_prost_build::configure()
        .build_client(false)
        .build_server(false)
        .skip_debug([".netdata.engine.link.v1.LinkHello"])
        .out_dir(tmp_dir.path())
        .compile_protos(
            &[proto_root.join("link.proto")],
            std::slice::from_ref(&proto_root),
        )
        .expect("protobuf compilation failed");

    // Payloads as `Bytes`, so a handler can send one buffer many times
    // without copying it.
    tonic_prost_build::configure()
        .bytes(".netdata.engine.lab.v1")
        .out_dir(tmp_dir.path())
        .compile_protos(
            &[proto_root.join("lab.proto")],
            std::slice::from_ref(&proto_root),
        )
        .expect("protobuf compilation failed");

    tonic_prost_build::configure()
        .out_dir(tmp_dir.path())
        .compile_protos(
            &[
                proto_root.join("census_v1.proto"),
                proto_root.join("census_v2.proto"),
            ],
            std::slice::from_ref(&proto_root),
        )
        .expect("protobuf compilation failed");

    let mut stale = Vec::new();
    for name in [
        "netdata.engine.link.v1.rs",
        "netdata.engine.lab.v1.rs",
        "netdata.engine.census.v1.rs",
        "netdata.engine.census.v2.rs",
    ] {
        let fresh = std::fs::read_to_string(tmp_dir.path().join(name))
            .unwrap_or_else(|e| panic!("read generated {name}: {e}"));
        let committed_path = generated_dir.join(name);
        let committed = std::fs::read_to_string(&committed_path).unwrap_or_default();

        if fresh == committed {
            continue;
        }
        stale.push(name);

        if std::env::var_os("CI").is_none() {
            std::fs::write(&committed_path, &fresh)
                .unwrap_or_else(|e| panic!("write {}: {e}", committed_path.display()));
        }
    }

    if stale.is_empty() {
        return;
    }

    if std::env::var_os("CI").is_some() {
        panic!(
            "generated proto code is stale: {stale:?}\n\
             Run `cargo test -p netdata-engine-link --test proto_build` locally and commit the updated files."
        );
    }

    panic!(
        "generated proto code was stale and has been updated: {stale:?}\n\
         Please re-run tests and commit the changes."
    );
}
