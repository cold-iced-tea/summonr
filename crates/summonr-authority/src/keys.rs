//! Ed25519 identities: key ids, domain-separated signatures, PKCS#8 PEM
//! encoding/encryption, and signed familiar grants.
//! All cryptography comes from `ed25519-dalek` and `ring`; nothing here is homemade.

use base64::Engine;
use ed25519_dalek::pkcs8::{spki::der::pem::LineEnding, DecodePrivateKey, EncodePrivateKey};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::fmt;
use summonr_proto::util::sha256_hex;

/// Signed request bytes are this prefix followed by the payload bytes.
pub const REQUEST_DOMAIN: &[u8] = b"summonr-signed-request-v1\0";
/// Signed reply bytes are this prefix followed by the payload bytes.
pub const REPLY_DOMAIN: &[u8] = b"summonr-signed-response-v1\0";
/// Signed familiar grant bytes are this prefix followed by the canonical grant payload.
pub const FAMILIAR_GRANT_DOMAIN: &[u8] = b"summonr-familiar-grant-v1\0";

/// Legacy v1 encrypted key file prefix (rejected on decrypt).
pub const ENC_PREFIX: &str = "summonr-enc-v1:";
/// Current v2 (PBKDF2-HMAC-SHA256 + AES-256-GCM) encrypted key file prefix.
pub const ENC_PREFIX_V2: &str = "summonr-enc-v2:";
const PBKDF2_ITERS: u32 = 600_000;
/// Maximum base64 length accepted by `decrypt_pem` before decoding (64 KiB).
const MAX_ENCRYPTED_PEM_B64_LEN: usize = 64 * 1024;

fn zeroize_slice(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, mutable reference to a `u8`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

struct ZeroizingArray<const N: usize>([u8; N]);

impl<const N: usize> Drop for ZeroizingArray<N> {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

struct ZeroizingVec(Vec<u8>);

impl Drop for ZeroizingVec {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

fn valid_familiar_grant_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ':' || c == '*')
}

/// A private signing key. It is never serialized anywhere but its key file.
pub struct Keypair {
    signing: SigningKey,
}

/// A 32-byte Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PublicKey(pub [u8; 32]);

impl fmt::Debug for Keypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keypair({})", self.public().id())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text())
    }
}

pub fn generate() -> Keypair {
    use rand_core::RngCore;
    let mut seed = ZeroizingArray([0u8; 32]);
    rand_core::OsRng.fill_bytes(&mut seed.0);
    Keypair {
        signing: SigningKey::from_bytes(&seed.0),
    }
}

impl Keypair {
    pub fn from_secret(secret: &[u8; 32]) -> Keypair {
        Keypair {
            signing: SigningKey::from_bytes(secret),
        }
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(self.signing.verifying_key().to_bytes())
    }

    /// Sign `domain` followed by `payload`. The domain keeps a signature made
    /// for one purpose from being accepted for another.
    pub fn sign(&self, domain: &[u8], payload: &[u8]) -> [u8; 64] {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.signing.sign(&msg).to_bytes()
    }

    /// Encode this signing key as a PKCS#8 PEM document (LF line endings).
    pub fn to_pkcs8_pem(&self) -> Result<String, String> {
        self.signing
            .to_pkcs8_pem(LineEnding::LF)
            .map(|z| z.to_string())
            .map_err(|_| "cannot encode the key".to_string())
    }

    /// Decode an Ed25519 signing key from a PKCS#8 PEM document.
    pub fn from_pkcs8_pem(pem: &str) -> Result<Keypair, String> {
        let signing = SigningKey::from_pkcs8_pem(pem)
            .map_err(|_| "not an Ed25519 PKCS#8 key".to_string())?;
        Ok(Keypair { signing })
    }
}

impl PublicKey {
    /// Lowercase hex SHA-256 of the raw public key bytes.
    pub fn id(&self) -> String {
        sha256_hex(&self.0)
    }

    pub fn text(&self) -> String {
        format!(
            "ed25519:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.0)
        )
    }

