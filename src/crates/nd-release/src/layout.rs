// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads releases from an OCI image layout: a directory, or the same in a tar file.
//!
//! A layout serves as the staging area that the unprivileged downloader fills, and as the form in which releases travel
//! to systems without a network. A release in it is one flat index:
//!
//! - one manifest of [`RELEASE_TYPE`], marked with [`RELEASE_ANNOTATION`], with two layers: the release document and
//!   its detached signature;
//! - one manifest of [`COMPONENT_TYPE`] per component and platform with one layer, the archive. These let registries
//!   keep the archives and tools copy the release. They are never read here, because the document names the archives
//!   itself.
//!
//! Nothing here is trusted. Whoever wrote the layout may still be changing it, so what is read is measured and hashed
//! as it is read, and links, FIFOs and devices are not opened.

use crate::digest::Digest;
use crate::sys::{Dir, IoError};
use crate::{document, signature};
use oci_spec::image::{Descriptor, ImageIndex, ImageManifest, MediaType};
use rustix::io::Errno;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Take};
use std::os::unix::fs::FileExt;
use std::path::Path;
use tar::EntryType;

pub const RELEASE_TYPE: &str = "application/vnd.netdata.release.v1";
pub const DOCUMENT_TYPE: &str = "application/vnd.netdata.release.v1+json";
pub const SIGNATURE_TYPE: &str = "application/pgp-signature";
pub const COMPONENT_TYPE: &str = "application/vnd.netdata.component.v1";
pub const ARCHIVE_TYPE: &str = "application/vnd.netdata.component.layer.v1.tar+zstd";
/// On the manifest of the release document in the index: the version. Readers go by this and not by the artifact type,
/// which skopeo 1.13 leaves out of the indexes it copies.
pub const RELEASE_ANNOTATION: &str = "cloud.netdata.release";
/// On the manifest of a component in the index: its name.
pub const COMPONENT_ANNOTATION: &str = "cloud.netdata.component";
/// On a release in a layout: its tag.
pub const NAME_ANNOTATION: &str = "org.opencontainers.image.ref.name";

/// The most an index or a manifest may take. A release with 100 components for five platforms needs about 200 KiB.
pub const MAX_INDEX_SIZE: u64 = 4 << 20;

/// The most entries of a layout in a tar file.
const MAX_FILES: usize = 100_000;

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error(transparent)]
    Io(#[from] IoError),
    #[error("this is neither an OCI layout directory nor an uncompressed tar file of one: {0}")]
    NotALayout(String),
    #[error("there is no release{} in this layout", .name.as_ref().map(|n| format!(" {n:?}")).unwrap_or_default())]
    NoRelease { name: Option<String> },
    #[error("there are several releases in this layout, name one of: {}", .0.join(", "))]
    Ambiguous(Vec<String>),
    #[error("the {what} is not valid: {reason}")]
    Invalid { what: &'static str, reason: String },
    #[error("the {what} is missing: the layout is incomplete, copy the release again")]
    Missing { what: String },
    #[error("the {what} is damaged: copy the release again")]
    Damaged { what: &'static str },
}

type Result<T> = std::result::Result<T, LayoutError>;

/// A release document and its signature, not verified yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedDocument {
    pub document: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Debug)]
pub struct Layout(Source);

#[derive(Debug)]
enum Source {
    Dir(Dir),
    /// Where the files are in the tar file.
    Tar {
        file: File,
        files: HashMap<String, Range>,
    },
}

#[derive(Clone, Copy, Debug)]
struct Range {
    start: u64,
    size: u64,
}

