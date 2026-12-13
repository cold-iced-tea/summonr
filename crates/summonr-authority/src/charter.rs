//! Signed org-tree charters: Ed25519 certificates linking each principal
//! (summoner or familiar) to its parent and bounded scope.
//!
//! Pure code with no I/O.

use crate::keys::{Keypair, PublicKey};
use crate::scope::Scope;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use summonr_proto::util::{canonical_json, sha256_hex};

/// Domain separator prefixed to canonical charter payloads before signing.
pub const CHARTER_DOMAIN: &[u8] = b"summonr-charter-v1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Summoner,
    Familiar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Custody {
    Device,
    Token,
    Hosted,
}

/// Maximum length in bytes of a charter principal or parent name.
const MAX_CHARTER_NAME_LEN: usize = 128;

/// Exact base64url (unpadded) length of a 64-byte Ed25519 signature.
const CANONICAL_SIG_B64_LEN: usize = 86;

fn valid_charter_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_CHARTER_NAME_LEN
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charter {
    pub v: u32,
    /// Root key id.
    pub org: String,
    pub name: String,
    pub kind: Kind,
    /// Principal public key (`ed25519:...`).
    pub key: String,
    pub custody: Custody,
    /// Parent principal name or `"root"`.
    pub parent: String,
    /// Hex SHA-256 of parent's charter, or `None` when `parent == "root"`.
    pub parent_charter: Option<String>,
    pub scope: Scope,
    pub issued: i64,
    pub expires: Option<i64>,
    pub seq: u64,
    /// Signer key id.
    pub signer: String,
    /// Base64url Ed25519 signature over `CHARTER_DOMAIN || canonical_payload()`.
    pub sig: String,
}

impl Charter {
    /// Canonical JSON bytes of every field except `sig`, with object keys
    /// sorted at every depth.
    pub fn canonical_payload(&self) -> Vec<u8> {
        let mut val = serde_json::to_value(self).expect("Charter is serializable");
        if let Value::Object(ref mut map) = val {
            map.remove("sig");
        }
        canonical_json(&val).into_bytes()
    }

    /// Validate charter schema version, sequence, temporal bounds, parent-chain
    /// invariants, label safety, and canonical principal public key.
    pub fn validate(&self) -> Result<(), String> {
        if self.v != 1 {
            return Err(format!("unsupported charter version: {}", self.v));
        }
        if self.seq == 0 {
            return Err("charter seq must be at least 1".into());
        }
        if self.issued < 0 {
            return Err("charter issued timestamp must be non-negative".into());
        }
        if let Some(exp) = self.expires {
            if exp <= self.issued {
                return Err("charter expires must be strictly greater than issued".into());
            }
        }
        if !valid_sha256_hex(&self.org) {
            return Err("charter org must be a 64-character lowercase hex key id".into());
        }
        if !valid_charter_label(&self.name) {
            return Err("charter name is invalid".into());
        }
        if !valid_charter_label(&self.parent) {
            return Err("charter parent is invalid".into());
        }
        if self.parent == "root" {
            if self.parent_charter.is_some() {
                return Err("root-parented charter must have parent_charter = null".into());
            }
        } else {
            match self.parent_charter.as_deref() {
                Some(h) if valid_sha256_hex(h) => {}
                _ => {
                    return Err(
                        "non-root charter must have a 64-character lowercase hex parent_charter"
                            .into(),
                    );
                }
            }
        }
        let pk = PublicKey::parse(&self.key)
            .map_err(|e| format!("charter key is invalid: {e}"))?;
        if self.key != pk.text() {
            return Err("charter key must be canonical".into());
        }
        Ok(())
    }

