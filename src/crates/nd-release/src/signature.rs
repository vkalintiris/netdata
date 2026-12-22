// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether a file was signed by Netdata.
//!
//! The library checks the mathematics of a signature. It also accepts signatures that are expired, use SHA-1, or are
//! made over normalised text, so the policy is here: one binary signature packet and nothing else, made by the primary
//! key of a pinned key, RSA with SHA-256 or stronger, not expired and not from the future.
//!
//! Keys are trusted because they are pinned, by their whole fingerprint. Neither the expiry date nor a revocation
//! inside a key is looked at: the keys come with the manager, so a key is withdrawn or renewed by an update of its
//! package.

use pgp::composed::{Deserializable, SignedPublicKey};
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::public_key::PublicKeyAlgorithm;
use pgp::packet::{
    Packet, PacketParser, Signature, SignatureType, SignatureVersion, SubpacketType,
};
use pgp::types::{Fingerprint, KeyDetails};
use std::time::{Duration, SystemTime};

/// A signature of an RSA-4096 key takes less than 1 KiB.
pub const MAX_SIZE: u64 = 4096;

/// Lets a clock in the wrong time zone pass.
const CLOCK_ERROR: Duration = Duration::from_secs(24 * 3600);

/// The keys that may sign releases. There can be several, so that a new key can be introduced before the old one goes.
#[derive(Debug)]
pub struct KeyRing(Vec<SignedPublicKey>);

#[derive(Debug, thiserror::Error)]
#[error("the pinned key {fingerprint} cannot be used: {reason}")]
pub struct KeyError {
    fingerprint: String,
    reason: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    #[error("the signature file is not a single binary OpenPGP signature: {0}")]
    Malformed(String),
    #[error("the signature is of a kind that is not accepted: {0}")]
    WeakOrOther(String),
    #[error("the release is signed by {0}, which is not a key of Netdata that this manager knows")]
    UnknownKey(String),
    #[error("the signature does not match: the release was changed after it was signed")]
    Mismatch,
    #[error("the signature has expired: get a current release, or check the clock of this system")]
    Expired,
    #[error("the signature is from the future: check the clock of this system")]
    FromTheFuture,
}

impl KeyRing {
    /// Takes armored public keys, each with the fingerprint it must have.
    pub fn new(keys: &[(&str, &str)]) -> Result<Self, KeyError> {
        let mut ring = Vec::new();
        for (fingerprint, armored) in keys {
            let error = |reason: String| KeyError {
                fingerprint: fingerprint.to_string(),
                reason,
            };
            let (key, _) =
                SignedPublicKey::from_string(armored).map_err(|e| error(e.to_string()))?;
            let found = key.primary_key.fingerprint().to_string();
            if !found.eq_ignore_ascii_case(fingerprint) {
                return Err(error(format!("the key is {found}")));
            }
            if key.primary_key.algorithm() != PublicKeyAlgorithm::RSA {
                return Err(error("it is not an RSA key".into()));
            }
            ring.push(key);
        }
        Ok(KeyRing(ring))
    }