impl Layout {
    pub fn open(path: &Path) -> Result<Self> {
        let error = |e: io::Error| IoError::new("open", path, e);
        // The administrator may name a link. What it leads to must be a directory or a plain file.
        let real = path.canonicalize().map_err(error)?;
        let source = match (real.parent(), real.file_name()) {
            (Some(parent), Some(name)) if !real.is_dir() => {
                let file = Dir::open(parent)?.open_file(name)?;
                let files = list(&file, MAX_FILES)?;
                Source::Tar { file, files }
            }
            _ => Source::Dir(Dir::open(&real)?),
        };
        let layout = Layout(source);
        let marker = layout.read("oci-layout", 1024)?;
        let marker =
            marker.and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok());
        let version = marker
            .as_ref()
            .and_then(|m| m["imageLayoutVersion"].as_str());
        match version {
            Some("1.0.0") => Ok(layout),
            Some(other) => Err(LayoutError::NotALayout(format!("its version is {other:?}"))),
            None => Err(LayoutError::NotALayout(
                "it has no valid oci-layout file".into(),
            )),
        }
    }

    /// The releases in this layout, with their tags. Tags are hints: the document says which release it is.
    pub fn releases(&self) -> Result<Vec<Descriptor>> {
        const WHAT: &str = "index of the layout";
        let data = self
            .read("index.json", MAX_INDEX_SIZE)?
            .ok_or_else(|| LayoutError::NotALayout("it has no index.json".into()))?;
        let index: ImageIndex = parse(WHAT, &data)?;
        Ok(index
            .manifests()
            .iter()
            .filter(|d| *d.media_type() == MediaType::ImageIndex)
            .cloned()
            .collect())
    }

    /// Reads the document and signature of the release with this tag, or of the only release.
    pub fn signed_document(&self, name: Option<&str>) -> Result<SignedDocument> {
        let mut releases = self.releases()?;
        if let Some(name) = name {
            releases.retain(|r| tag(r) == Some(name));
        }
        let release = match &releases[..] {
            [] => {
                return Err(LayoutError::NoRelease {
                    name: name.map(str::to_owned),
                });
            }
            [release] => release,
            several => {
                let names = several
                    .iter()
                    .map(|r| format!("{:?}", tag(r).unwrap_or_default()));
                return Err(LayoutError::Ambiguous(names.collect()));
            }
        };

        const INDEX: &str = "index of the release";
        let index: ImageIndex = parse(INDEX, &self.small_blob(INDEX, release, MAX_INDEX_SIZE)?)?;
        const MANIFEST: &str = "manifest of the release document";
        let manifest = one(INDEX, index.manifests(), |d| {
            annotation(d, RELEASE_ANNOTATION).is_some()
        })?;
        let manifest: ImageManifest = parse(
            MANIFEST,
            &self.small_blob(MANIFEST, manifest, MAX_INDEX_SIZE)?,
        )?;
        let layer = |media_type: &str| {
            one(MANIFEST, manifest.layers(), |d| {
                d.media_type().as_ref() == media_type
            })
        };
        Ok(SignedDocument {
            document: self.small_blob(
                "release document",
                layer(DOCUMENT_TYPE)?,
                document::MAX_SIZE,
            )?,
            signature: self.small_blob("signature", layer(SIGNATURE_TYPE)?, signature::MAX_SIZE)?,
        })
    }

    /// Reads a blob into memory and checks it against its descriptor.
    fn small_blob(
        &self,
        what: &'static str,
        descriptor: &Descriptor,
        most: u64,
    ) -> Result<Vec<u8>> {
        let invalid = |reason: String| LayoutError::Invalid { what, reason };
        let digest: Digest = descriptor
            .digest()
            .to_string()
            .parse()
            .map_err(|e| invalid(format!("{e}")))?;
        if descriptor.size() > most {
            return Err(invalid(format!("it is larger than {most} bytes")));
        }
        let data = self
            .read(&blob_path(&digest), most)?
            .ok_or_else(|| LayoutError::Missing { what: what.into() })?;
        if data.len() as u64 != descriptor.size() || Digest::of(&data) != digest {
            return Err(LayoutError::Damaged { what });
        }
        Ok(data)
    }

    /// Opens a blob. The reader has to check what it gets.
    pub(crate) fn blob(&self, digest: &Digest) -> Result<impl Read + '_> {
        self.open_file(&blob_path(digest))?
            .ok_or_else(|| LayoutError::Missing {
                what: format!("archive {digest}"),
            })
    }

    fn read(&self, path: &str, most: u64) -> Result<Option<Vec<u8>>> {
        let Some(file) = self.open_file(path)? else {
            return Ok(None);
        };
        let mut data = Vec::new();
        file.take(most + 1)
            .read_to_end(&mut data)
            .map_err(|e| IoError::new("read", Path::new(path), e))?;
        if data.len() as u64 > most {
            return Err(IoError::new("read", Path::new(path), Errno::FBIG).into());
        }
        Ok(Some(data))
    }

    /// None if there is no such file.
    fn open_file(&self, path: &str) -> Result<Option<Blob<'_>>> {
        match &self.0 {
            Source::Tar { file, files } => Ok(files.get(path).map(|range| {
                Blob::Part(
                    Part {
                        file,
                        position: range.start,
                    }
                    .take(range.size),
                )
            })),
            Source::Dir(root) => match open_below(root, path) {
                Ok(file) => Ok(Some(Blob::File(file))),
                Err(e) if e.is(Errno::NOENT) => Ok(None),
                Err(e) => Err(e.into()),
            },
        }
    }
}