    /// Decode and validate the canonical 64-byte base64url Ed25519 signature.
    fn decode_signature(&self) -> Result<[u8; 64], String> {
        if self.sig.len() != CANONICAL_SIG_B64_LEN {
            return Err("charter signature must be a canonical 64-byte base64url string".into());
        }
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&self.sig)
            .map_err(|_| "charter signature is not valid base64url".to_string())?;
        let raw: [u8; 64] = decoded
            .try_into()
            .map_err(|_| "charter signature must be exactly 64 bytes".to_string())?;
        if base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw) != self.sig {
            return Err("charter signature is not canonical base64url".into());
        }
        Ok(raw)
    }

    /// Validate `unsigned` and fill `signer` and `sig` using `signer`'s Ed25519 key.
    pub fn try_sign(signer: &Keypair, mut unsigned: Charter) -> Result<Charter, String> {
        unsigned.validate()?;
        unsigned.signer = signer.public().id();
        let payload = unsigned.canonical_payload();
        let sig_bytes = signer.sign(CHARTER_DOMAIN, &payload);
        unsigned.sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
        Ok(unsigned)
    }

    /// Fill `signer` and `sig` using `signer`'s Ed25519 key.
    ///
    /// Panics if `unsigned` violates [`Charter::validate`]. Prefer [`Charter::try_sign`]
    /// when signing untrusted or user-supplied charters.
    pub fn sign(signer: &Keypair, unsigned: Charter) -> Charter {
        Self::try_sign(signer, unsigned).expect("Charter::sign requires a valid charter")
    }

    /// Verify charter invariants, signer key id, canonical 64-byte signature
    /// encoding, and Ed25519 signature against `signer`.
    pub fn verify_signature(&self, signer: &PublicKey) -> Result<(), String> {
        self.validate()?;
        if self.signer != signer.id() {
            return Err("charter signer does not match key".into());
        }
        let sig = self.decode_signature()?;
        let payload = self.canonical_payload();
        if !signer.verify(CHARTER_DOMAIN, &payload, &sig) {
            return Err("charter signature is invalid".into());
        }
        Ok(())
    }

    /// Verify signature and invariants, plus check that the charter is not
    /// expired at `now_ms`.
    pub fn verify_signature_at(&self, signer: &PublicKey, now_ms: i64) -> Result<(), String> {
        self.verify_signature(signer)?;
        if let Some(exp) = self.expires {
            if now_ms >= exp {
                return Err("charter has expired".into());
            }
        }
        Ok(())
    }

    /// Lowercase hex SHA-256 of canonical payload and decoded canonical
    /// 64-byte signature bytes.
    pub fn hash(&self) -> String {
        let mut buf = self.canonical_payload();
        buf.push(b'\0');
        if let Ok(sig_bytes) = self.decode_signature() {
            buf.extend_from_slice(&sig_bytes);
        } else {
            buf.extend_from_slice(self.sig.as_bytes());
        }
        sha256_hex(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys;
    use crate::scope::template;

    fn sample_unsigned(root: &Keypair, principal: &Keypair) -> Charter {
        Charter {
            v: 1,
            org: root.public().id(),
            name: "kash".into(),
            kind: Kind::Summoner,
            key: principal.public().text(),
            custody: Custody::Device,
            parent: "root".into(),
            parent_charter: None,
            scope: template("admin").unwrap(),
            issued: 1_765_000_000_000,
            expires: None,
            seq: 1,
            signer: String::new(),
            sig: String::new(),
        }
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let root = keys::generate();
        let kash = keys::generate();
        let signed = Charter::sign(&root, sample_unsigned(&root, &kash));
        assert_eq!(signed.signer, root.public().id());
        assert!(!signed.sig.is_empty());
        assert!(signed.verify_signature(&root.public()).is_ok());
    }

    #[test]
    fn any_field_change_breaks_signature() {
        let root = keys::generate();
        let kash = keys::generate();
        let signed = Charter::sign(&root, sample_unsigned(&root, &kash));

        let mut c_scope = signed.clone();
        c_scope.scope.rituals.push("extra".into());
        assert!(c_scope.verify_signature(&root.public()).is_err());

        let mut c_seq = signed.clone();
        c_seq.seq = 2;
        assert!(c_seq.verify_signature(&root.public()).is_err());

        let mut c_parent = signed.clone();
        c_parent.parent = "other".into();
        assert!(c_parent.verify_signature(&root.public()).is_err());

        let mut c_custody = signed.clone();
        c_custody.custody = Custody::Token;
        assert!(c_custody.verify_signature(&root.public()).is_err());
    }

    #[test]
    fn wrong_key_fails() {
        let root = keys::generate();
        let other = keys::generate();
        let kash = keys::generate();
        let signed = Charter::sign(&root, sample_unsigned(&root, &kash));
        assert!(signed.verify_signature(&other.public()).is_err());
    }

    #[test]
    fn hash_is_stable_across_serde_round_trip() {
        let root = keys::generate();
        let kash = keys::generate();
        let signed = Charter::sign(&root, sample_unsigned(&root, &kash));
        let h1 = signed.hash();
        let json = serde_json::to_string(&signed).unwrap();
        let decoded: Charter = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, signed);
        assert_eq!(decoded.hash(), h1);
    }

    fn raw_sign_bypass(signer: &Keypair, mut c: Charter) -> Charter {
        c.signer = signer.public().id();
        let payload = c.canonical_payload();
        let sig_bytes = signer.sign(CHARTER_DOMAIN, &payload);
        c.sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
        c
    }

    #[test]
    fn deserialize_rejects_unknown_fields() {
        let root = keys::generate();
        let kash = keys::generate();
        let signed = Charter::sign(&root, sample_unsigned(&root, &kash));
        let mut val = serde_json::to_value(&signed).unwrap();
        val.as_object_mut()
            .unwrap()
            .insert("smuggled".into(), serde_json::json!(true));
        let err = serde_json::from_value::<Charter>(val).unwrap_err();
        assert!(
            err.to_string().contains("unknown field"),
            "expected unknown field error, got: {err}"
        );
    }

    #[test]
    fn try_sign_and_verify_reject_invalid_invariants() {
        let root = keys::generate();
        let kash = keys::generate();
        let base = sample_unsigned(&root, &kash);

        let mut bad_v = base.clone();
        bad_v.v = 99;
        assert!(Charter::try_sign(&root, bad_v.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_v)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_seq = base.clone();
        bad_seq.seq = 0;
        assert!(Charter::try_sign(&root, bad_seq.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_seq)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_issued = base.clone();
        bad_issued.issued = -5;
        assert!(Charter::try_sign(&root, bad_issued.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_issued)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_exp = base.clone();
        bad_exp.expires = Some(bad_exp.issued);
        assert!(Charter::try_sign(&root, bad_exp.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_exp)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_name = base.clone();
        bad_name.name = "kash\nadmin".into();
        assert!(Charter::try_sign(&root, bad_name.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_name)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_org = base.clone();
        bad_org.org = "not-hex".into();
        assert!(Charter::try_sign(&root, bad_org.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_org)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_root_parent = base.clone();
        bad_root_parent.parent_charter = Some("a".repeat(64));
        assert!(Charter::try_sign(&root, bad_root_parent.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_root_parent)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_child_parent = base.clone();
        bad_child_parent.parent = "maria".into();
        bad_child_parent.parent_charter = None;
        assert!(Charter::try_sign(&root, bad_child_parent.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_child_parent)
            .verify_signature(&root.public())
            .is_err());

        let mut bad_key = base.clone();
        bad_key.key = "not-a-valid-key".into();
        assert!(Charter::try_sign(&root, bad_key.clone()).is_err());
        assert!(raw_sign_bypass(&root, bad_key)
            .verify_signature(&root.public())
            .is_err());

        let mut non_canon_key = base.clone();
        non_canon_key.key = format!(" {} ", kash.public().text());
        assert!(Charter::try_sign(&root, non_canon_key.clone()).is_err());
        assert!(raw_sign_bypass(&root, non_canon_key)
            .verify_signature(&root.public())
            .is_err());
    }

    #[test]
    fn verify_signature_at_enforces_expiry_and_canonical_64_byte_sig() {
        let root = keys::generate();
        let kash = keys::generate();
        let mut c = sample_unsigned(&root, &kash);
        c.expires = Some(c.issued + 1000);
        let signed = Charter::sign(&root, c);

        assert!(signed
            .verify_signature_at(&root.public(), signed.issued + 999)
            .is_ok());
        assert!(signed
            .verify_signature_at(&root.public(), signed.issued + 1000)
            .is_err());

        let mut padded_sig = signed.clone();
        padded_sig.sig.push_str("==");
        assert!(padded_sig.verify_signature(&root.public()).is_err());

        let mut short_sig = signed.clone();
        short_sig.sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0u8; 32]);
        assert!(short_sig.verify_signature(&root.public()).is_err());

        // hash() hashes canonical 64-byte decoded signature bytes, not raw ASCII base64 text.
        let raw_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&signed.sig)
            .unwrap();
        let mut expected_buf = signed.canonical_payload();
        expected_buf.push(b'\0');
        expected_buf.extend_from_slice(&raw_bytes);
        assert_eq!(signed.hash(), sha256_hex(&expected_buf));
    }
}
