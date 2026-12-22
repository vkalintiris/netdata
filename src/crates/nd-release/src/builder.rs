// SPDX-License-Identifier: GPL-3.0-or-later

//! Creates releases, for the build system and for tests.
//!
//! The same files give the same archives: entries are sorted, and owners and dates are left out.
//!
//! [`Builder`] makes a release of any files. The build system uses it through the `steps` module and the program
//! `nd-build-release`, which know what a release of Netdata consists of.

pub(crate) mod definition;
pub(crate) mod history;
pub mod steps;
mod tree;

use crate::digest::Digest;
use crate::document::{Artifact, Document, DocumentError, Platform};
use crate::layout::{
    ARCHIVE_TYPE, COMPONENT_ANNOTATION, COMPONENT_TYPE, DOCUMENT_TYPE, NAME_ANNOTATION,
    RELEASE_ANNOTATION, RELEASE_TYPE, SIGNATURE_TYPE,
};
use crate::unpack::WINDOW_LOG;
use oci_spec::OciSpecError;
use oci_spec::image::{
    Descriptor, DescriptorBuilder, ImageIndexBuilder, ImageManifestBuilder, MediaType,
    PlatformBuilder,
};
use pgp::composed::{DetachedSignature, SignedSecretKey};
use pgp::crypto::hash::HashAlgorithm;
use pgp::ser::Serialize as _;
use pgp::types::Password;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tar::{EntryType, Header};

/// Archives are made once and unpacked everywhere, so this is close to the best that the window allows.
pub const LEVEL: i32 = 19;

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("{}: {reason}", .path.display())]
    File { path: PathBuf, reason: String },
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Oci(#[from] OciSpecError),
    #[error("cannot sign: {0}")]
    Sign(String),
    #[error("{0}")]
    Refused(String),
    #[error("{what}:{}", list(.problems))]
    Problems { what: String, problems: Vec<String> },
}

fn list(problems: &[String]) -> String {
    /// A tree of the wrong kind can have thousands.
    const MOST: usize = 50;
    let mut text = String::new();
    for problem in problems.iter().take(MOST) {
        text += &format!("\n  {problem}");
    }
    if problems.len() > MOST {
        text += &format!("\n  and {} more", problems.len() - MOST);
    }
    text
}

type Result<T> = std::result::Result<T, BuildError>;

/// Tells which file an error is about, which the system does not.
fn at(path: &Path) -> impl FnOnce(io::Error) -> BuildError + '_ {
    |e| BuildError::File {
        path: path.to_owned(),
        reason: e.to_string(),
    }
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).map_err(at(path))
}

/// Reads a document as the oldest manager does that it is for.
fn parse_document(data: &[u8]) -> Result<Document> {
    let document: Document = serde_json::from_slice(data)
        .map_err(|e| BuildError::Refused(format!("this is not a release document: {e}")))?;
    Ok(Document::parse(data, document.minimum_manager)?)
}

/// Writes one release into a new OCI layout directory.
pub struct Builder {
    root: PathBuf,
    manifests: Vec<Descriptor>,
}

impl Builder {
    pub fn new(root: &Path) -> Result<Self> {
        let blobs = root.join("blobs/sha256");
        fs::create_dir_all(&blobs).map_err(at(&blobs))?;
        write(
            &root.join("oci-layout"),
            br#"{"imageLayoutVersion":"1.0.0"}"#,
        )?;
        Ok(Builder {
            root: root.to_owned(),
            manifests: Vec::new(),
        })
    }

    /// Packs a directory as a component for one platform. The result belongs into the release document.
    pub fn component(&mut self, name: &str, platform: &Platform, tree: &Path) -> Result<Artifact> {
        let (archive, unpacked_size, entries) = pack(tree, &walk(tree)?, LEVEL)?;
        self.archive(name, platform, &archive, unpacked_size, entries)
    }