    /// Succeeds only if a pinned key signed exactly this data.
    pub fn verify(
        &self,
        data: &[u8],
        signature: &[u8],
        now: SystemTime,
    ) -> Result<Fingerprint, SignatureError> {
        let signature = parse(signature)?;
        let config = signature
            .config()
            .filter(|_| signature.version() == SignatureVersion::V4)
            .ok_or_else(|| {
                SignatureError::WeakOrOther(format!("version {:?}", signature.version()))
            })?;
        if config.typ != SignatureType::Binary {
            return Err(SignatureError::WeakOrOther(format!(
                "type {:?}",
                config.typ
            )));
        }
        if config.pub_alg != PublicKeyAlgorithm::RSA {
            return Err(SignatureError::WeakOrOther(format!("{:?}", config.pub_alg)));
        }
        if !matches!(
            config.hash_alg,
            HashAlgorithm::Sha256 | HashAlgorithm::Sha384 | HashAlgorithm::Sha512
        ) {
            return Err(SignatureError::WeakOrOther(config.hash_alg.to_string()));
        }
        // The signer says that whoever does not understand a critical part must not accept the signature.
        if let Some(part) = config.hashed_subpackets().find(|p| {
            p.is_critical
                && !matches!(
                    p.typ(),
                    SubpacketType::SignatureCreationTime
                        | SubpacketType::SignatureExpirationTime
                        | SubpacketType::IssuerKeyId
                        | SubpacketType::IssuerFingerprint
                )
        }) {
            return Err(SignatureError::WeakOrOther(format!(
                "critical subpacket {:?}",
                part.typ()
            )));
        }

        // The signature names its key, but only as a hint: every pinned key is tried.
        let Some(key) = self
            .0
            .iter()
            .find(|key| signature.verify(&key.primary_key, data).is_ok())
        else {
            return Err(self.why_not(&signature));
        };

        // Both functions read only what the signature covers.
        let created: SystemTime = signature
            .created()
            .ok_or_else(|| SignatureError::WeakOrOther("no creation time".into()))?
            .into();
        if created > now + CLOCK_ERROR {
            return Err(SignatureError::FromTheFuture);
        }
        let lifetime = signature.signature_expiration_time();
        if let Some(seconds) = lifetime.and_then(|l| l.as_secs())
            && created + Duration::from_secs(seconds.into()) <= now
        {
            return Err(SignatureError::Expired);
        }
        Ok(key.primary_key.fingerprint())
    }

    fn why_not(&self, signature: &Signature) -> SignatureError {
        let named = signature.issuer_fingerprint();
        let known = named
            .iter()
            .any(|f| self.0.iter().any(|k| k.primary_key.fingerprint() == **f));
        if known {
            return SignatureError::Mismatch;
        }
        SignatureError::UnknownKey(match named.first() {
            Some(fingerprint) => format!("key {fingerprint}"),
            None => "an unnamed key".into(),
        })
    }
}

