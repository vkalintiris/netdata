// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads releases from registries into open files.
//!
//! A tag leads to an index, and from there on everything is fetched by its digest: the index names the manifest of the
//! release document, that names the document and its signature, and the document, once the caller has verified it,
//! names the archives. What a registry sends under a digest is hashed and dropped if it does not match. The hash that
//! counts is made later by `nd-release`, as root; this one tells which mirror is broken.
//!
//! An archive may be fetched in pieces, over several runs and from several sources. Nobody can tell whether the first
//! half of a file is right, so a file with a wrong digest that was put together from pieces is fetched once more from
//! the beginning, before the source is blamed.

use crate::auth;
use crate::cause::Cause;
use crate::config::{Registry, Settings};
use crate::http::{Http, NoAuthorities, Request, is_rest, read_all, refusal};
use crate::names::Reference;
use nd_release::layout::{DOCUMENT_TYPE, MAX_INDEX_SIZE, RELEASE_ANNOTATION, SIGNATURE_TYPE};
use nd_release::{Digest, MAX_SIGNATURE_SIZE, SignedDocument, document};
use oci_spec::image::{Descriptor, ImageIndex, ImageManifest};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::fs::File;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};
use ureq::Body;
use ureq::http::{Response, StatusCode, Uri};

const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// How often a request is repeated.
const RETRIES: u32 = 4;
/// The first pause. Each following one is twice as long.
const PAUSE: Duration = Duration::from_secs(1);
/// The longest pause a registry can ask for. If it wants more, the next source is tried.
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// A connection that brought this much was a good one, so that a bad line can still deliver a large file.
const GOOD_PROGRESS: u64 = 1 << 20;

const REPORT_INTERVAL: Duration = Duration::from_millis(250);
const BUFFER_SIZE: usize = 128 << 10;

/// What happens during a download. The numbers are positions in the lists of sources and archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// An archive has this many bytes now.
    Progress { archive: usize, bytes: u64 },
    /// A pause before the next try.
    Waiting,
    /// A source was given up, for this archive or for the document.
    Failed {
        source: usize,
        archive: Option<usize>,
        cause: Cause,
    },
}

/// Is told every step, and can end the download by returning `Break`.
pub type Observer<'a> = dyn FnMut(Step) -> ControlFlow<()> + 'a;

/// Why a download ended without success.
#[derive(Debug)]
pub enum Stop {
    /// The source that was asked for, or the last one, failed.
    Source(Cause),
    /// Writing or reading a local file failed, which no other source would change.
    File(io::Error),
    Cancelled,
}

impl From<Cause> for Stop {
    fn from(cause: Cause) -> Self {
        Stop::Source(cause)
    }
}

/// What to download, and an open file for it, readable and writable. The file may hold the beginning of it already.
#[derive(Clone, Copy, Debug)]
pub struct Archive<'a> {
    pub digest: Digest,
    pub size: u64,
    pub file: &'a File,
}

pub struct Client {
    http: Http,
    sources: Vec<Source>,
    /// How long one source may keep us, so that a slow one leaves time for the others.
    share: Duration,
    pause: Duration,
}

struct Source {
    registry: Registry,
    /// The header that worked last.
    authorization: Option<String>,
    time_left: Duration,
}

impl Client {
    pub fn new(settings: &Settings) -> Result<Self, NoAuthorities> {
        let settings = &settings.0;
        let share = settings.total_timeout / settings.sources.len().max(1) as u32;
        let source = |registry: &Registry| Source {
            registry: registry.clone(),
            authorization: None,
            time_left: share,
        };
        Ok(Client {
            http: Http::new(settings)?,
            sources: settings.sources.iter().map(source).collect(),
            share,
            pause: PAUSE,
        })
    }

    /// Gets the document of a release from one source. The caller has to verify it.
    pub fn document(
        &mut self,
        source: usize,
        reference: &Reference,
        observer: &mut Observer,
    ) -> Result<SignedDocument, Stop> {
        let digest = match reference {
            Reference::Digest(digest) => Some(*digest),
            Reference::Tag(_) => None,
        };
        let path = format!("manifests/{reference}");
        let index = self.small(source, &path, INDEX, digest, None, MAX_INDEX_SIZE, observer)?;
        let manifest = release_manifest(&index)?;
        let manifest = self.described(source, "manifests", &manifest, MAX_INDEX_SIZE, observer)?;
        let (document, signature) = layers(&manifest)?;
        Ok(SignedDocument {
            document: self.described(source, "blobs", &document, document::MAX_SIZE, observer)?,
            signature: self.described(source, "blobs", &signature, MAX_SIGNATURE_SIZE, observer)?,
        })
    }

