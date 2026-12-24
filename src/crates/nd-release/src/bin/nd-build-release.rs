// SPDX-License-Identifier: GPL-3.0-or-later

//! Turns built trees of the Netdata Agent into a signed release. For the build system: no package ships it.
//!
//! packaging/oci/README.md describes how to run it.

use clap::{Args, Parser, Subcommand};
use nd_release::builder::steps::{self, Expected, Signature};
use nd_release::builder::{BuildError, LEVEL};
use nd_release::{Digest, Platform, Version};
use std::num::NonZero;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(about = "Turns built trees of the Netdata Agent into a signed release")]
struct Cli {
    #[command(subcommand)]
    step: Step,
}

#[derive(Subcommand)]
enum Step {
    /// Make the archives of one platform from a built tree. Prints the digest that 'combine' asks for
    Archive {
        /// The tree, with everything where a release has it
        #[arg(long)]
        tree: PathBuf,
        /// Such as linux/arm/v7
        #[arg(long, value_parser = |s: &str| Platform::try_from(s.to_owned()))]
        platform: Platform,
        /// Such as v2.14.0 or v2.14.0-12-nightly
        #[arg(long)]
        version: Version,
        /// What the tree was built from, as the full hash
        #[arg(long)]
        commit: String,
        /// The definition of the components
        #[arg(long, default_value = "packaging/oci/components.json")]
        components: PathBuf,
        /// How hard zstd tries, from 1 to 22
        #[arg(long, default_value_t = LEVEL, value_parser = clap::value_parser!(i32).range(1..=22))]
        level: i32,
        /// How many components to compress at once [default: one per processor]
        #[arg(long)]
        jobs: Option<usize>,
        /// A new directory for the archives
        #[arg(long)]
        out: PathBuf,
    },
    /// Write the document of a release, which is not signed yet. Prints its digest, to compare before it is signed
    Combine {
        /// When this build was started, in seconds since 1970. It orders builds of the same version
        #[arg(long)]
        created: u64,
        /// The definition of the components
        #[arg(long, default_value = "packaging/oci/components.json")]
        components: PathBuf,
        /// The digest that 'archive' printed, once for each platform. Take them from the jobs and not from the files
        #[arg(long = "digest")]
        digests: Vec<Digest>,
        #[command(flatten)]
        previous: PreviousArgs,
        /// The definition of the components that the release before was made with
        #[arg(long, requires = "previous")]
        previous_components: Option<PathBuf>,
        /// Accept that platforms are missing, or their digests: for tests, not for users
        #[arg(long)]
        partial: bool,
        /// A new file for the document, to be signed with: gpg --local-user 'FINGERPRINT!' --detach-sign
        #[arg(long)]
        out: PathBuf,
        /// The directories that 'archive' made
        #[arg(required = true)]
        platforms: Vec<PathBuf>,
    },
    /// Write the finished release, and read it back as a client does
    Finish {
        /// The document that 'combine' wrote
        #[arg(long)]
        document: PathBuf,
        /// The digest that 'combine' printed. Take it from the job and not from the file
        #[arg(long)]
        document_digest: Digest,
        /// Accept a document that was combined with --partial: for tests, not for users
        #[arg(long)]
        partial: bool,
        #[command(flatten)]
        signature: SignatureArgs,
        /// The armored public key that clients have
        #[arg(long)]
        public_key: PathBuf,
        /// The full fingerprint of that key
        #[arg(long)]
        fingerprint: String,
        /// A new directory for the OCI layout
        #[arg(long)]
        out: PathBuf,
        /// A new file for the same as an oci-archive, for systems without a network
        #[arg(long)]
        archive: Option<PathBuf>,
        /// The directories that 'archive' made
        #[arg(required = true)]
        platforms: Vec<PathBuf>,
    },
    /// Write a finished release again as an oci-archive with one platform only, for systems without a network
    Extract {
        /// The OCI layout that 'finish' wrote, or the oci-archive of it
        #[arg(long)]
        release: PathBuf,
        /// Such as linux/arm/v7
        #[arg(long, value_parser = |s: &str| Platform::try_from(s.to_owned()))]
        platform: Platform,
        /// The armored public key that clients have
        #[arg(long)]
        public_key: PathBuf,
        /// The full fingerprint of that key
        #[arg(long)]
        fingerprint: String,
        /// A new file
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct PreviousArgs {
    /// The document of the release before this one
    #[arg(long, requires = "previous_components")]
    previous: Option<PathBuf>,
    /// There is no release before this one
    #[arg(long)]
    first_release: bool,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct SignatureArgs {
    /// The signature that gpg --detach-sign made of the document
    #[arg(long)]
    signature: Option<PathBuf>,
    /// A secret key without a password to sign with: for tests
    #[arg(long)]
    secret_key: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Cli::parse().step) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(step: Step) -> Result<(), BuildError> {
    match step {
        Step::Archive {
            tree,
            platform,
            version,
            commit,
            components,
            level,
            jobs,
            out,
        } => {
            let jobs = match jobs {
                Some(jobs) => jobs,
                None => std::thread::available_parallelism().map_or(1, NonZero::get),
            };
            let made = (version, commit.as_str());
            let (digest, summary) =
                steps::archive(&tree, &platform, made, &components, level, jobs, &out)?;
            eprint!("{summary}");
            println!("{digest}");
            Ok(())
        }
        Step::Combine {
            created,
            components,
            digests,
            previous,
            previous_components,
            partial,
            out,
            platforms,
        } => {
            let expected = Expected {
                lists: digests.into_iter().collect(),
                previous: previous.previous.zip(previous_components),
                partial,
            };
            let (digest, summary) =
                steps::combine(&platforms, &components, created, &expected, &out)?;
            eprint!("{summary}");
            println!("{digest}");
            Ok(())
        }
        Step::Finish {
            document,
            document_digest,
            partial,
            signature,
            public_key,
            fingerprint,
            out,
            archive,
            platforms,
        } => {
            let signature = match (signature.signature, signature.secret_key) {
                (Some(file), _) => Signature::File(file),
                (None, Some(key)) => Signature::SecretKey(key),
                (None, None) => unreachable!("clap requires one"),
            };
            steps::finish(
                (&document, &document_digest),
                partial,
                &signature,
                (&fingerprint, &public_key),
                &platforms,
                &out,
                archive.as_deref(),
            )
        }
        Step::Extract {
            release,
            platform,
            public_key,
            fingerprint,
            out,
        } => steps::extract(&release, &platform, (&fingerprint, &public_key), &out),
    }
}