fn annotation<'a>(descriptor: &'a Descriptor, name: &str) -> Option<&'a str> {
    let annotations = descriptor.annotations().as_ref()?;
    annotations.get(name).map(String::as_str)
}

fn tag(release: &Descriptor) -> Option<&str> {
    annotation(release, NAME_ANNOTATION)
}

fn blob_path(digest: &Digest) -> String {
    format!("blobs/sha256/{}", digest.hex())
}

fn open_below(root: &Dir, path: &str) -> crate::sys::Result<File> {
    match path.split_once('/') {
        None => root.open_file(path),
        Some((first, rest)) => open_below(&root.dir(first)?, rest),
    }
}

fn parse<T: DeserializeOwned>(what: &'static str, data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(|e| LayoutError::Invalid {
        what,
        reason: e.to_string(),
    })
}

/// Two would let different readers see different releases.
fn one<'a>(
    what: &'static str,
    descriptors: &'a [Descriptor],
    is_it: impl Fn(&Descriptor) -> bool,
) -> Result<&'a Descriptor> {
    let mut found = descriptors.iter().filter(|d| is_it(d));
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one),
        (one, _) => Err(LayoutError::Invalid {
            what,
            reason: match one {
                Some(_) => "it names more than one document or signature",
                None => "it does not name a release document and its signature",
            }
            .into(),
        }),
    }
}

/// Finds the files of a layout in a tar file. Tools that write such files may add headers of GNU or PAX. They are
/// skipped: the names in a layout are short, and a wrong one only makes a file missing or damaged.
fn list(file: &File, most: usize) -> Result<HashMap<String, Range>> {
    let broken = |e: io::Error| LayoutError::NotALayout(e.to_string());
    let mut archive = tar::Archive::new(file);
    let mut files = HashMap::new();
    for (i, entry) in archive
        .entries_with_seek()
        .map_err(broken)?
        .raw(true)
        .enumerate()
    {
        if i == most {
            return Err(LayoutError::NotALayout("it has too many files".into()));
        }
        let entry = entry.map_err(broken)?;
        let header = entry.header();
        if header.entry_type() != EntryType::Regular {
            continue;
        }
        let Ok(path) = String::from_utf8(header.path_bytes().into_owned()) else {
            continue;
        };
        let path = path.strip_prefix("./").unwrap_or(&path);
        let range = Range {
            start: entry.raw_file_position(),
            size: entry.size(),
        };
        if files.insert(path.to_owned(), range).is_some() {
            return Err(LayoutError::NotALayout(format!("{path:?} is in it twice")));
        }
    }
    Ok(files)
}

enum Blob<'a> {
    File(File),
    Part(Take<Part<'a>>),
}

impl Read for Blob<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Blob::File(file) => file.read(buf),
            Blob::Part(part) => part.read(buf),
        }
    }
}

/// Reads at its own position, so that several can share the file.
struct Part<'a> {
    file: &'a File,
    position: u64,
}

impl Read for Part<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buf, self.position)?;
        self.position += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests;