    fn described(
        &mut self,
        source: usize,
        kind: &str,
        descriptor: &Descriptor,
        most: u64,
        observer: &mut Observer,
    ) -> Result<Vec<u8>, Stop> {
        let digest = descriptor.digest().to_string();
        let digest: Digest = digest.parse().map_err(|_| Cause::NotARelease)?;
        if descriptor.size() > most {
            return Err(Cause::TooLarge.into());
        }
        let (path, accept) = (format!("{kind}/{digest}"), MANIFEST);
        let size = Some(descriptor.size());
        self.small(source, &path, accept, Some(digest), size, most, observer)
    }

    #[allow(clippy::too_many_arguments)]
    fn small(
        &mut self,
        source: usize,
        path: &str,
        accept: &str,
        digest: Option<Digest>,
        size: Option<u64>,
        most: u64,
        observer: &mut Observer,
    ) -> Result<Vec<u8>, Stop> {
        let mut retry = Retry::new(self.pause);
        loop {
            let mut attempt = || {
                let response = self.get(source, path, Some(accept), None)?;
                if response.status() != StatusCode::OK {
                    return Err(self.refusal(source, &response));
                }
                let promised = response.headers().get("docker-content-digest");
                let promised: Option<Digest> = promised.and_then(|v| v.to_str().ok()?.parse().ok());
                let data = match (read_all(response, size.unwrap_or(most)), size) {
                    (Ok(data), Some(size)) if data.len() as u64 != size => Err(Cause::WrongSize),
                    (Err(Cause::TooLarge), Some(_)) => Err(Cause::WrongSize),
                    (result, _) => result,
                }?;
                // Behind a tag there is no digest to expect. What the registry says finds damage on the way.
                match digest.or(promised) {
                    Some(digest) if digest != Digest::of(&data) => Err(Cause::Digest),
                    _ => Ok(data),
                }
            };
            match attempt() {
                Ok(data) => return Ok(data),
                Err(cause) => retry.pause(cause, observer)?,
            }
        }
    }

    /// Completes all files, trying the sources in this order. A source that fails is asked last for the next archive.
    pub fn archives(
        &mut self,
        archives: &[Archive],
        order: &[usize],
        observer: &mut Observer,
    ) -> Result<(), Stop> {
        let mut order = order.to_vec();
        for source in &mut self.sources {
            source.time_left = self.share;
        }
        for (number, archive) in archives.iter().enumerate() {
            let mut partial = Partial::open(archive)?;
            let mut last = Cause::NotFound;
            let mut done = partial.is_complete()?;
            for source in order.clone() {
                if done {
                    break;
                }
                match self.archive_from(source, number, &mut partial, observer) {
                    Ok(()) => done = true,
                    Err(Stop::Source(cause)) => {
                        last = cause;
                        order.retain(|s| *s != source);
                        order.push(source);
                        let failed = Step::Failed {
                            source,
                            archive: Some(number),
                            cause,
                        };
                        tell(observer, failed)?;
                    }
                    Err(stop) => return Err(stop),
                }
            }
            if !done {
                return Err(Stop::Source(last));
            }
            let bytes = archive.size;
            tell(
                observer,
                Step::Progress {
                    archive: number,
                    bytes,
                },
            )?;
        }
        Ok(())
    }

    fn archive_from(
        &mut self,
        source: usize,
        number: usize,
        partial: &mut Partial,
        observer: &mut Observer,
    ) -> Result<(), Stop> {
        let mut retry = Retry::new(self.pause);
        let mut by_range = true;
        let mut last = Cause::TooSlow;
        loop {
            let before = partial.have;
            let started = Instant::now();
            let deadline = started + self.sources[source].time_left;
            match self.rest(source, number, partial, by_range, deadline, observer) {
                Ok(()) if partial.matches() => return Ok(()),
                Ok(()) => {
                    let to_blame = partial.only_from == Some(source);
                    partial.restart()?;
                    if to_blame {
                        return Err(Cause::Digest.into());
                    }
                }
                Err(Rest::NoRange) => by_range = false,
                Err(Rest::Stop(Stop::Source(cause))) => {
                    if partial.have.saturating_sub(before) >= GOOD_PROGRESS {
                        retry.failures = 0;
                    }
                    retry.pause(cause, observer)?;
                    last = cause;
                }
                Err(Rest::Stop(stop)) => return Err(stop),
            }
            let time_left = &mut self.sources[source].time_left;
            *time_left = time_left.saturating_sub(started.elapsed());
            if time_left.is_zero() {
                return Err(last.into());
            }
        }
    }

