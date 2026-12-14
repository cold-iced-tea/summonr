//! Biba endorsement gate for held petitions: an approval of a held petition is
//! a genuine `OwnerPolicy` endorsement pinned to the petition's approval digest.
//!
//! A leaf module: it depends only on `summonr_authority::biba` and
//! `summonr_proto`, never on the rest of this crate.

use serde_json::{json, Value};
use summonr_authority::biba;
use summonr_proto::util::sha256_hex;

/// Verifiers a held-petition dispatch accepts an endorsement from.
pub const HELD_DISPATCH_VERIFIERS: &[&str] = &[biba::OWNER_APPROVAL_VERIFIER];

/// Digest an approval of a held petition endorses: the petition, its operation,
/// and the exact arguments that will be dispatched (the sealed copy when sealed).
pub fn petition_approval_digest(
    petition_id: &str,
    operation: &str,
    dispatch_args: &Value,
) -> String {
    sha256_hex(
        json!([petition_id, operation, dispatch_args])
            .to_string()
            .as_bytes(),
    )
}

/// Check dispatch arguments of `integrity` against an approved held petition.
///
/// A permit is a genuine `OwnerPolicy` endorsement pinned to `approval_digest`
/// (see [`petition_approval_digest`]): the owner's own permit, or the pact the
/// owner allowed when the caller decides alone. Arguments already at
/// `OwnerPolicy` or above need no endorsement. A quarantined or otherwise
/// unendorsable envelope fails closed with `E_INTEGRITY_VIOLATION`.
pub fn check_held_dispatch_integrity<T>(
    mut envelope: biba::IntegrityEnvelope<T>,
    approval_digest: &str,
) -> Result<(), biba::BibaError> {
    if envelope.endorsement.is_none() && envelope.integrity < biba::IntegrityLevel::OwnerPolicy {
        envelope.endorsement = Some(biba::EndorsementProof::owner_approval(
            approval_digest,
            envelope.integrity,
        )?);
    }
    envelope.check_flow_verified(
        biba::IntegritySink::ToolDispatchArgs,
        HELD_DISPATCH_VERIFIERS,
    )
}