    /// Adds an archive that is already packed, with the limits it was packed for.
    pub fn archive(
        &mut self,
        name: &str,
        platform: &Platform,
        archive: &[u8],
        unpacked_size: u64,
        entries: u64,
    ) -> Result<Artifact> {
        let layer = self.blob(archive, ARCHIVE_TYPE.into())?;
        let mut manifest = self.manifest(COMPONENT_TYPE, vec![layer])?;
        let platform = platform.to_string();
        let mut parts = platform.split('/');
        let mut builder = PlatformBuilder::default()
            .os(parts.next().unwrap_or_default())
            .architecture(parts.next().unwrap_or_default());
        if let Some(variant) = parts.next() {
            builder = builder.variant(variant);
        }
        manifest.set_platform(Some(builder.build()?));
        manifest.set_annotations(annotate(COMPONENT_ANNOTATION, name));
        self.manifests.push(manifest);
        Ok(Artifact {
            digest: Digest::of(archive),
            size: archive.len() as u64,
            unpacked_size,
            entries,
        })
    }

    /// Signs the document and completes the layout. The caller signs, because the key may be in the care of another
    /// program, which has to make a binary detached signature: `gpg --detach-sign`.
    pub fn finish(
        mut self,
        document: &Document,
        sign: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let data = serde_json::to_vec_pretty(document).map_err(OciSpecError::from)?;
        // What no manager would accept must not be signed.
        Document::parse(&data, document.minimum_manager)?;
        let signature = sign(&data)?;
        let layers = vec![
            self.blob(&data, DOCUMENT_TYPE.into())?,
            self.blob(&signature, SIGNATURE_TYPE.into())?,
        ];
        let name = &document.version.to_string();
        let mut release = self.manifest(RELEASE_TYPE, layers)?;
        release.set_annotations(annotate(RELEASE_ANNOTATION, name));
        self.manifests.insert(0, release);
        let index = ImageIndexBuilder::default()
            .schema_version(2u32)
            .media_type(MediaType::ImageIndex)
            .artifact_type(RELEASE_TYPE)
            .manifests(std::mem::take(&mut self.manifests))
            .build()?;
        let mut index = self.blob(index.to_string()?.as_bytes(), MediaType::ImageIndex)?;
        index.set_annotations(annotate(NAME_ANNOTATION, name));
        let layout = ImageIndexBuilder::default()
            .schema_version(2u32)
            .manifests(vec![index])
            .build()?;
        write(
            &self.root.join("index.json"),
            layout.to_string()?.as_bytes(),
        )
    }

    fn manifest(&self, artifact_type: &str, layers: Vec<Descriptor>) -> Result<Descriptor> {
        let manifest = ImageManifestBuilder::default()
            .schema_version(2u32)
            .media_type(MediaType::ImageManifest)
            .artifact_type(artifact_type)
            .config(self.blob(b"{}", MediaType::EmptyJSON)?)
            .layers(layers)
            .build()?;
        let mut descriptor =
            self.blob(manifest.to_string()?.as_bytes(), MediaType::ImageManifest)?;
        descriptor.set_artifact_type(Some(artifact_type.into()));
        Ok(descriptor)
    }

    fn blob(&self, data: &[u8], media_type: MediaType) -> Result<Descriptor> {
        let digest = Digest::of(data);
        write(&self.root.join("blobs/sha256").join(digest.hex()), data)?;
        let digest: oci_spec::image::Digest = digest.to_string().parse()?;
        Ok(DescriptorBuilder::default()
            .media_type(media_type)
            .digest(digest)
            .size(data.len() as u64)
            .build()?)
    }
}

fn annotate(name: &str, value: &str) -> Option<HashMap<String, String>> {
    Some([(name.to_owned(), value.to_owned())].into())
}

