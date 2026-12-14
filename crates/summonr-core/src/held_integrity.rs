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
/// `OwnerPolicy` or above need no endorsement. Any endorsement the envelope
/// carries, whether supplied by the caller or minted here, must name
/// [`biba::OWNER_APPROVAL_VERIFIER`] and be pinned to exactly `approval_digest`:
/// an approval of one petition never clears another. A quarantined or otherwise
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
    if let Some(proof) = &envelope.endorsement {
        let pin_failure = if proof.verifier_id != biba::OWNER_APPROVAL_VERIFIER {
            Some(format!(
                "held-petition endorsement verifier `{}` is not the owner approval verifier",
                proof.verifier_id
            ))
        } else if proof.evidence_hash != approval_digest {
            Some(
                "held-petition endorsement is not pinned to this petition's approval digest"
                    .to_string(),
            )
        } else {
            None
        };
        if let Some(reason) = pin_failure {
            let sink = biba::IntegritySink::ToolDispatchArgs;
            return Err(biba::BibaError::IntegrityViolation {
                sink: Some(sink),
                required: Some(sink.min_integrity()),
                actual: envelope.integrity,
                reason,
            });
        }
    }
    envelope.check_flow_verified(
        biba::IntegritySink::ToolDispatchArgs,
        HELD_DISPATCH_VERIFIERS,
    )
}