    /// Fetches what is missing. `partial` keeps what arrived, also after an error.
    fn rest(
        &mut self,
        source: usize,
        number: usize,
        partial: &mut Partial,
        by_range: bool,
        deadline: Instant,
        observer: &mut Observer,
    ) -> Result<(), Rest> {
        let (have, size) = (partial.have, partial.archive.size);
        if have == size {
            return Ok(());
        }
        let from = (by_range && have > 0).then_some(have);
        let path = format!("blobs/{}", partial.archive.digest);
        let response = self.get(source, &path, None, from)?;
        // Without a range, everything comes again. What is there is worth keeping: the connection may break earlier.
        let mut skip = match (response.status().as_u16(), from) {
            (200, _) => have,
            (206, Some(from)) if is_rest(response.headers(), from, size) => 0,
            (206 | 416, Some(_)) => return Err(Rest::NoRange),
            _ => return Err(self.refusal(source, &response).into()),
        };
        let mut missing = skip + size - have;
        let body = response.into_body();
        if body
            .content_length()
            .is_some_and(|length| length != missing)
        {
            return Err(Cause::WrongSize.into());
        }
        if partial.only_from != Some(source) {
            partial.only_from = (have == 0).then_some(source);
        }
        let mut body = body.into_reader();
        let mut buffer = vec![0; BUFFER_SIZE];
        let mut reported = Instant::now();
        loop {
            let n = match body.read(&mut buffer) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Cause::of_io(e).into()),
            };
            if n == 0 {
                return if missing == 0 {
                    Ok(())
                } else {
                    Err(Cause::Interrupted.into())
                };
            }
            if n as u64 > missing {
                partial.restart()?;
                return Err(Cause::WrongSize.into());
            }
            missing -= n as u64;
            let skipped = skip.min(n as u64);
            skip -= skipped;
            partial.append(&buffer[skipped as usize..n])?;
            if reported.elapsed() >= REPORT_INTERVAL {
                reported = Instant::now();
                let bytes = partial.have;
                tell(
                    observer,
                    Step::Progress {
                        archive: number,
                        bytes,
                    },
                )?;
            }
            if Instant::now() > deadline {
                return Err(Cause::TooSlow.into());
            }
        }
    }

    /// Sends a request, and again if the registry wants a login or our token has expired.
    fn get(
        &mut self,
        source: usize,
        path: &str,
        accept: Option<&str>,
        from: Option<u64>,
    ) -> Result<Response<Body>, Cause> {
        let Source {
            registry,
            authorization,
            ..
        } = &mut self.sources[source];
        let (plain_http, repository) = (registry.source.plain_http, &registry.source.repository);
        let scheme = if plain_http { "http" } else { "https" };
        let (host, name) = (repository.host.api(), &repository.path);
        let uri: Uri = format!("{scheme}://{host}/v2/{name}/{path}")
            .parse()
            .map_err(|_| Cause::Protocol)?;
        let send = |authorization: Option<&str>| {
            let request = Request {
                accept,
                authorization,
                from,
                plain_http,
            };
            self.http.get(uri.clone(), request)
        };
        if authorization.is_some() {
            let response = send(authorization.as_deref())?;
            if response.status() != StatusCode::UNAUTHORIZED {
                return Ok(response);
            }
            // The answer to an expired token may not name the token service. Harbor then asks for a login instead.
            *authorization = None;
        }
        let response = send(None)?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let header = auth::authorize(&self.http, registry, &uri, response.headers())?;
        *authorization = Some(header);
        send(authorization.as_deref())
    }

    fn refusal(&self, source: usize, response: &Response<Body>) -> Cause {
        refusal(response, self.sources[source].registry.login.is_some())
    }
}

/// Why the rest of an archive did not arrive.
enum Rest {
    /// The source cannot send a part of a file.
    NoRange,
    Stop(Stop),
}

impl<E: Into<Stop>> From<E> for Rest {
    fn from(error: E) -> Self {
        Rest::Stop(error.into())
    }
}

fn tell(observer: &mut Observer, step: Step) -> Result<(), Stop> {
    match observer(step) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(Stop::Cancelled),
    }
}

struct Retry {
    first: Duration,
    failures: u32,
}

impl Retry {
    fn new(first: Duration) -> Self {
        Retry { first, failures: 0 }
    }

