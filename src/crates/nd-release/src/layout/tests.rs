// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::builder::{self, Builder, export};
use crate::document::tests::document;
use crate::signature::tests::KEY;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use tempfile::TempDir;

struct Sample {
    temp: TempDir,
    document: Vec<u8>,
    archive: Digest,
}

const ARCHIVE: &[u8] = b"an archive, as far as a layout knows";

fn sample() -> Sample {
    let temp = tempfile::tempdir().unwrap();
    let document = document("v2.14.0");
    let mut builder = Builder::new(&temp.path().join("layout")).unwrap();
    let platform = "linux/arm/v7".to_string().try_into().unwrap();
    let archive = builder
        .archive("agent", &platform, ARCHIVE, 1, 1)
        .unwrap()
        .digest;
    builder
        .finish(&document, |data| builder::sign(&KEY, data))
        .unwrap();
    Sample {
        document: serde_json::to_vec_pretty(&document).unwrap(),
        temp,
        archive,
    }
}

impl Sample {
    fn root(&self) -> PathBuf {
        self.temp.path().join("layout")
    }

    fn open(&self) -> Layout {
        Layout::open(&self.root()).unwrap()
    }

    fn read_document(&self) -> Result<SignedDocument> {
        self.open().signed_document(None)
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_slice(&fs::read(self.root().join(path)).unwrap()).unwrap()
    }

    fn blob(&self, descriptor: &Value) -> String {
        let digest = descriptor["digest"].as_str().unwrap();
        format!("blobs/{}", digest.replace(':', "/"))
    }

    /// Replaces a blob and what refers to it, from the document of the release up to index.json.
    fn change(&self, edit: impl FnOnce(&mut Value, &mut Value)) {
        let mut top = self.json("index.json");
        let mut index = self.json(&self.blob(&top["manifests"][0]));
        let mut manifest = self.json(&self.blob(&index["manifests"][0]));
        let store = |value: &Value, descriptor: &mut Value| {
            let data = value.to_string();
            let digest = Digest::of(data.as_bytes());
            fs::write(self.root().join(blob_path(&digest)), &data).unwrap();
            descriptor["digest"] = json!(digest.to_string());
            descriptor["size"] = json!(data.len());
        };
        let before = index.clone();
        edit(&mut index, &mut manifest);
        if index == before {
            store(&manifest, &mut index["manifests"][0]);
        }
        store(&index, &mut top["manifests"][0]);
        fs::write(self.root().join("index.json"), top.to_string()).unwrap();
    }
}

#[test]
fn directories_and_tar_files_hold_the_same() {
    let sample = sample();
    let file = sample.temp.path().join("layout.tar");
    export(&sample.root(), &file).unwrap();
    let link = sample.temp.path().join("link");
    symlink(&file, &link).unwrap();
    for path in [sample.root(), file, link] {
        let layout = Layout::open(&path).unwrap();
        for name in [None, Some("v2.14.0")] {
            let signed = layout.signed_document(name).unwrap();
            assert_eq!(signed.document, sample.document);
        }
        let mut data = Vec::new();
        layout
            .blob(&sample.archive)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, ARCHIVE);
        assert!(matches!(
            layout.signed_document(Some("v2.15.0")),
            Err(LayoutError::NoRelease { name: Some(name) }) if name == "v2.15.0"
        ));
        match layout.blob(&Digest::of(b"other")).map(drop) {
            Err(LayoutError::Missing { what }) => assert!(what.starts_with("archive sha256:")),
            other => panic!("{other:?}"),
        }
    }
}

/// `tar -c .` writes names with `./`, and some tools add PAX headers.
#[test]
fn tar_files_of_other_tools_are_read() {
    let sample = sample();
    let file = sample.temp.path().join("layout.tar");
    let mut archive = tar::Builder::new(File::create(&file).unwrap());
    let mut pending = vec![sample.root()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = Path::new(".").join(path.strip_prefix(sample.root()).unwrap());
            archive
                .append_pax_extensions([("mtime", &b"1.5"[..])])
                .unwrap();
            let mut header = tar::Header::new_ustar();
            header.set_metadata(&path.metadata().unwrap());
            let raw = name.to_str().unwrap().as_bytes();
            header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
            header.set_cksum();
            if path.is_dir() {
                archive.append(&header, io::empty()).unwrap();
                pending.push(path);
            } else {
                archive.append(&header, File::open(&path).unwrap()).unwrap();
            }
        }
    }
    archive.finish().unwrap();
    let signed = Layout::open(&file).unwrap().signed_document(None).unwrap();
    assert_eq!(signed.document, sample.document);
}

