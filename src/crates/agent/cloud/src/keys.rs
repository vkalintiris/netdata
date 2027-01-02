// SPDX-License-Identifier: GPL-3.0-or-later
//! The RSA key pair of a claimed Agent: `private.pem` and `public.pem`, as OpenSSL writes them, and
//! the challenge of the OTP exchange, encrypted with RSA-OAEP, SHA-1 and MGF1-SHA-1 (OpenSSL's
//! defaults).

use std::io;
use std::path::Path;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der};
use aws_lc_rs::rsa::{KeySize, OAEP_SHA1_MGF1SHA1, OaepPrivateDecryptingKey, PrivateDecryptingKey};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::conf::write_private;
use crate::ini::FILE_LIMIT;

const PEM_LINE: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("cannot read the private key: {0}")]
    Read(#[from] io::Error),
    #[error("not an RSA private key in PEM form")]
    Format,
    #[error("cannot decrypt the challenge")]
    Decrypt,
}

pub(crate) struct PrivateKey(OaepPrivateDecryptingKey);

impl PrivateKey {
    /// Accepts PKCS#8 (`PRIVATE KEY`) and PKCS#1 (`RSA PRIVATE KEY`, from older tools).
    pub(crate) fn from_pem(pem: &str) -> Result<Self, KeyError> {
        let der = match pem_body(pem, "PRIVATE KEY") {
            Some(der) => der,
            None => pkcs8(&pem_body(pem, "RSA PRIVATE KEY").ok_or(KeyError::Format)?),
        };
        let key = PrivateDecryptingKey::from_pkcs8(&der).map_err(|_| KeyError::Format)?;
        OaepPrivateDecryptingKey::new(key)
            .map(Self)
            .map_err(|_| KeyError::Format)
    }

    pub(crate) fn load(dir: &Path) -> Result<Self, KeyError> {
        Self::from_pem(&nd_files::read_text(&dir.join("private.pem"), FILE_LIMIT)?)
    }

    pub(crate) fn decrypt(&self, challenge: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut plain = vec![0; self.0.min_output_size()];
        let n = self
            .0
            .decrypt(&OAEP_SHA1_MGF1SHA1, challenge, &mut plain, None)
            .map_err(|_| KeyError::Decrypt)?
            .len();
        plain.truncate(n);
        Ok(plain)
    }
}

/// Creates the pair unless `public.pem`, written last, says there is one. CPU heavy.
pub(crate) fn ensure_pair(dir: &Path) -> Result<(), String> {
    let public = dir.join("public.pem");
    if public.exists() {
        return Ok(());
    }
    let failed = || "Cannot generate RSA key".to_string();
    let key = PrivateDecryptingKey::generate(KeySize::Rsa2048).map_err(|_| failed())?;
    let private_der = AsDer::<Pkcs8V1Der>::as_der(&key).map_err(|_| failed())?;
    let public_der = AsDer::<PublicKeyX509Der>::as_der(&key.public_key()).map_err(|_| failed())?;

    let private = dir.join("private.pem");
    write_private(
        &private,
        pem("PRIVATE KEY", private_der.as_ref()).as_bytes(),
    )
    .map_err(|_| format!("Cannot write private key file: {}", private.display()))?;
    write_private(&public, pem("PUBLIC KEY", public_der.as_ref()).as_bytes())
        .map_err(|_| format!("Cannot write public key file: {}", public.display()))
}

pub(crate) fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in text.as_bytes().chunks(PEM_LINE) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub(crate) fn pem_body(pem: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let (_, rest) = pem.split_once(&begin)?;
    let (body, _) = rest.split_once(&end)?;
    let body: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD.decode(body).ok()
}

/// Wraps a PKCS#1 `RSAPrivateKey` into the PKCS#8 `PrivateKeyInfo` that the library reads.
fn pkcs8(pkcs1: &[u8]) -> Vec<u8> {
    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let length = value.len().to_be_bytes();
        let skip = length.iter().take_while(|b| **b == 0).count();
        match value.len() {
            0..0x80 => out.extend(length.last()),
            _ => {
                let bytes = length.get(skip..).unwrap_or_default();
                out.push(0x80 | bytes.len() as u8);
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(value);
        out
    }
    // version 0, then rsaEncryption with NULL parameters
    let mut info = vec![0x02, 0x01, 0x00];
    info.extend_from_slice(&[
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ]);
    info.extend(tlv(0x04, pkcs1));
    tlv(0x30, &info)
}

#[cfg(test)]
mod tests {
    use super::*;

    // the files of tests/fixtures were made with OpenSSL 3.5:
    //   openssl genrsa -out k8.pem 2048; openssl rsa -in k8.pem -traditional -out k1.pem
    //   openssl rsa -in k8.pem -pubout -out pub.pem
    //   openssl pkeyutl -encrypt -pubin -inkey pub.pem -pkeyopt rsa_padding_mode:oaep -in plain
    const CHALLENGE: &str = include_str!("../tests/fixtures/challenge.b64");
    const PLAIN: &[u8] = b"0b7f8a36-9f0e-4c1a-9a52-2f6f1f3c9d11";

    fn challenge() -> Vec<u8> {
        let text: String = CHALLENGE.split_ascii_whitespace().collect();
        STANDARD.decode(text).unwrap()
    }

    #[test]
    fn decrypts_what_openssl_encrypted_with_either_key_form() {
        // a throwaway key; without its header line, which scanners for leaked keys look for
        for (label, body) in [
            (
                "PRIVATE KEY",
                include_str!("../tests/fixtures/throwaway-pkcs8.b64"),
            ),
            (
                "RSA PRIVATE KEY",
                include_str!("../tests/fixtures/throwaway-pkcs1.b64"),
            ),
        ] {
            let pem = format!("-----BEGIN {label}-----\n{body}-----END {label}-----\n");
            let key = PrivateKey::from_pem(&pem).unwrap();
            assert_eq!(key.decrypt(&challenge()).unwrap(), PLAIN);
        }
    }

    #[test]
    fn a_public_key_is_written_as_openssl_writes_it() {
        let openssl = include_str!("../tests/fixtures/throwaway-public.pem");
        let der = pem_body(openssl, "PUBLIC KEY").unwrap();
        assert_eq!(pem("PUBLIC KEY", &der), openssl);
    }

    #[test]
    fn a_new_pair_is_made_once_and_garbage_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        ensure_pair(dir.path()).unwrap();
        let first = std::fs::read(dir.path().join("private.pem")).unwrap();
        ensure_pair(dir.path()).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("private.pem")).unwrap(),
            first
        );
        let key = PrivateKey::load(dir.path()).unwrap();
        for bad in [&b""[..], &[0; 256], &challenge()] {
            assert!(key.decrypt(bad).is_err());
        }
        for bad in [
            "",
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        ] {
            assert!(PrivateKey::from_pem(bad).is_err());
        }
    }
}