/// Packs a layout directory into one file, to carry it to a system without a network.
pub fn export(layout: &Path, file: &Path) -> Result<()> {
    // Before there is a file, which would be packed into itself if it were in the layout.
    let names = walk(layout)?;
    let mut archive = tar::Builder::new(File::create(file).map_err(at(file))?);
    for name in names {
        let path = layout.join(&name);
        if path.is_file() {
            let mut header = header(&path, &name, EntryType::Regular)?;
            let size = path.metadata().map_err(at(&path))?.len();
            header.set_size(size);
            header.set_cksum();
            let data = File::open(&path).map_err(at(&path))?.take(size);
            archive.append(&header, data).map_err(at(file))?;
        }
    }
    let archive = archive.into_inner().map_err(at(file))?;
    archive.sync_all().map_err(at(file))
}

/// Signs with a secret key that has no password.
pub fn sign(key: &SignedSecretKey, data: &[u8]) -> Result<Vec<u8>> {
    let sign = || {
        DetachedSignature::sign_binary_data(
            &mut rand::rng(),
            &key.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha512,
            data,
        )?
        .to_bytes()
    };
    sign().map_err(|e: pgp::errors::Error| BuildError::Sign(e.to_string()))
}

/// Packs these entries of a directory, which must be sorted. Returns the compressed archive, the size of its files, and
/// the number of its entries.
fn pack(tree: &Path, names: &[PathBuf], level: i32) -> Result<(Vec<u8>, u64, u64)> {
    let failed = |e| at(tree)(e);
    let mut encoder = zstd::Encoder::new(Vec::new(), level).map_err(failed)?;
    encoder.window_log(WINDOW_LOG).map_err(failed)?;
    let mut archive = tar::Builder::new(encoder);
    let mut size = 0;
    for name in names {
        let path = tree.join(name);
        let meta = path.symlink_metadata().map_err(at(&path))?;
        let refuse = |reason: &str| BuildError::File {
            path: path.clone(),
            reason: reason.into(),
        };
        if meta.is_dir() {
            let mut header = header(&path, name, EntryType::Directory)?;
            header.set_mode(0o755);
            header.set_cksum();
            archive.append(&header, io::empty()).map_err(at(&path))?;
        } else if meta.is_symlink() {
            let target = fs::read_link(&path).map_err(at(&path))?;
            let mut header = header(&path, name, EntryType::Symlink)?;
            header
                .set_link_name_literal(target.as_os_str().as_encoded_bytes())
                .map_err(|e| refuse(&e.to_string()))?;
            header.set_cksum();
            archive.append(&header, io::empty()).map_err(at(&path))?;
        } else if meta.is_file() {
            let mode = meta.permissions().mode();
            // Dropping these in silence would ship a program that does not work.
            if mode & 0o7000 != 0 {
                return Err(refuse(
                    "setuid, setgid and sticky files cannot be in a release",
                ));
            }
            let mut header = header(&path, name, EntryType::Regular)?;
            header.set_mode(if mode & 0o100 != 0 { 0o755 } else { 0o644 });
            header.set_size(meta.len());
            header.set_cksum();
            let data = File::open(&path).map_err(at(&path))?.take(meta.len());
            archive.append(&header, data).map_err(at(&path))?;
            size += meta.len();
        } else {
            return Err(refuse(
                "only files, directories and symbolic links can be in a release",
            ));
        }
    }
    let encoder = archive.into_inner().map_err(failed)?;
    let archive = encoder.finish().map_err(failed)?;
    // An archive without contents is allowed, but a limit of zero is not.
    Ok((archive, size.max(1), names.len() as u64))
}

fn header(path: &Path, name: &Path, kind: EntryType) -> Result<Header> {
    let mut header = Header::new_ustar();
    header.set_entry_type(kind);
    header.set_mode(0o644);
    header.set_path(name).map_err(|e| BuildError::File {
        path: path.to_owned(),
        reason: format!("its name does not fit into an archive: {e}"),
    })?;
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(0);
    Ok(header)
}