/// skopeo 1.13 writes the index anew when it copies a release, without what it does not know.
#[test]
fn a_release_survives_being_copied() {
    let sample = sample();
    sample.change(|index, _| {
        index.as_object_mut().unwrap().remove("artifactType");
        for manifest in index["manifests"].as_array_mut().unwrap() {
            manifest
                .as_object_mut()
                .unwrap()
                .remove("artifactType")
                .unwrap();
        }
    });
    assert_eq!(sample.read_document().unwrap().document, sample.document);
}

#[test]
fn several_releases_need_a_name() {
    let sample = sample();
    let mut top = sample.json("index.json");
    let mut other = top["manifests"][0].clone();
    other["annotations"][NAME_ANNOTATION] = json!("v2.15.0\n");
    top["manifests"].as_array_mut().unwrap().push(other);
    fs::write(sample.root().join("index.json"), top.to_string()).unwrap();
    match sample.read_document() {
        Err(LayoutError::Ambiguous(names)) => assert_eq!(names, [r#""v2.14.0""#, r#""v2.15.0\n""#]),
        other => panic!("{other:?}"),
    }
    sample.open().signed_document(Some("v2.14.0")).unwrap();
}

#[test]
fn other_things_are_not_layouts() {
    let temp = tempfile::tempdir().unwrap();
    let not_a_layout = |path: &Path, reason: &str| match Layout::open(path) {
        Err(LayoutError::NotALayout(e)) => assert!(e.contains(reason), "{e} is not: {reason}"),
        other => panic!("{other:?}"),
    };
    not_a_layout(temp.path(), "no valid oci-layout");
    fs::write(
        temp.path().join("oci-layout"),
        r#"{"imageLayoutVersion":"2.0.0"}"#,
    )
    .unwrap();
    not_a_layout(temp.path(), "its version is \"2.0.0\"");
    let file = temp.path().join("file");
    fs::write(&file, [b'x'; 2000]).unwrap();
    not_a_layout(&file, "numeric field");
    fs::write(&file, b"").unwrap();
    not_a_layout(&file, "no valid oci-layout");
    assert!(matches!(
        Layout::open(&temp.path().join("none")),
        Err(LayoutError::Io(e)) if e.is(Errno::NOENT)
    ));
    assert!(matches!(
        Layout::open(Path::new("/dev/null")),
        Err(LayoutError::Io(e)) if e.is(Errno::INVAL)
    ));
}

#[test]
fn a_file_that_is_twice_in_a_tar_file_is_refused() {
    let sample = sample();
    let file = sample.temp.path().join("layout.tar");
    export(&sample.root(), &file).unwrap();
    let mut data = fs::read(&file).unwrap();
    data.truncate(data.len() - 1024);
    data.extend(fs::read(&file).unwrap());
    fs::write(&file, data).unwrap();
    assert!(matches!(
        Layout::open(&file),
        Err(LayoutError::NotALayout(e)) if e.contains("is in it twice")
    ));
}

/// Whoever fills the staging area could otherwise make root open any file.
#[test]
fn links_in_a_layout_are_not_followed() {
    let sample = sample();
    let blob = sample.root().join(blob_path(&sample.archive));
    let moved = sample.temp.path().join("moved");
    fs::rename(&blob, &moved).unwrap();
    symlink(&moved, &blob).unwrap();
    let open = || sample.open().blob(&sample.archive).map(drop);
    assert!(matches!(open(), Err(LayoutError::Io(e)) if e.is(Errno::INVAL)));

    let blobs = sample.root().join("blobs");
    let moved = sample.temp.path().join("blobs");
    fs::rename(&blobs, &moved).unwrap();
    symlink(&moved, &blobs).unwrap();
    assert!(matches!(open(), Err(LayoutError::Io(e)) if e.is(Errno::NOTDIR)));
}

#[test]
fn incomplete_and_damaged_layouts_are_told_apart() {
    let sample = sample();
    let top = sample.json("index.json");
    let index = sample.blob(&top["manifests"][0]);
    let manifest = sample.blob(&sample.json(&index)["manifests"][0]);
    let layers = sample.json(&manifest)["layers"].clone();
    for (path, what) in [
        (index, "index of the release"),
        (manifest, "manifest of the release document"),
        (sample.blob(&layers[0]), "release document"),
        (sample.blob(&layers[1]), "signature"),
    ] {
        let path = sample.root().join(path);
        let good = fs::read(&path).unwrap();
        let mut changed = good.clone();
        changed[5] ^= 1;
        for bad in [changed, good[1..].to_vec(), [&good[..], b" "].concat()] {
            fs::write(&path, bad).unwrap();
            let result = sample.read_document();
            assert!(
                matches!(result, Err(LayoutError::Damaged { what: w }) if w == what),
                "{result:?}"
            );
        }
        fs::remove_file(&path).unwrap();
        let result = sample.read_document();
        assert!(
            matches!(&result, Err(LayoutError::Missing { what: w }) if w == what),
            "{result:?}"
        );
        fs::write(&path, good).unwrap();
    }
    assert_eq!(sample.read_document().unwrap().document, sample.document);
}

/// The digest is right, but whoever planned the download was told another size.
#[test]
fn a_wrong_size_is_refused() {
    let sample = sample();
    sample.change(|_, manifest| {
        let size = manifest["layers"][0]["size"].as_u64().unwrap();
        manifest["layers"][0]["size"] = json!(size - 1);
    });
    let result = sample.read_document();
    assert!(
        matches!(
            result,
            Err(LayoutError::Damaged {
                what: "release document"
            })
        ),
        "{result:?}"
    );
}

#[test]
fn ambiguous_and_oversized_parts_are_refused() {
    let invalid = |edit: fn(&mut Value, &mut Value), reason: &str| {
        let sample = sample();
        sample.change(edit);
        match sample.read_document() {
            Err(LayoutError::Invalid { reason: r, .. }) => assert!(r.contains(reason), "{r}"),
            other => panic!("{reason}: {other:?}"),
        }
    };
    let twice = "more than one";
    let none = "does not name a release document";
    invalid(
        |index, _| {
            let item = index["manifests"][0].clone();
            index["manifests"].as_array_mut().unwrap().push(item);
        },
        twice,
    );
    invalid(
        |_, manifest| {
            let item = manifest["layers"][1].clone();
            manifest["layers"].as_array_mut().unwrap().push(item);
        },
        twice,
    );
    invalid(
        |index, _| _ = index["manifests"].as_array_mut().unwrap().remove(0),
        none,
    );
    invalid(
        |_, manifest| _ = manifest["layers"].as_array_mut().unwrap().remove(1),
        none,
    );
    invalid(
        |_, manifest| manifest["layers"][0]["size"] = json!(2 << 20),
        "larger than",
    );
    invalid(
        |_, manifest| manifest["layers"][1]["size"] = json!(1 << 20),
        "larger than",
    );
    invalid(|index, _| index["manifests"] = json!({}), "invalid type");
    invalid(
        |_, manifest| {
            manifest["layers"][0]["digest"] = json!(format!("sha512:{}", "a".repeat(128)))
        },
        "is not a SHA-256 digest",
    );
}

#[test]
fn a_tar_file_with_too_many_entries_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("layout.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    for i in 0..3 {
        let mut header = tar::Header::new_ustar();
        header.set_size(0);
        header.set_cksum();
        let name = format!("file-{i}");
        archive.append_data(&mut header, name, io::empty()).unwrap();
    }
    archive.finish().unwrap();
    let list = |most| super::list(&File::open(&path).unwrap(), most);
    assert_eq!(list(3).unwrap().len(), 3);
    match list(2) {
        Err(LayoutError::NotALayout(reason)) => assert!(reason.contains("too many files")),
        other => panic!("{other:?}"),
    }
}
