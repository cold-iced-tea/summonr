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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Fill `signer` and `sig` using `signer`'s Ed25519 key.
    pub fn sign(signer: &Keypair, mut unsigned: Charter) -> Charter {
        unsigned.signer = signer.public().id();
        let payload = unsigned.canonical_payload();
        let sig_bytes = signer.sign(CHARTER_DOMAIN, &payload);
        unsigned.sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
        unsigned
    }

    /// Verify version, signer key id, and Ed25519 signature against `signer`.
    pub fn verify_signature(&self, signer: &PublicKey) -> Result<(), String> {
        if self.v != 1 {
            return Err(format!("unsupported charter version: {}", self.v));
        }
        if self.signer != signer.id() {
            return Err("charter signer does not match key".into());
        }
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&self.sig)
            .map_err(|_| "charter signature is not valid base64url".to_string())?;
        let payload = self.canonical_payload();
        if !signer.verify(CHARTER_DOMAIN, &payload, &sig) {
            return Err("charter signature is invalid".into());
        }
        Ok(())
    }

    /// Lowercase hex SHA-256 of canonical payload and signature.
    pub fn hash(&self) -> String {
        let mut buf = self.canonical_payload();
        buf.push(b'\0');
        buf.extend_from_slice(self.sig.as_bytes());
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
}
