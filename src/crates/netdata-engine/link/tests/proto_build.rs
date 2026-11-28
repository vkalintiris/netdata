//! Regeneration check for the committed protobuf code.
//!
//! This test compiles `proto/link.proto` and compares the output against
//! `src/generated/`, which the crate includes so ordinary builds need no
//! `protoc`.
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
    let proto_file = proto_root.join("link.proto");

    let tmp_dir = tempfile::tempdir().expect("create temp dir");

    // LinkHello carries the API key; the crate writes its Debug by hand.
    tonic_prost_build::configure()
        .build_client(false)
        .build_server(false)
        .skip_debug([".netdata.engine.link.v1.LinkHello"])
        .out_dir(tmp_dir.path())
        .compile_protos(&[proto_file], std::slice::from_ref(&proto_root))
        .expect("protobuf compilation failed");

    let name = "netdata.engine.link.v1.rs";
    let fresh = std::fs::read_to_string(tmp_dir.path().join(name))
        .unwrap_or_else(|e| panic!("read generated {name}: {e}"));
    let committed_path = generated_dir.join(name);
    let committed = std::fs::read_to_string(&committed_path).unwrap_or_default();

    if fresh == committed {
        return;
    }

    if std::env::var_os("CI").is_some() {
        panic!(
            "generated proto code is stale: {name}\n\
             Run `cargo test -p netdata-engine-link --test proto_build` locally and commit the updated file."
        );
    }

    std::fs::write(&committed_path, &fresh)
        .unwrap_or_else(|e| panic!("write {}: {e}", committed_path.display()));
    panic!(
        "generated proto code was stale and has been updated: {name}\n\
         Please re-run tests and commit the changes."
    );
}