    /// Waits before the next attempt, or gives the cause back if there should be none.
    fn pause(&mut self, cause: Cause, observer: &mut Observer) -> Result<(), Stop> {
        let wait = self
            .wait(cause, RandomState::new().hash_one(0))
            .ok_or(cause)?;
        let end = Instant::now() + wait;
        loop {
            tell(observer, Step::Waiting)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(REPORT_INTERVAL));
        }
    }

    fn wait(&mut self, cause: Cause, random: u64) -> Option<Duration> {
        if !cause.may_pass() || self.failures == RETRIES {
            return None;
        }
        // At least half of it, so that many systems that failed together do not come back together.
        let full = self.first * 2u32.pow(self.failures);
        let wait = full.mul_f64(0.5 + (random % 1000) as f64 / 2000.0);
        self.failures += 1;
        match cause {
            Cause::Busy { seconds, .. } => {
                let asked = Duration::from_secs(seconds.into());
                // Plus the pause, because it asks everybody for the same.
                (asked <= MAX_PAUSE).then_some(asked + wait)
            }
            _ => Some(wait),
        }
    }
}

/// The part of an archive that is in its file, and its hash.
struct Partial<'a> {
    archive: Archive<'a>,
    have: u64,
    hash: Sha256,
    /// The source, if one alone sent all of it to this process.
    only_from: Option<usize>,
}

impl<'a> Partial<'a> {
    /// Hashes what an earlier attempt has left.
    fn open(archive: &Archive<'a>) -> Result<Self, Stop> {
        let mut partial = Partial {
            archive: *archive,
            have: 0,
            hash: Sha256::default(),
            only_from: None,
        };
        if archive.file.metadata().map_err(Stop::File)?.len() > archive.size {
            partial.restart()?;
        }
        let mut buffer = vec![0; BUFFER_SIZE];
        loop {
            // Bounded, whatever kind of file it is.
            let most = (archive.size - partial.have).min(BUFFER_SIZE as u64) as usize;
            match archive.file.read_at(&mut buffer[..most], partial.have) {
                Ok(0) => return Ok(partial),
                Ok(n) => {
                    sha2::Digest::update(&mut partial.hash, &buffer[..n]);
                    partial.have += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Stop::File(e)),
            }
        }
    }

    fn append(&mut self, data: &[u8]) -> Result<(), Stop> {
        let file = self.archive.file;
        file.write_all_at(data, self.have).map_err(Stop::File)?;
        sha2::Digest::update(&mut self.hash, data);
        self.have += data.len() as u64;
        Ok(())
    }

    fn restart(&mut self) -> Result<(), Stop> {
        self.archive.file.set_len(0).map_err(Stop::File)?;
        self.have = 0;
        self.hash = Sha256::default();
        self.only_from = None;
        Ok(())
    }

    fn matches(&self) -> bool {
        Digest::from(self.hash.clone()) == self.archive.digest
    }

    /// Whether there is nothing to do. Starts again if the file has the right size but the wrong contents.
    fn is_complete(&mut self) -> Result<bool, Stop> {
        if self.have < self.archive.size {
            return Ok(false);
        }
        let matches = self.matches();
        if !matches {
            self.restart()?;
        }
        Ok(matches)
    }
}

fn release_manifest(index: &[u8]) -> Result<Descriptor, Cause> {
    let index: ImageIndex = serde_json::from_slice(index).map_err(|_| Cause::NotARelease)?;
    let is_release = |d: &Descriptor| {
        let annotations = d.annotations().as_ref();
        annotations.is_some_and(|a| a.contains_key(RELEASE_ANNOTATION))
    };
    one(index.manifests(), is_release)
}

/// The document and the signature.
fn layers(manifest: &[u8]) -> Result<(Descriptor, Descriptor), Cause> {
    let manifest: ImageManifest =
        serde_json::from_slice(manifest).map_err(|_| Cause::NotARelease)?;
    let layer = |media_type| one(manifest.layers(), |d| d.media_type().as_ref() == media_type);
    Ok((layer(DOCUMENT_TYPE)?, layer(SIGNATURE_TYPE)?))
}