    pub fn parse(text: &str) -> Result<PublicKey, String> {
        let b64 = text
            .trim()
            .strip_prefix("ed25519:")
            .ok_or_else(|| "a public key looks like ed25519:<base64url>".to_string())?;
        if b64.len() != 43 {
            return Err("an Ed25519 public key is 32 bytes".to_string());
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(b64)
            .map_err(|_| "the public key is not valid base64url".to_string())?;
        let raw: [u8; 32] = bytes
            .try_into()
            .map_err(|_| "an Ed25519 public key is 32 bytes".to_string())?;
        let vk = VerifyingKey::from_bytes(&raw)
            .map_err(|_| "not a valid Ed25519 public key".to_string())?;
        if vk.is_weak() {
            return Err("weak Ed25519 public key is not allowed".to_string());
        }
        Ok(PublicKey(raw))
    }

    /// Strict verification of `domain` followed by `payload`.
    pub fn verify(&self, domain: &[u8], payload: &[u8], sig: &[u8]) -> bool {
        let Ok(key) = VerifyingKey::from_bytes(&self.0) else {
            return false;
        };
        if key.is_weak() {
            return false;
        }
        let Ok(sig) = Signature::from_slice(sig) else {
            return false;
        };
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        key.verify_strict(&msg, &sig).is_ok()
    }
}

/// A key id in groups of four Unicode scalar values, for comparing by eye.
pub fn grouped(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + id.len() / 4);
    for (i, ch) in id.chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// A delegated familiar grant signed by an offline root key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FamiliarGrant {
    pub version: u32,
    pub name: String,
    pub public_key: String,
    #[serde(default)]
    pub rituals: Vec<String>,
    #[serde(default)]
    pub pacts: Vec<String>,
    pub issued_at_ms: i64,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    pub root_key_id: String,
    pub signature: String,
}

impl FamiliarGrant {
    fn canonical_payload(&self) -> String {
        serde_json::json!({
            "expires_at_ms": self.expires_at_ms,
            "issued_at_ms": self.issued_at_ms,
            "name": self.name,
            "pacts": self.pacts,
            "public_key": self.public_key,
            "rituals": self.rituals,
            "root_key_id": self.root_key_id,
            "version": self.version,
        })
        .to_string()
    }

    /// Sign a new version-1 familiar grant with `root`.
    pub fn sign(
        root: &Keypair,
        name: String,
        public_key: &PublicKey,
        rituals: Vec<String>,
        pacts: Vec<String>,
        issued_at_ms: i64,
        expires_at_ms: Option<i64>,
    ) -> Self {
        let mut grant = Self {
            version: 1,
            name,
            public_key: public_key.text(),
            rituals,
            pacts,
            issued_at_ms,
            expires_at_ms,
            root_key_id: root.public().id(),
            signature: String::new(),
        };
        let payload = grant.canonical_payload();
        let sig_bytes = root.sign(FAMILIAR_GRANT_DOMAIN, payload.as_bytes());
        grant.signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
        grant
    }

    /// Verify this grant against `root_pub` at `now_ms`, returning the familiar's [`PublicKey`].
    pub fn verify(&self, root_pub: &PublicKey, now_ms: i64) -> Result<PublicKey, String> {
        if self.version != 1 {
            return Err(format!("unsupported familiar grant version: {}", self.version));
        }
        if !valid_familiar_grant_name(&self.name) {
            return Err("familiar grant name is invalid".into());
        }
        if self.root_key_id != root_pub.id() {
            return Err("familiar grant root_key_id does not match root key".into());
        }
        if self.issued_at_ms < 0 {
            return Err("familiar grant issued_at_ms must be non-negative".into());
        }
        if self.issued_at_ms > now_ms.saturating_add(120_000) {
            return Err("familiar grant issued_at_ms is in the future".into());
        }
        if let Some(exp) = self.expires_at_ms {
            if exp < 0 || exp < self.issued_at_ms {
                return Err("familiar grant expires_at_ms precedes issued_at_ms".into());
            }
            if now_ms > exp {
                return Err("familiar grant has expired".into());
            }
        }
        let familiar_pub = PublicKey::parse(&self.public_key)?;
        if self.public_key != familiar_pub.text() {
            return Err("familiar grant public_key must be canonical".into());
        }
        if self.signature.len() > 128 {
            return Err("familiar grant signature is invalid".into());
        }
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&self.signature)
            .map_err(|_| "familiar grant signature is not valid base64url".to_string())?;
        if sig.len() != 64 {
            return Err("familiar grant signature is invalid".into());
        }
        let payload = self.canonical_payload();
        if !root_pub.verify(FAMILIAR_GRANT_DOMAIN, payload.as_bytes(), &sig) {
            return Err("familiar grant signature is invalid".into());
        }
        Ok(familiar_pub)
    }
}