fn parse(data: &[u8]) -> Result<Signature, SignatureError> {
    let malformed = |reason: String| SignatureError::Malformed(reason);
    if data.len() as u64 > MAX_SIZE {
        return Err(malformed(format!("larger than {MAX_SIZE} bytes")));
    }
    let mut packets = PacketParser::new(data);
    let signature = match packets.next() {
        Some(Ok(Packet::Signature(signature))) => signature,
        Some(Ok(_)) => return Err(malformed("another kind of packet".into())),
        Some(Err(e)) => return Err(malformed(e.to_string())),
        None => return Err(malformed("empty".into())),
    };
    // Asking for another packet would not do: the library takes an incomplete one for the end.
    if !packets.into_inner().is_empty() {
        return Err(malformed("something follows the signature".into()));
    }
    Ok(signature)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::builder;
    use pgp::composed::{KeyType, SecretKeyParamsBuilder, SignedSecretKey, SubkeyParamsBuilder};
    use pgp::packet::{SignatureConfig, Subpacket, SubpacketData};
    use pgp::ser::Serialize;
    use pgp::types::SigningKey;
    use pgp::types::{Password, Timestamp};
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};
    use std::sync::LazyLock;

    /// Small keys, because making a large one takes long.
    fn generate() -> SignedSecretKey {
        let subkey = SubkeyParamsBuilder::default()
            .key_type(KeyType::Rsa(2048))
            .can_sign(true)
            .build()
            .unwrap();
        SecretKeyParamsBuilder::default()
            .key_type(KeyType::Rsa(2048))
            .can_certify(true)
            .can_sign(true)
            .primary_user_id("Test <test@example.com>".into())
            .subkey(subkey)
            .build()
            .unwrap()
            .generate(&mut rand::rng())
            .unwrap()
    }

    pub static KEY: LazyLock<SignedSecretKey> = LazyLock::new(generate);
    static OTHER: LazyLock<SignedSecretKey> = LazyLock::new(generate);
    static SIGNATURE: LazyLock<Vec<u8>> = LazyLock::new(|| builder::sign(&KEY, DATA).unwrap());

    const DATA: &[u8] = b"signed data";

    fn pin(key: &SignedSecretKey) -> (String, String) {
        let key = key.to_public_key();
        (
            key.primary_key.fingerprint().to_string(),
            key.to_armored_string(Default::default()).unwrap(),
        )
    }

    pub fn ring() -> KeyRing {
        let (fingerprint, key) = pin(&KEY);
        KeyRing::new(&[(&fingerprint, &key)]).unwrap()
    }

    struct Options {
        typ: SignatureType,
        hash: HashAlgorithm,
        created: Option<SystemTime>,
        extra: Vec<Subpacket>,
        unhashed: Vec<Subpacket>,
    }

    impl Default for Options {
        fn default() -> Self {
            Options {
                typ: SignatureType::Binary,
                hash: HashAlgorithm::Sha256,
                created: Some(SystemTime::now()),
                extra: vec![],
                unhashed: vec![],
            }
        }
    }

    fn sign(options: Options) -> Vec<u8> {
        let key = &KEY.primary_key;
        let mut config = SignatureConfig::v4(options.typ, PublicKeyAlgorithm::RSA, options.hash);
        let regular = |data| Subpacket::regular(data).unwrap();
        config.hashed_subpackets =
            vec![regular(SubpacketData::IssuerFingerprint(key.fingerprint()))];
        if let Some(created) = options.created {
            let created = Timestamp::try_from(created).unwrap();
            config
                .hashed_subpackets
                .push(regular(SubpacketData::SignatureCreationTime(created)));
        }
        config.hashed_subpackets.extend(options.extra);
        config.unhashed_subpackets = options.unhashed;
        let signature = config.sign(key, &Password::empty(), DATA).unwrap();
        packet(&signature)
    }

    fn packet(signature: &Signature) -> Vec<u8> {
        let mut out = Vec::new();
        Packet::from(signature.clone()).to_writer(&mut out).unwrap();
        out
    }

    fn verify(signature: &[u8]) -> Result<Fingerprint, SignatureError> {
        ring().verify(DATA, signature, SystemTime::now())
    }

    fn is_other(result: Result<Fingerprint, SignatureError>, reason: &str) {
        match result {
            Err(SignatureError::WeakOrOther(e)) => assert!(e.contains(reason), "{e}: {reason}"),
            other => panic!("{reason}: {other:?}"),
        }
    }

    #[test]
    fn a_good_signature_is_accepted() {
        let fingerprint = KEY.primary_key.fingerprint();
        assert_eq!(verify(&SIGNATURE), Ok(fingerprint.clone()));
        for hash in [
            HashAlgorithm::Sha256,
            HashAlgorithm::Sha384,
            HashAlgorithm::Sha512,
        ] {
            let options = Options {
                hash,
                ..Default::default()
            };
            assert_eq!(verify(&sign(options)), Ok(fingerprint.clone()));
        }
        // Any of several pinned keys will do.
        let (a, b) = (pin(&OTHER), pin(&KEY));
        let ring = KeyRing::new(&[(&a.0, &a.1), (&b.0, &b.1)]).unwrap();
        assert_eq!(
            ring.verify(DATA, &SIGNATURE, SystemTime::now()),
            Ok(fingerprint)
        );
    }

    #[test]
    fn changed_data_is_refused() {
        let now = SystemTime::now();
        for data in [&b"signed datA"[..], b"", b"signed data\n"] {
            assert_eq!(
                ring().verify(data, &SIGNATURE, now),
                Err(SignatureError::Mismatch)
            );
        }
    }

    #[test]
    fn other_keys_are_refused() {
        let signature = builder::sign(&OTHER, DATA).unwrap();
        let named = OTHER.primary_key.fingerprint();
        assert_eq!(
            verify(&signature),
            Err(SignatureError::UnknownKey(format!("key {named}")))
        );
        // A subkey is not pinned, even if the pinned key vouches for it.
        let subkey = &KEY.secret_subkeys[0].key;
        let mut config = SignatureConfig::v4(
            SignatureType::Binary,
            PublicKeyAlgorithm::RSA,
            HashAlgorithm::Sha256,
        );
        config.hashed_subpackets = vec![
            Subpacket::regular(SubpacketData::SignatureCreationTime(Timestamp::now())).unwrap(),
            Subpacket::regular(SubpacketData::IssuerFingerprint(subkey.fingerprint())).unwrap(),
        ];
        let signature = config.sign(subkey, &Password::empty(), DATA).unwrap();
        signature.verify(subkey.public_key(), DATA).unwrap();
        assert!(matches!(
            verify(&packet(&signature)),
            Err(SignatureError::UnknownKey(_))
        ));
    }

    #[test]
    fn weak_and_text_signatures_are_refused() {
        // The library makes and accepts both.
        for (typ, hash, reason) in [
            (SignatureType::Binary, HashAlgorithm::Sha1, "SHA1"),
            (SignatureType::Binary, HashAlgorithm::Sha224, "SHA224"),
            (SignatureType::Text, HashAlgorithm::Sha256, "Text"),
        ] {
            let signature = sign(Options {
                typ,
                hash,
                ..Default::default()
            });
            let parsed = parse(&signature).unwrap();
            parsed.verify(KEY.primary_key.public_key(), DATA).unwrap();
            is_other(verify(&signature), reason);
        }
    }

    /// The library cannot make this one, so it is put together here: a signature of the format before the current one
    /// covers the data, its type and its date.
    #[test]
    fn signatures_of_version_3_are_refused() {
        let key = &KEY.primary_key;
        let now = Timestamp::now();
        let config = SignatureConfig::v3(
            SignatureType::Binary,
            PublicKeyAlgorithm::RSA,
            HashAlgorithm::Sha256,
            now,
            key.legacy_key_id(),
        );
        let mut covered = DATA.to_vec();
        covered.push(SignatureType::Binary.into());
        covered.extend(now.as_secs().to_be_bytes());
        let digest = Sha256::digest(&covered);
        let made = key
            .sign(&Password::empty(), HashAlgorithm::Sha256, &digest)
            .unwrap();
        let signature = Signature::from_config(config, [digest[0], digest[1]], made).unwrap();
        signature.verify(key.public_key(), DATA).unwrap();
        is_other(verify(&packet(&signature)), "version V3");
    }

    #[test]
    fn other_algorithms_are_refused() {
        // An obsolete name of RSA, for keys that can only sign. The library treats it as RSA.
        let key = &KEY.primary_key;
        let mut config = SignatureConfig::v4(
            SignatureType::Binary,
            PublicKeyAlgorithm::RSASign,
            HashAlgorithm::Sha256,
        );
        let date = SubpacketData::SignatureCreationTime(Timestamp::now());
        config.hashed_subpackets = vec![Subpacket::regular(date).unwrap()];
        let signature = config.sign(key, &Password::empty(), DATA).unwrap();
        signature.verify(key.public_key(), DATA).unwrap();
        is_other(verify(&packet(&signature)), "RSASign");

        let other = SecretKeyParamsBuilder::default()
            .key_type(KeyType::Ed25519Legacy)
            .can_sign(true)
            .primary_user_id("Test <test@example.com>".into())
            .build()
            .unwrap()
            .generate(&mut rand::rng())
            .unwrap();
        let (fingerprint, armored) = pin(&other);
        let error = KeyRing::new(&[(&fingerprint, &armored)]).unwrap_err();
        assert!(error.to_string().contains("not an RSA key"), "{error}");
    }

    #[test]
    fn dates_are_checked() {
        let hour = Duration::from_secs(3600);
        let now = SystemTime::now();
        let expires = |seconds| {
            let data = SubpacketData::SignatureExpirationTime(
                Duration::from_secs(seconds).try_into().unwrap(),
            );
            Subpacket::regular(data).unwrap()
        };
        let old = |extra, unhashed| {
            sign(Options {
                created: Some(now - 2 * hour),
                extra,
                unhashed,
                ..Default::default()
            })
        };
        assert_eq!(
            verify(&old(vec![expires(3600)], vec![])),
            Err(SignatureError::Expired)
        );
        assert!(verify(&old(vec![expires(3 * 3600)], vec![])).is_ok());
        // Anyone can add to the part that is not signed.
        let extended = old(vec![expires(3600)], vec![expires(1_000_000)]);
        assert_eq!(verify(&extended), Err(SignatureError::Expired));

        let future = |ahead| {
            sign(Options {
                created: Some(now + ahead),
                ..Default::default()
            })
        };
        assert!(verify(&future(20 * hour)).is_ok());
        assert_eq!(
            verify(&future(30 * hour)),
            Err(SignatureError::FromTheFuture)
        );

        let undated = |unhashed| {
            sign(Options {
                created: None,
                unhashed,
                ..Default::default()
            })
        };
        is_other(verify(&undated(vec![])), "no creation time");
        let date = SubpacketData::SignatureCreationTime(Timestamp::now());
        let dated_by_others = undated(vec![Subpacket::regular(date).unwrap()]);
        is_other(verify(&dated_by_others), "no creation time");
    }

    #[test]
    fn unknown_critical_parts_are_refused() {
        let policy = |make: fn(SubpacketData) -> pgp::errors::Result<Subpacket>| {
            sign(Options {
                extra: vec![make(SubpacketData::PolicyURI("https://example.com".into())).unwrap()],
                ..Default::default()
            })
        };
        assert!(verify(&policy(Subpacket::regular)).is_ok());
        is_other(verify(&policy(Subpacket::critical)), "critical subpacket");
    }

    #[test]
    fn other_files_are_not_signatures() {
        let good = &*SIGNATURE;
        let twice = [&good[..], &good[..]].concat();
        let trailing = |more: &[u8]| [&good[..], more].concat();
        let key = pgp::composed::ArmorOptions::default();
        let armored = pgp::composed::DetachedSignature::new(parse(good).unwrap())
            .to_armored_bytes(key)
            .unwrap();
        let mut public_key = Vec::new();
        KEY.to_public_key().to_writer(&mut public_key).unwrap();
        public_key.truncate(MAX_SIZE as usize);
        for (name, data) in [
            ("empty", vec![]),
            ("two signatures", twice),
            ("trailing zero", trailing(&[0])),
            ("trailing text", trailing(b"x")),
            ("trailing header", trailing(&[0x88])),
            ("trailing padding", trailing(&[0xd5, 1, 0])),
            ("trailing marker", trailing(&[0xca, 3, b'P', b'G', b'P'])),
            ("armored", armored),
            ("key", public_key),
            ("large", vec![0x88; MAX_SIZE as usize + 1]),
            ("text", DATA.to_vec()),
        ] {
            let result = verify(&data);
            assert!(
                matches!(result, Err(SignatureError::Malformed(_))),
                "{name}: {result:?}"
            );
        }
        for len in 1..good.len() {
            let result = verify(&good[..len]);
            assert!(
                matches!(result, Err(SignatureError::Malformed(_))),
                "{len}: {result:?}"
            );
        }
    }

    #[test]
    fn a_key_must_have_the_pinned_fingerprint() {
        let (fingerprint, key) = pin(&KEY);
        let other = pin(&OTHER).0;
        let error = KeyRing::new(&[(&other, &key)]).unwrap_err().to_string();
        assert!(
            error.contains(&other) && error.contains(&fingerprint),
            "{error}"
        );
        assert!(KeyRing::new(&[(&fingerprint[8..], &key)]).is_err());
        assert!(KeyRing::new(&[(&fingerprint, "no key")]).is_err());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        #[test]
        fn a_changed_signature_is_refused(at: prop::sample::Index, bit in 0..8u8) {
            let mut signature = SIGNATURE.clone();
            let at = at.index(signature.len());
            signature[at] ^= 1 << bit;
            // The parts that are not signed, a hint of the key among them, may change without harm.
            if let Ok(key) = verify(&signature) {
                prop_assert_eq!(key, KEY.primary_key.fingerprint());
                let (a, b) = (parse(&signature).unwrap(), parse(&SIGNATURE).unwrap());
                let hashed = |s: &Signature| s.config().unwrap().hashed_subpackets.clone();
                prop_assert_eq!(hashed(&a), hashed(&b));
            }
        }
    }
}