/// Two would let different readers see different releases.
fn one(all: &[Descriptor], is_it: impl Fn(&Descriptor) -> bool) -> Result<Descriptor, Cause> {
    let mut found = all.iter().filter(|d| is_it(d));
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one.clone()),
        _ => Err(Cause::NotARelease),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};
    use std::io::Write;

    fn file(content: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(content).unwrap();
        file
    }

    #[test]
    fn pauses() {
        let mut retry = Retry::new(PAUSE);
        let mut waits = |random| -> Vec<_> {
            retry.failures = 0;
            std::iter::from_fn(|| retry.wait(Cause::Stalled, random))
                .map(|wait| wait.as_millis())
                .collect()
        };
        assert_eq!(waits(0), [500, 1000, 2000, 4000]);
        assert_eq!(waits(999), [999, 1999, 3998, 7996]);
        assert_eq!(Retry::new(PAUSE).wait(Cause::Digest, 0), None);
        assert_eq!(Retry::new(PAUSE).wait(Cause::NotFound, 0), None);
    }

    #[test]
    fn pauses_that_a_registry_asks_for() {
        let wait = |seconds| {
            let busy = Cause::Busy {
                status: 429,
                seconds,
            };
            Retry::new(PAUSE).wait(busy, 0).map(|w| w.as_millis())
        };
        assert_eq!(wait(0), Some(500));
        assert_eq!(wait(60), Some(60_500));
        assert_eq!(wait(61), None);
        assert_eq!(wait(u32::MAX), None);
    }

    #[test]
    fn a_pause_can_be_cancelled() {
        let mut retry = Retry::new(Duration::from_secs(100));
        let stop = retry.pause(Cause::Stalled, &mut |_| ControlFlow::Break(()));
        assert!(matches!(stop, Err(Stop::Cancelled)));
    }

    #[test]
    fn parts_of_files() {
        let whole = b"0123456789";
        let digest = Digest::of(whole);
        for (content, have, complete) in [
            (&b""[..], 0, false),
            (b"0123", 4, false),
            (b"0123456789", 10, true),
            (b"0123456780", 0, false),
            (b"0123456789x", 0, false),
        ] {
            let file = file(content);
            let archive = Archive {
                digest,
                size: 10,
                file: &file,
            };
            let mut partial = Partial::open(&archive).unwrap();
            assert_eq!(partial.is_complete().unwrap(), complete);
            assert_eq!(partial.have, have);
            partial.append(&whole[have as usize..]).unwrap();
            assert!(partial.matches());
            assert!(Partial::open(&archive).unwrap().is_complete().unwrap());
        }
    }

    fn descriptor(media_type: &str) -> Value {
        let digest = Digest::of(b"x").to_string();
        json!({"mediaType": media_type, "digest": digest, "size": 1})
    }

    fn index(marks: &[bool]) -> Vec<u8> {
        let manifests: Vec<_> = marks
            .iter()
            .map(|mark| {
                let mut manifest = descriptor(MANIFEST);
                if *mark {
                    manifest["annotations"] = json!({RELEASE_ANNOTATION: "v1"});
                }
                manifest
            })
            .collect();
        let index = json!({"schemaVersion": 2, "mediaType": INDEX, "manifests": manifests});
        index.to_string().into_bytes()
    }

    fn manifest(types: &[&str]) -> Vec<u8> {
        let layers: Vec<_> = types.iter().map(|t| descriptor(t)).collect();
        let config = descriptor("application/vnd.oci.empty.v1+json");
        let manifest = json!({"schemaVersion": 2, "config": config, "layers": layers});
        manifest.to_string().into_bytes()
    }

    proptest! {
        #[test]
        fn exactly_one_release(marks in prop::collection::vec(any::<bool>(), 0..6)) {
            let count = marks.iter().filter(|mark| **mark).count();
            prop_assert_eq!(release_manifest(&index(&marks)).is_ok(), count == 1);
        }

        #[test]
        fn exactly_one_document_and_signature(
            types in prop::collection::vec(
                prop::sample::select(vec![DOCUMENT_TYPE, SIGNATURE_TYPE, "text/plain"]), 0..6),
        ) {
            let count = |t| types.iter().filter(|other| **other == t).count();
            let right = count(DOCUMENT_TYPE) == 1 && count(SIGNATURE_TYPE) == 1;
            let found = layers(&manifest(&types));
            prop_assert_eq!(found.is_ok(), right);
            if let Ok((document, signature)) = found {
                prop_assert_eq!(document.media_type().as_ref(), DOCUMENT_TYPE);
                prop_assert_eq!(signature.media_type().as_ref(), SIGNATURE_TYPE);
            }
        }

        #[test]
        fn damaged_manifests_do_not_panic(at in any::<prop::sample::Index>(), byte in any::<u8>(), cut: bool) {
            for mut data in [index(&[true, false]), manifest(&[DOCUMENT_TYPE, SIGNATURE_TYPE])] {
                let at = at.index(data.len());
                data[at] = byte;
                if cut {
                    data.truncate(at);
                }
                let _ = release_manifest(&data);
                let _ = layers(&data);
            }
        }

        #[test]
        fn garbage_is_no_manifest(data in prop::collection::vec(any::<u8>(), 0..200)) {
            prop_assert!(release_manifest(&data).is_err());
            prop_assert!(layers(&data).is_err());
        }
    }
}