fn derive_v2_key(passphrase: &[u8], salt: &[u8; 16]) -> ZeroizingArray<32> {
    let mut key = ZeroizingArray([0u8; 32]);
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PBKDF2_ITERS).unwrap(),
        salt,
        passphrase,
        &mut key.0,
    );
    key
}

pub fn encrypt_pem(pem: &[u8], passphrase: &str) -> String {
    use rand_core::RngCore;
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    rand_core::OsRng.fill_bytes(&mut salt);
    rand_core::OsRng.fill_bytes(&mut nonce_bytes);
    let key_bytes = derive_v2_key(passphrase.as_bytes(), &salt);
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key_bytes.0).expect("32-byte key"));
    let mut in_out = ZeroizingVec(pem.to_vec());
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(&salt),
        &mut in_out.0,
    )
    .expect("AES-256-GCM seal");
    let mut blob = Vec::with_capacity(16 + 12 + in_out.0.len());
    blob.extend_from_slice(&salt);
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&in_out.0);
    format!(
        "{ENC_PREFIX_V2}{}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    )
}

pub fn decrypt_pem(text: &str, passphrase: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.starts_with(ENC_PREFIX) {
        return Err(
            "legacy v1 encrypted key format is no longer supported; re-encrypt with v2".into(),
        );
    }
    let b64 = trimmed
        .strip_prefix(ENC_PREFIX_V2)
        .ok_or_else(|| "not an encrypted key file".to_string())?;
    if b64.len() > MAX_ENCRYPTED_PEM_B64_LEN {
        return Err("encrypted key payload exceeds maximum size".into());
    }
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| "corrupted encrypted key encoding".to_string())?;
    if blob.len() < 16 + 12 + 16 {
        return Err("corrupted encrypted key payload".into());
    }
    let salt: [u8; 16] = blob[..16].try_into().unwrap();
    let nonce_bytes: [u8; 12] = blob[16..28].try_into().unwrap();
    let key_bytes = derive_v2_key(passphrase.as_bytes(), &salt);
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key_bytes.0).expect("32-byte key"));
    let mut buf = ZeroizingVec(blob[28..].to_vec());
    let pt = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(&salt),
            &mut buf.0,
        )
        .map_err(|_| "wrong passphrase or corrupted encrypted key file".to_string())?;
    let pt_len = pt.len();
    let mut owned = ZeroizingVec(buf.0[..pt_len].to_vec());
    let s = std::str::from_utf8(&owned.0)
        .map_err(|_| "decrypted key is not UTF-8".to_string())?
        .to_owned();
    zeroize_slice(&mut owned.0);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc8032_test_vector_1() {
        let secret: [u8; 32] =
            unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .try_into()
                .unwrap();
        let k = Keypair::from_secret(&secret);
        assert_eq!(
            k.public().0.to_vec(),
            unhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
        );
        let sig = k.sign(b"", b"");
        assert_eq!(
            sig.to_vec(),
            unhex("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b")
        );
        assert!(k.public().verify(b"", b"", &sig));
    }

    #[test]
    fn domain_separates_signatures() {
        let k = generate();
        let sig = k.sign(REQUEST_DOMAIN, b"payload");
        assert!(k.public().verify(REQUEST_DOMAIN, b"payload", &sig));
        assert!(!k.public().verify(REPLY_DOMAIN, b"payload", &sig));
    }

    #[test]
    fn flipped_bit_fails() {
        let k = generate();
        let mut sig = k.sign(REQUEST_DOMAIN, b"payload");
        assert!(!k.public().verify(REQUEST_DOMAIN, b"paylaod", &sig));
        sig[10] ^= 1;
        assert!(!k.public().verify(REQUEST_DOMAIN, b"payload", &sig));
        assert!(!k.public().verify(REQUEST_DOMAIN, b"payload", &sig[..63]));
    }

    #[test]
    fn text_round_trips_and_id_is_sha256() {
        let k = generate();
        let text = k.public().text();
        assert!(text.starts_with("ed25519:"));
        assert_eq!(k.public().to_string(), text);
        let back = PublicKey::parse(&text).unwrap();
        assert_eq!(back, k.public());
        assert_eq!(back.id(), sha256_hex(&back.0));
        assert_eq!(back.id().len(), 64);
        assert_eq!(grouped("abcdef0123"), "abcd ef01 23");
    }

    #[test]
    fn parse_rejects_bad_prefix_and_length() {
        assert!(PublicKey::parse("ssh-ed25519:AAAA").is_err());
        assert!(PublicKey::parse("ed25519:AAAA").is_err());
        assert!(PublicKey::parse("ed25519:!!!").is_err());
    }

    #[test]
    fn pkcs8_pem_and_encryption_round_trip() {
        let k = generate();
        let pem = k.to_pkcs8_pem().unwrap();
        let back = Keypair::from_pkcs8_pem(&pem).unwrap();
        assert_eq!(back.public(), k.public());

        let enc = encrypt_pem(pem.as_bytes(), "correct horse battery staple");
        assert!(enc.starts_with(ENC_PREFIX_V2));
        assert!(decrypt_pem(&enc, "wrong").is_err());
        let dec = decrypt_pem(&enc, "correct horse battery staple").unwrap();
        assert_eq!(dec, pem);
        assert_eq!(Keypair::from_pkcs8_pem(&dec).unwrap().public(), k.public());
    }

    #[test]
    fn familiar_grant_sign_and_verify() {
        let root = generate();
        let fam = generate();
        let grant = FamiliarGrant::sign(
            &root,
            "agent-alpha".into(),
            &fam.public(),
            vec!["total-receipt".into()],
            vec!["deploy".into()],
            1_000,
            Some(2_000),
        );
        assert_eq!(grant.version, 1);
        assert_eq!(grant.root_key_id, root.public().id());
        let verified = grant.verify(&root.public(), 2_000).unwrap();
        assert_eq!(verified, fam.public());

        let no_exp = FamiliarGrant::sign(
            &root,
            "agent-beta".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            None,
        );
        assert_eq!(no_exp.verify(&root.public(), i64::MAX).unwrap(), fam.public());
    }

    #[test]
    fn familiar_grant_rejects_tampered_fields() {
        let root = generate();
        let fam = generate();
        let grant = FamiliarGrant::sign(
            &root,
            "agent-alpha".into(),
            &fam.public(),
            vec!["r1".into()],
            vec![],
            1_000,
            Some(5_000),
        );

        let mut bad_name = grant.clone();
        bad_name.name = "agent-evil".into();
        assert!(bad_name.verify(&root.public(), 1_500).is_err());

        let mut bad_ritual = grant.clone();
        bad_ritual.rituals.push("r2".into());
        assert!(bad_ritual.verify(&root.public(), 1_500).is_err());

        let mut bad_ver = grant;
        bad_ver.version = 2;
        assert!(bad_ver.verify(&root.public(), 1_500).is_err());
    }

    #[test]
    fn familiar_grant_rejects_wrong_root_and_expiry() {
        let root = generate();
        let other_root = generate();
        let fam = generate();
        let grant = FamiliarGrant::sign(
            &root,
            "agent-alpha".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            Some(2_000),
        );

        assert!(grant.verify(&other_root.public(), 1_500).is_err());
        let err = grant.verify(&root.public(), 2_001).unwrap_err();
        assert!(err.contains("expired"), "{err}");
    }

    #[test]
    fn whet_r10_decrypt_pem_rejects_short_v2_payload_at_43_bytes() {
        // Kills foil-summonr-52d616e8 (16 + 12 + 16 = 44 minimum vs 16 + 2 + 16 = 34).
        let short_43 = vec![0u8; 43];
        let enc = format!(
            "{ENC_PREFIX_V2}{}",
            base64::engine::general_purpose::STANDARD.encode(&short_43)
        );
        let err = decrypt_pem(&enc, "pass").unwrap_err();
        assert_eq!(err, "corrupted encrypted key payload");

        // Round-trip sanity for encrypt_pem / decrypt_pem.
        let ct = encrypt_pem(b"-----BEGIN KEY-----\nabc\n-----END KEY-----\n", "secret");
        assert!(ct.starts_with(ENC_PREFIX_V2));
        let pt = decrypt_pem(&ct, "secret").unwrap();
        assert!(pt.contains("BEGIN KEY"));
    }

    #[test]
    fn bb_r18_0002_decrypt_pem_rejects_v1_and_oversized_blobs() {
        let v1_blob = format!(
            "{ENC_PREFIX}{}",
            base64::engine::general_purpose::STANDARD.encode(vec![0u8; 64])
        );
        let err = decrypt_pem(&v1_blob, "pass").unwrap_err();
        assert!(err.contains("v1"), "{err}");

        let huge_v2 = format!("{ENC_PREFIX_V2}{}", "A".repeat(MAX_ENCRYPTED_PEM_B64_LEN + 1));
        let err = decrypt_pem(&huge_v2, "pass").unwrap_err();
        assert!(err.contains("maximum size"), "{err}");
    }

    #[test]
    fn bb_r18_0002_familiar_grant_and_pubkey_and_grouped_hardening() {
        let root = generate();
        let fam = generate();

        // Bad names: empty, control chars, whitespace, ':', '*'.
        for bad_name in ["", "bad\nname", "bad\0name", "has space", "a:b", "wild*"] {
            let g = FamiliarGrant::sign(
                &root,
                bad_name.into(),
                &fam.public(),
                vec![],
                vec![],
                1_000,
                Some(2_000),
            );
            assert!(g.verify(&root.public(), 1_500).is_err(), "{bad_name:?}");
        }

        // Negative timestamp (i64::MIN / -1) must be rejected.
        let neg = FamiliarGrant::sign(
            &root,
            "agent-neg".into(),
            &fam.public(),
            vec![],
            vec![],
            i64::MIN,
            None,
        );
        assert!(neg.verify(&root.public(), 1_500).is_err());

        // Whitespace-padded public_key must be rejected even if signed that way.
        let mut padded = FamiliarGrant::sign(
            &root,
            "agent-pad".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            None,
        );
        padded.public_key = format!(" {} ", fam.public().text());
        let sig = root.sign(FAMILIAR_GRANT_DOMAIN, padded.canonical_payload().as_bytes());
        padded.signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig);
        assert!(padded.verify(&root.public(), 1_500).is_err());

        // Weak / low-order Ed25519 point (all zeros is order-4/low-order or identity;
        // [1, 0, ..., 0] is the identity point in compressed Edwards Y).
        let identity = [
            1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0,
        ];
        let weak_text = format!(
            "ed25519:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(identity)
        );
        assert!(PublicKey::parse(&weak_text).is_err());

        // grouped() must not split multi-byte UTF-8 characters.
        assert_eq!(grouped("αβγδε"), "αβγδ ε");
    }

    #[test]
    fn whet_r29_familiar_grant_and_decrypt_pem_exact_boundaries() {
        let root = generate();
        let fam = generate();

        // Kills foil-summonr-3795b0c4 (`issued_at_ms > now_ms.saturating_add(120_000)` -> `>=`):
        // Exact +120_000 ms clock skew is accepted; +120_001 ms is rejected.
        let at_skew = FamiliarGrant::sign(
            &root,
            "agent-skew".into(),
            &fam.public(),
            vec![],
            vec![],
            121_000,
            None,
        );
        assert!(at_skew.verify(&root.public(), 1_000).is_ok());
        let past_skew = FamiliarGrant::sign(
            &root,
            "agent-skew".into(),
            &fam.public(),
            vec![],
            vec![],
            121_001,
            None,
        );
        assert!(past_skew.verify(&root.public(), 1_000).is_err());

        // Kills foil-summonr-888a7025 (`exp < self.issued_at_ms` -> `<=`):
        // Exact exp == issued_at_ms == now_ms is accepted; exp < issued_at_ms is rejected.
        let at_eq_exp = FamiliarGrant::sign(
            &root,
            "agent-eq-exp".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            Some(1_000),
        );
        assert!(at_eq_exp.verify(&root.public(), 1_000).is_ok());
        let before_issued = FamiliarGrant::sign(
            &root,
            "agent-before".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            Some(999),
        );
        assert!(before_issued.verify(&root.public(), 999).is_err());

        // Kills foil-summonr-4bc9680d (`blob.len() < 16 + 12 + 16` -> `<=`):
        // Empty plaintext encrypts to exact 44-byte blob (16 salt + 12 nonce + 0 ct + 16 tag)
        // and must decrypt back to "".
        let empty_ct = encrypt_pem(b"", "secret");
        let empty_pt = decrypt_pem(&empty_ct, "secret").expect("exact 44-byte v2 blob must decrypt");
        assert_eq!(empty_pt, "");
    }

    #[test]
    fn whet_r32_familiar_grant_name_exact_128_byte_boundary() {
        // Kills foil-summonr-e750de29 (`name.len() <= 128` -> `name.len() < 128`).
        let root = generate();
        let fam = generate();

        let exact_128 = FamiliarGrant::sign(
            &root,
            "a".repeat(128),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            None,
        );
        assert_eq!(exact_128.verify(&root.public(), 1_000).unwrap(), fam.public());

        let over_128 = FamiliarGrant::sign(
            &root,
            "a".repeat(129),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            None,
        );
        assert_eq!(
            over_128.verify(&root.public(), 1_000).unwrap_err(),
            "familiar grant name is invalid"
        );
    }

    #[test]
    fn whet_r32_familiar_grant_zero_issued_at_boundary() {
        // Kills foil-summonr-1653498f (`self.issued_at_ms < 0` -> `<= 0`).
        let root = generate();
        let fam = generate();

        let at_zero = FamiliarGrant::sign(
            &root,
            "agent-epoch".into(),
            &fam.public(),
            vec![],
            vec![],
            0,
            None,
        );
        assert_eq!(at_zero.verify(&root.public(), 0).unwrap(), fam.public());

        let neg_one = FamiliarGrant::sign(
            &root,
            "agent-neg".into(),
            &fam.public(),
            vec![],
            vec![],
            -1,
            None,
        );
        assert_eq!(
            neg_one.verify(&root.public(), 0).unwrap_err(),
            "familiar grant issued_at_ms must be non-negative"
        );
    }

    #[test]
    fn whet_r32_familiar_grant_zero_expires_at_boundary() {
        // Kills foil-summonr-d717b64b (`exp < 0 || exp < self.issued_at_ms` -> `exp <= 0 || ...`).
        let root = generate();
        let fam = generate();

        let at_zero = FamiliarGrant::sign(
            &root,
            "agent-exp-zero".into(),
            &fam.public(),
            vec![],
            vec![],
            0,
            Some(0),
        );
        assert_eq!(at_zero.verify(&root.public(), 0).unwrap(), fam.public());

        let neg_exp = FamiliarGrant::sign(
            &root,
            "agent-exp-neg".into(),
            &fam.public(),
            vec![],
            vec![],
            0,
            Some(-1),
        );
        assert_eq!(
            neg_exp.verify(&root.public(), 0).unwrap_err(),
            "familiar grant expires_at_ms precedes issued_at_ms"
        );
    }

    #[test]
    fn whet_r32_familiar_grant_signature_len_128_boundary() {
        // Kills foil-summonr-2422e2d9 (`self.signature.len() > 128` -> `>= 128`).
        let root = generate();
        let fam = generate();

        let mut at_128 = FamiliarGrant::sign(
            &root,
            "agent-sig-128".into(),
            &fam.public(),
            vec![],
            vec![],
            1_000,
            None,
        );
        at_128.signature = "!".repeat(128);
        assert_eq!(
            at_128.verify(&root.public(), 1_000).unwrap_err(),
            "familiar grant signature is not valid base64url"
        );

        let mut at_129 = at_128;
        at_129.signature = "!".repeat(129);
        assert_eq!(
            at_129.verify(&root.public(), 1_000).unwrap_err(),
            "familiar grant signature is invalid"
        );
    }

    #[test]
    fn whet_r35_decrypt_pem_max_b64_len_boundary() {
        // Kills foil-summonr-8e0ba8bd (`b64.len() > MAX_ENCRYPTED_PEM_B64_LEN` -> `>=`).
        let at_limit = format!("{ENC_PREFIX_V2}{}", "!".repeat(MAX_ENCRYPTED_PEM_B64_LEN));
        assert_eq!(
            decrypt_pem(&at_limit, "passphrase").unwrap_err(),
            "corrupted encrypted key encoding"
        );

        let over_limit = format!(
            "{ENC_PREFIX_V2}{}",
            "!".repeat(MAX_ENCRYPTED_PEM_B64_LEN + 1)
        );
        assert_eq!(
            decrypt_pem(&over_limit, "passphrase").unwrap_err(),
            "encrypted key payload exceeds maximum size"
        );
    }

    #[test]
    fn verifies_signatures_pem_and_grants_from_current_release() {
        // Golden vectors captured from Summonr v0.6.0 (ed25519-dalek 2.1.1 / curve25519-dalek 4.1.3).
        let root_secret = [0x11u8; 32];
        let root = Keypair::from_secret(&root_secret);
        let root_pub_text = "ed25519:0EqyMnQrtKs6E2i9RhXk5tAiSrcaAWuvhSCjMsl3hzc";
        let fam_pub_text = "ed25519:oJql9HpnWYAv-VX43C0qFKXJnSO-l_hkEn_5ODRVpPA";
        let root_pem_v2 = "-----BEGIN PRIVATE KEY-----\nMFECAQEwBQYDK2VwBCIEIBERERERERERERERERERERERERERERERERERERERERER\ngSEA0EqyMnQrtKs6E2i9RhXk5tAiSrcaAWuvhSCjMsl3hzc=\n-----END PRIVATE KEY-----\n";
        let req_sig_v2 = unhex("9cfe15e1400cc5cc529ddde8fb0feb7f192b0426f1b8779227e835d590893fe4495e15c18cb389d187ad06241806b11888bf324c9e2eaa243a07fd8d3d1a5a0a");
        let rep_sig_v2 = unhex("470d71e55559bb7c7bda18b9be91dc7c2f809640d4c8849a881ecdb9b5db42112db41126ba04b74961fc7df62535ade7ba6ea376b649ccd742f0ee367fbb1a09");
        let grant_json_v2 = r#"{"version":1,"name":"agent-compat","public_key":"ed25519:oJql9HpnWYAv-VX43C0qFKXJnSO-l_hkEn_5ODRVpPA","rituals":["total-receipt"],"pacts":["deploy"],"issued_at_ms":1700000000000,"expires_at_ms":1800000000000,"root_key_id":"10ba682c8ad13513971e8b56881aab8bd702bb807796eca81932c735a94d6e6d","signature":"1r7iTiygKn6CvsVk4NQSJqehIQNY8z_f2NixL-tWIR5kvLMKA6w95KuaR2UP3nQMon12mTG1Gf0VurX26LR5Cg"}"#;

        // Public key encoding and PEM decoding match v0.6.0.
        assert_eq!(root.public().text(), root_pub_text);
        let decoded = Keypair::from_pkcs8_pem(root_pem_v2).expect("v0.6.0 PKCS#8 PEM must decode");
        assert_eq!(decoded.public(), root.public());

        // Signatures produced by v0.6.0 verify strictly and match deterministic re-signing.
        let req_payload = b"{\"method\":\"rituals\",\"params\":{}}";
        let rep_payload = b"{\"ok\":true}";
        let parsed_root = PublicKey::parse(root_pub_text).unwrap();
        assert!(parsed_root.verify(REQUEST_DOMAIN, req_payload, &req_sig_v2));
        assert!(parsed_root.verify(REPLY_DOMAIN, rep_payload, &rep_sig_v2));
        assert_eq!(root.sign(REQUEST_DOMAIN, req_payload).as_slice(), req_sig_v2.as_slice());
        assert_eq!(root.sign(REPLY_DOMAIN, rep_payload).as_slice(), rep_sig_v2.as_slice());

        // FamiliarGrant signed by v0.6.0 verifies identically.
        let grant: FamiliarGrant = serde_json::from_str(grant_json_v2).unwrap();
        let verified_fam = grant.verify(&parsed_root, 1_750_000_000_000).unwrap();
        assert_eq!(verified_fam.text(), fam_pub_text);
    }
}