/// Everything below a directory, sorted, so that directories come before what they hold.
fn walk(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let path = root.join(&dir);
        for entry in fs::read_dir(&path).map_err(at(&path))? {
            let entry = entry.map_err(at(&path))?;
            let name = dir.join(entry.file_name());
            if entry.file_type().map_err(at(&entry.path()))?.is_dir() {
                pending.push(name.clone());
            }
            found.push(name);
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::tests::document;
    use std::os::unix::fs::symlink;
    use std::time::SystemTime;

    #[test]
    fn equal_files_give_equal_archives() {
        let make = || {
            let temp = tempfile::tempdir().unwrap();
            fs::create_dir(temp.path().join("dir")).unwrap();
            let file = temp.path().join("dir/file");
            fs::write(&file, "x").unwrap();
            symlink("dir", temp.path().join("link")).unwrap();
            (temp, file)
        };
        let (one, two) = (make(), make());
        let old = File::options().write(true).open(&two.1).unwrap();
        old.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        fs::set_permissions(&two.1, PermissionsExt::from_mode(0o600)).unwrap();
        let pack = |tree: &Path| pack(tree, &walk(tree).unwrap(), LEVEL).unwrap();
        let packed = pack(one.0.path());
        assert_eq!((packed.1, packed.2), (1, 3));
        assert_eq!(packed, pack(two.0.path()));
        // Nor does it matter who made them.
        let archive = zstd::decode_all(&packed.0[..]).unwrap();
        for entry in tar::Archive::new(&archive[..]).entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();
            let found = (header.uid().unwrap(), header.gid().unwrap(), header.mtime());
            assert_eq!((found.0, found.1, found.2.unwrap()), (0, 0, 0));
        }
    }

    /// The highest levels want more memory than clients allow.
    #[test]
    fn every_level_fits_into_the_window() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("file"), "x").unwrap();
        let (archive, unpacked_size, entries) =
            pack(temp.path(), &walk(temp.path()).unwrap(), 20).unwrap();
        let artifact = Artifact {
            digest: Digest::of(&archive),
            size: archive.len() as u64,
            unpacked_size,
            entries,
        };
        let into = tempfile::tempdir().unwrap();
        let dir = crate::sys::Dir::open(into.path()).unwrap();
        crate::unpack::unpack(&archive[..], &artifact, &dir, &mut io::sink()).unwrap();
    }

    #[test]
    fn a_layout_is_not_packed_into_itself() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("file"), "x").unwrap();
        let file = temp.path().join("layout.tar");
        export(temp.path(), &file).unwrap();
        let archive = fs::read(&file).unwrap();
        let mut archive = tar::Archive::new(&archive[..]);
        assert_eq!(archive.entries().unwrap().count(), 1);
    }

    #[test]
    fn errors_name_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        let errors = [
            walk(&missing).unwrap_err(),
            pack(temp.path(), &["missing".into()], 1).unwrap_err(),
            export(&missing, &temp.path().join("x")).unwrap_err(),
            export(temp.path(), &missing.join("x")).unwrap_err(),
        ];
        for error in errors {
            assert!(error.to_string().contains("/missing"), "{error}");
        }
    }

    #[test]
    fn what_no_store_accepts_is_not_packed() {
        let temp = tempfile::tempdir().unwrap();
        let pack = |tree: &Path| pack(tree, &walk(tree).unwrap(), LEVEL);
        let refused = |reason: &str| match pack(temp.path()) {
            Err(BuildError::File { reason: r, .. }) => assert!(r.contains(reason), "{r}"),
            other => panic!("{other:?}"),
        };
        let file = temp.path().join("file");
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, PermissionsExt::from_mode(0o4755)).unwrap();
        refused("setuid");
        fs::remove_file(&file).unwrap();
        fs::write(temp.path().join("n".repeat(101)), "x").unwrap();
        refused("does not fit");
    }

    #[test]
    fn an_invalid_document_is_not_signed() {
        let temp = tempfile::tempdir().unwrap();
        let mut document = document("v2.14.0");
        document.components.clear();
        let result = Builder::new(temp.path())
            .unwrap()
            .finish(&document, |_| panic!("signed"));
        assert!(matches!(
            result,
            Err(BuildError::Document(DocumentError::Invalid(_)))
        ));
    }
}
