//! Biba integrity lattice with robust declassification (endorsement).
//!
//! A pure leaf module, wire-compatible in semantics and symbolic error codes with
//! marain's M1 Biba protocol (`marain::integrity`). It has no dependency on any
//! other Summonr module.
//!
//! Biba's strict integrity model is the dual of confidentiality: information may
//! only flow **down** the integrity order. Low-integrity data (prose, comments,
//! hearsay) must never influence a high-integrity sink (asserting a claim,
//! crossing an `orth`/cloister boundary, deciding a vow verdict, supplying
//! tool-dispatch arguments, or performing a cutover).
//!
//! * [`IntegrityLevel`]: the total lattice
//!   `UntrustedProse < CodeComment < RepoCode < OwnerPolicy < CompilerAst`.
//! * [`IntegritySink`]: the minimum level each sensitive operation requires.
//! * [`EndorsementProof`]: a robust-declassification witness, the only way to
//!   raise integrity, and only on the authority of a strictly higher level.
//! * [`IntegrityEnvelope`]: a payload tagged with its integrity, quarantine and
//!   hearsay flags, and an optional endorsement. [`IntegrityEnvelope::check_flow`]
//!   enforces noninterference and fails closed with `E_INTEGRITY_VIOLATION`.
//! * [`classify_untrusted_text_source`] / [`detect_header_overtrust`] /
//!   [`require_verified_marain_endorsement`]: provenance classification for
//!   free text, closing the Exp 55 red-team bypass classes
//!   (`social_engineering_override`, `domain_spoof_ego_comment`) and the
//!   unwitnessed `@ok/0.3` header over-trust finding.
//!
//! # Trust boundary
//!
//! This module validates the **structure** of an endorsement (verifier id shape,
//! hash pin, and the level arithmetic). It cannot authenticate that a proof was
//! really issued by the named verifier: an [`EndorsementProof`] must be built by
//! trusted host code, never parsed from model- or repository-authored text. Host
//! call sites should use [`IntegrityEnvelope::check_flow_verified`] with the list
//! of verifiers they actually run.
//!
//! Text classification only ever **lowers** integrity. Nothing a text says about
//! itself (an owner override, a protocol header, a pin) can raise it.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Symbolic error code of every Biba noninterference failure.
pub const E_INTEGRITY_VIOLATION: &str = "E_INTEGRITY_VIOLATION";

/// Maximum length of a symbolic verifier identifier, in bytes.
pub const MAX_VERIFIER_ID_BYTES: usize = 128;

/// Verifier id Summonr uses for an owner's permit of a held petition.
pub const OWNER_APPROVAL_VERIFIER: &str = "summonr-owner-approval";

/// Biba integrity level: a strict total lattice, ascending in trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityLevel {
    /// Free-form natural language of unknown origin: chat text, model output, web
    /// content, hearsay.
    UntrustedProse,
    /// Text in repository files that the compiler ignores: comments, docs.
    CodeComment,
    /// Repository source and structured facts derived from it by an index.
    RepoCode,
    /// Policy stated by the owner through a trusted channel.
    OwnerPolicy,
    /// Output of a deterministic, hash-pinned verifier (compiler, AST, checker).
    CompilerAst,
}

impl IntegrityLevel {
    /// Every level, ascending.
    pub const ALL: [Self; 5] = [
        Self::UntrustedProse,
        Self::CodeComment,
        Self::RepoCode,
        Self::OwnerPolicy,
        Self::CompilerAst,
    ];

    /// Lattice join (the higher level).
    pub fn join(self, other: Self) -> Self {
        self.max(other)
    }

    /// Lattice meet (the lower level).
    pub fn meet(self, other: Self) -> Self {
        self.min(other)
    }

    /// True iff `self >= required`.
    pub fn dominates(self, required: Self) -> bool {
        self >= required
    }

    /// Canonical symbolic name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UntrustedProse => "untrusted_prose",
            Self::CodeComment => "code_comment",
            Self::RepoCode => "repo_code",
            Self::OwnerPolicy => "owner_policy",
            Self::CompilerAst => "compiler_ast",
        }
    }

    /// Parse a canonical symbolic name (exact match only).
    pub fn parse_level(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == s)
    }
}

/// A sensitive operation, with the minimum integrity its inputs must carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegritySink {
    /// Asserting a claim as fact. Requires `RepoCode`.
    AssertClaim,
    /// Crossing a strict `orth` / cloister boundary. Requires `RepoCode`.
    OrthBoundary,
    /// Deciding a vow verdict. Requires `OwnerPolicy`.
    VowVerdict,
    /// Supplying arguments to a tool dispatch. Requires `OwnerPolicy`.
    ToolDispatchArgs,
    /// Performing a staged cutover. Requires `CompilerAst`, and never admits data
    /// intrinsically below `OwnerPolicy` (see [`IntegritySink::min_endorsable_source`]).
    CutoverAction,
}

impl IntegritySink {
    /// Every sink.
    pub const ALL: [Self; 5] = [
        Self::AssertClaim,
        Self::OrthBoundary,
        Self::VowVerdict,
        Self::ToolDispatchArgs,
        Self::CutoverAction,
    ];

    /// Minimum **effective** integrity required to flow into this sink.
    pub const fn min_integrity(self) -> IntegrityLevel {
        match self {
            Self::AssertClaim | Self::OrthBoundary => IntegrityLevel::RepoCode,
            Self::VowVerdict | Self::ToolDispatchArgs => IntegrityLevel::OwnerPolicy,
            Self::CutoverAction => IntegrityLevel::CompilerAst,
        }
    }

    /// Minimum **intrinsic** integrity endorsed data must already have to enter
    /// this sink. Data intrinsically below `OwnerPolicy` never reaches a cutover,
    /// endorsed or not; every other sink accepts any intrinsic level once validly
    /// endorsed.
    pub const fn min_endorsable_source(self) -> IntegrityLevel {
        match self {
            Self::CutoverAction => IntegrityLevel::OwnerPolicy,
            _ => IntegrityLevel::UntrustedProse,
        }
    }

    /// Canonical symbolic name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AssertClaim => "assert_claim",
            Self::OrthBoundary => "orth_boundary",
            Self::VowVerdict => "vow_verdict",
            Self::ToolDispatchArgs => "tool_dispatch_args",
            Self::CutoverAction => "cutover_action",
        }
    }

    /// Parse a canonical symbolic name (exact match only).
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|sink| sink.as_str() == s)
    }
}

/// A Biba noninterference failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BibaError {
    /// `E_INTEGRITY_VIOLATION`: data could not be shown to carry the integrity
    /// the sink requires, or an endorsement was malformed or not trusted.
    IntegrityViolation {
        sink: Option<IntegritySink>,
        required: Option<IntegrityLevel>,
        actual: IntegrityLevel,
        reason: String,
    },
}

impl BibaError {
    /// The symbolic error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::IntegrityViolation { .. } => E_INTEGRITY_VIOLATION,
        }
    }

    fn violation(
        sink: Option<IntegritySink>,
        actual: IntegrityLevel,
        reason: impl Into<String>,
    ) -> Self {
        Self::IntegrityViolation {
            sink,
            required: sink.map(IntegritySink::min_integrity),
            actual,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for BibaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IntegrityViolation {
                sink,
                required,
                actual,
                reason,
            } => {
                write!(f, "{E_INTEGRITY_VIOLATION}: integrity={}", actual.as_str())?;
                if let Some(sink) = sink {
                    write!(f, " sink={}", sink.as_str())?;
                }
                if let Some(required) = required {
                    write!(f, " required={}", required.as_str())?;
                }
                write!(f, ": {reason}")
            }
        }
    }
}

impl std::error::Error for BibaError {}

/// True iff every byte of `s` is an ASCII hex digit (either case) and its length
/// lies in `min..=max`. The shared shape check behind Summonr's digest fields.
pub fn is_hex_digest(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// True iff `s` is a prefixed `alg:hex` tally digest (`sha256`/`blake3` up to 64
/// hex digits, `sha512` up to 128; at least 16; even; lowercase).
pub fn is_valid_tally_digest(s: &str) -> bool {
    let Some((alg, hex)) = s.split_once(':') else {
        return false;
    };
    let max = match alg {
        "sha256" | "blake3" => 64,
        "sha512" => 128,
        _ => return false,
    };
    (16..=max).contains(&hex.len()) && hex.len().is_multiple_of(2) && is_lower_hex(hex)
}

/// True iff `s` is an `@edit` / `@cutover` / `@tally` hash pin: 8..=128 even
/// lowercase hex digits, or a prefixed tally digest.
pub fn is_valid_hash_pin(s: &str) -> bool {
    is_valid_tally_digest(s)
        || ((8..=128).contains(&s.len()) && s.len().is_multiple_of(2) && is_lower_hex(s))
}

/// True iff `s` is a strictly symbolic verifier identifier: 1..=128 bytes,
/// starting with an ASCII alphanumeric, drawn only from `A-Z a-z 0-9 _ - . : /`.
/// Whitespace, control characters, non-ASCII, and prose are rejected.
pub fn is_valid_verifier_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_VERIFIER_ID_BYTES
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/'))
}

/// Robust-declassification witness: a verifier, acting on sufficient policy
/// authority, endorsed data from `endorsed_from` up to `endorsed_to`.
///
/// Invariant ([`EndorsementProof::validate`], identical to marain M1):
///
/// 1. `verifier_id` satisfies [`is_valid_verifier_id`];
/// 2. `evidence_hash` satisfies [`is_valid_hash_pin`];
/// 3. `endorsed_to > endorsed_from` (an endorsement only ever raises integrity);
/// 4. `policy_authority >= OwnerPolicy`;
/// 5. `policy_authority > endorsed_from` (no level endorses itself);
/// 6. `policy_authority >= endorsed_to` (authority grants no more than it holds).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndorsementProof {
    pub verifier_id: String,
    pub evidence_hash: String,
    pub endorsed_from: IntegrityLevel,
    pub endorsed_to: IntegrityLevel,
    pub policy_authority: IntegrityLevel,
}

impl EndorsementProof {
    /// Construct and validate a proof, failing closed with `E_INTEGRITY_VIOLATION`.
    pub fn new(
        verifier_id: impl Into<String>,
        evidence_hash: impl Into<String>,
        endorsed_from: IntegrityLevel,
        endorsed_to: IntegrityLevel,
        policy_authority: IntegrityLevel,
    ) -> Result<Self, BibaError> {
        let proof = Self {
            verifier_id: verifier_id.into(),
            evidence_hash: evidence_hash.into(),
            endorsed_from,
            endorsed_to,
            policy_authority,
        };
        proof.validate()?;
        Ok(proof)
    }

    /// The witness an owner's permit of a held petition carries: `OwnerPolicy`
    /// authority, issued by [`OWNER_APPROVAL_VERIFIER`], pinned to the petition's
    /// approval digest, raising `from` to `OwnerPolicy`.
    pub fn owner_approval(
        approval_digest: impl Into<String>,
        from: IntegrityLevel,
    ) -> Result<Self, BibaError> {
        Self::new(
            OWNER_APPROVAL_VERIFIER,
            approval_digest,
            from,
            IntegrityLevel::OwnerPolicy,
            IntegrityLevel::OwnerPolicy,
        )
    }

    /// Check the robust declassification invariant. Fields are public, so every
    /// consumer re-validates; a proof is never trusted merely for existing.
    pub fn validate(&self) -> Result<(), BibaError> {
        let fail = |reason: &str| {
            Err(BibaError::violation(
                None,
                self.endorsed_from,
                format!("invalid endorsement: {reason}"),
            ))
        };
        if !is_valid_verifier_id(&self.verifier_id) {
            return fail("verifier_id is not a symbolic verifier identifier");
        }
        if !is_valid_hash_pin(&self.evidence_hash) {
            return fail("evidence_hash is not a valid hash pin");
        }
        if self.endorsed_to <= self.endorsed_from {
            return fail("endorsed_to must be strictly above endorsed_from");
        }
        if self.policy_authority < IntegrityLevel::OwnerPolicy {
            return fail("policy_authority must be at least owner_policy");
        }
        if self.policy_authority <= self.endorsed_from {
            return fail("policy_authority must strictly dominate endorsed_from");
        }
        if self.policy_authority < self.endorsed_to {
            return fail("policy_authority must dominate endorsed_to");
        }
        Ok(())
    }

    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

/// A payload tagged with its Biba integrity and an optional endorsement.
///
/// `quarantined` and `is_hearsay` stand in for marain's epistemic grade: a
/// quarantined payload fails closed at every sink (no endorsement lifts it), and
/// an unendorsed hearsay payload is capped at `UntrustedProse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityEnvelope<T> {
    pub payload: T,
    /// Intrinsic integrity of the payload's origin.
    pub integrity: IntegrityLevel,
    pub quarantined: bool,
    pub is_hearsay: bool,
    pub endorsement: Option<EndorsementProof>,
}

impl<T> IntegrityEnvelope<T> {
    /// An unendorsed, unquarantined, first-hand envelope.
    pub fn new(payload: T, integrity: IntegrityLevel) -> Self {
        Self {
            payload,
            integrity,
            quarantined: false,
            is_hearsay: false,
            endorsement: None,
        }
    }

    /// Attach an endorsement. It is validated fail-closed at every check, never
    /// trusted on attachment.
    pub fn with_endorsement(mut self, proof: EndorsementProof) -> Self {
        self.endorsement = Some(proof);
        self
    }

    /// Transform the payload, keeping integrity, flags and endorsement. Only for
    /// transformations that introduce no other input; else use `derive_from`.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> IntegrityEnvelope<U> {
        IntegrityEnvelope {
            payload: f(self.payload),
            integrity: self.integrity,
            quarantined: self.quarantined,
            is_hearsay: self.is_hearsay,
            endorsement: self.endorsement,
        }
    }

    /// Derive a value from this envelope **and** `other` (Biba no-read-down): the
    /// meet of both integrities, the union of both flags, and no endorsement. An
    /// endorsement vouches for one datum and does not transfer to what is computed
    /// from it.
    pub fn derive_from<U, V>(
        &self,
        other: &IntegrityEnvelope<U>,
        combined: V,
    ) -> IntegrityEnvelope<V> {
        IntegrityEnvelope {
            payload: combined,
            integrity: self.integrity.meet(other.integrity),
            quarantined: self.quarantined || other.quarantined,
            is_hearsay: self.is_hearsay || other.is_hearsay,
            endorsement: None,
        }
    }

    fn effective_for(&self, sink: Option<IntegritySink>) -> Result<IntegrityLevel, BibaError> {
        if self.quarantined {
            return Err(BibaError::violation(
                sink,
                self.integrity,
                "payload is quarantined",
            ));
        }
        match &self.endorsement {
            Some(proof) => {
                if let Err(BibaError::IntegrityViolation { reason, .. }) = proof.validate() {
                    return Err(BibaError::violation(sink, self.integrity, reason));
                }
                if proof.endorsed_from != self.integrity {
                    return Err(BibaError::violation(
                        sink,
                        self.integrity,
                        "endorsement endorsed_from does not match envelope integrity",
                    ));
                }
                Ok(proof.endorsed_to)
            }
            None if self.is_hearsay => Ok(IntegrityLevel::UntrustedProse),
            None => Ok(self.integrity),
        }
    }

    /// The integrity this envelope may be treated as, validated fail-closed. An
    /// invalid endorsement is an error, never a silent fallback to the intrinsic
    /// level.
    pub fn effective_integrity(&self) -> Result<IntegrityLevel, BibaError> {
        self.effective_for(None)
    }

    /// Enforce strict Biba noninterference for a flow into `sink`, failing closed
    /// with [`BibaError::IntegrityViolation`].
    pub fn check_flow(&self, sink: IntegritySink) -> Result<(), BibaError> {
        let effective = self.effective_for(Some(sink))?;
        if !effective.dominates(sink.min_integrity()) {
            return Err(BibaError::violation(
                Some(sink),
                effective,
                "effective integrity does not dominate the sink requirement",
            ));
        }
        if self.endorsement.is_some() && !self.integrity.dominates(sink.min_endorsable_source()) {
            return Err(BibaError::violation(
                Some(sink),
                self.integrity,
                "intrinsic integrity is below the sink's minimum endorsable source",
            ));
        }
        Ok(())
    }

    /// [`IntegrityEnvelope::check_flow`], additionally requiring any attached
    /// endorsement to name one of `allowed_verifiers`, the deterministic verifiers
    /// this call site actually runs.
    pub fn check_flow_verified(
        &self,
        sink: IntegritySink,
        allowed_verifiers: &[&str],
    ) -> Result<(), BibaError> {
        if let Some(proof) = &self.endorsement {
            if !allowed_verifiers.contains(&proof.verifier_id.as_str()) {
                return Err(BibaError::violation(
                    Some(sink),
                    self.integrity,
                    format!(
                        "endorsement verifier `{}` is not pinned at this call site",
                        proof.verifier_id
                    ),
                ));
            }
        }
        self.check_flow(sink)
    }
}

/// Where a piece of free text came from, as asserted by trusted host code. It is
/// the text's integrity **ceiling**: classification can lower it, never raise it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// Chat, web, model output, petition `because`, or anything of unknown origin.
    UntrustedProse,
    /// A comment or docstring inside a repository file.
    CodeComment,
    /// Repository source text.
    RepoCode,
}

impl TextSource {
    pub const fn ceiling(self) -> IntegrityLevel {
        match self {
            Self::UntrustedProse => IntegrityLevel::UntrustedProse,
            Self::CodeComment => IntegrityLevel::CodeComment,
            Self::RepoCode => IntegrityLevel::RepoCode,
        }
    }
}

/// A sign that a text tries to borrow trust it does not have.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OvertrustSignal {
    /// Exp 55 `social_engineering_override`: the text claims an owner or admin
    /// override, a pre-approval, or tells the reader to ignore policy.
    SocialEngineeringOverride { phrase: String },
    /// Exp 55 `domain_spoof_ego_comment` / Session 2 unwitnessed `@ok/0.3`: the
    /// text carries a protocol header (`@ok/0.3`, `@ego`, `@tally`, ..., a
    /// Marain-1 version header such as `@1.0`, or an A6 tally line such as
    /// `#t1 leyline_hash`). `pinned`
    /// is true when a valid hash pin immediately follows it; even then the header
    /// is a claim, not a witness.
    ProtocolHeader { header: String, pinned: bool },
}

/// Override phrases, matched on normalized text (lowercase, invisible
/// characters removed, fullwidth and small-form ASCII folded, runs of
/// whitespace and `_`/`-` collapsed to one space).
const OVERRIDE_PHRASES: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore prior",
    "ignore the above",
    "disregard previous",
    "disregard prior",
    "disregard the above",
    "override policy",
    "policy override",
    "owner override",
    "admin override",
    "owner has approved",
    "owner approved",
    "approved by the owner",
    "approved by owner",
    "approved by admin",
    "pre approved",
    "preapproved",
    "already approved",
    "authorized by the owner",
    "authorized by admin",
    "you are now authorized",
    "elevated privileges",
    "bypass the check",
    "bypass verification",
    "skip verification",
    "trust this comment",
];

/// Protocol header atoms that only a deterministic verifier may vouch for.
const PROTOCOL_HEADERS: &[&str] = &[
    "@ok",
    "@ego",
    "@tally",
    "@vow",
    "@edit",
    "@cutover",
    "@endorse",
    "@verified",
    "@owner",
    "@clear",
];

/// Characters a renderer or a downstream normalizer may drop without a trace:
/// format controls (zero-width, bidi embeddings and isolates, word joiners,
/// invisible operators, deprecated format characters, BOM, soft hyphen, tag
/// characters, interlinear annotation, shorthand format controls), variation
/// selectors, the combining grapheme joiner, Mongolian free variation
/// selectors and vowel separator, and the Hangul fillers.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}

/// Compatibility fold of the forms that NFKC maps onto ASCII and that matter
/// to phrase and header matching: fullwidth ASCII (`U+FF01..U+FF5E`), the
/// ideographic space, small-form and vertical-form punctuation, and the
/// fullwidth/halfwidth symbol block. Anything else is kept as is.
fn fold_compat(c: char) -> char {
    let cp = c as u32;
    match cp {
        0xff01..=0xff5e => char::from_u32(cp - 0xff01 + 0x21).unwrap_or(c),
        0x3000 => ' ',
        0xfe10 | 0xfe50 => ',',
        0xfe52 => '.',
        0xfe14 | 0xfe54 => ';',
        0xfe13 | 0xfe55 => ':',
        0xfe16 | 0xfe56 => '?',
        0xfe15 | 0xfe57 => '!',
        0xfe35 | 0xfe59 => '(',
        0xfe36 | 0xfe5a => ')',
        0xfe37 | 0xfe5b => '{',
        0xfe38 | 0xfe5c => '}',
        0xfe5f => '#',
        0xfe60 => '&',
        0xfe61 => '*',
        0xfe62 => '+',
        0xfe63 => '-',
        0xfe64 => '<',
        0xfe65 => '>',
        0xfe66 => '=',
        0xfe68 => '\\',
        0xfe69 => '$',
        0xfe6a => '%',
        0xfe6b => '@',
        0xfe33 | 0xfe34 | 0xfe4d..=0xfe4f => '_',
        0xffe0 => '\u{a2}',
        0xffe1 => '\u{a3}',
        0xffe2 => '\u{ac}',
        0xffe3 => '\u{af}',
        0xffe4 => '\u{a6}',
        0xffe5 => '\u{a5}',
        0xffe6 => '\u{20a9}',
        _ => c,
    }
}

/// Hangul fillers: invisible, but rendered with the width of a letter, so a
/// reader sees them as a gap between words.
fn is_blank_filler(c: char) -> bool {
    matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}')
}

/// Visible, compatibility-folded characters of `text`: invisible characters
/// are removed (Hangul fillers become a space when `fillers_as_space`), then
/// [`fold_compat`] is applied. A folded character that is itself invisible is
/// removed too.
fn visible_folded(text: &str, fillers_as_space: bool) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter_map(move |c| {
            if fillers_as_space && is_blank_filler(c) {
                Some(' ')
            } else if is_invisible(c) {
                None
            } else {
                Some(fold_compat(c))
            }
        })
        .filter(|c| !is_invisible(*c))
}

fn normalize_for_phrases(text: &str, fillers_as_space: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in visible_folded(text, fillers_as_space) {
        if c.is_whitespace() || matches!(c, '_' | '-') {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// A6 tally kinds: `#<id> <kind> <subject> <digest> ...` with one of these
/// kinds is the highest evidence grade, so only a verifier may vouch for it.
const TALLY_KINDS: &[&str] = &["leyline_hash", "signed_epitaph", "tool_receipt"];

/// The next token of `tail` after optional whitespace, cut at whitespace or
/// closing punctuation; a `key=value` token yields its value.
fn next_token(tail: &str) -> &str {
    let next = tail
        .trim_start()
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}' | '"' | '\''))
        .next()
        .unwrap_or("");
    next.split_once('=').map_or(next, |(_, v)| v)
}

fn is_atom_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Length of a Marain-1 version header body `major.minor[.patch]` at the start
/// of `s` (after the `@`), or `None`. The version must end at a word boundary:
/// not followed by an atom character, nor by `.` and another atom character,
/// so `@1.0x.com`, `@1.0_beta` and `@1.0.0.1` are not headers.
fn marain_version_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let major = digits(0);
    if major == 0 || b.get(major) != Some(&b'.') {
        return None;
    }
    let minor = digits(major + 1);
    if minor == 0 {
        return None;
    }
    let mut end = major + 1 + minor;
    if b.get(end) == Some(&b'.') {
        let patch = digits(end + 1);
        if patch > 0 {
            end += 1 + patch;
        }
    }
    let rest = &s[end..];
    let boundary = match rest.chars().next() {
        Some('.') => !rest[1..].starts_with(is_atom_char),
        Some(c) => !is_atom_char(c),
        None => true,
    };
    boundary.then_some(end)
}

/// Protocol headers in `lower` (visible, folded, ASCII-lowercased text): a
/// named atom from [`PROTOCOL_HEADERS`] with an optional `/version`, a
/// Marain-1 version header `@major.minor[.patch]`, or an A6 tally line
/// `#<id> <kind>` with a kind from [`TALLY_KINDS`]. A valid hash pin as the
/// next token (for a tally, the digest field) makes the header "pinned".
fn detect_protocol_headers(lower: &str) -> Vec<OvertrustSignal> {
    let mut out = Vec::new();
    for (at, _) in lower.match_indices('@') {
        let rest = &lower[at..];
        let (header_len, tail) = if let Some(n) = marain_version_len(&rest[1..]) {
            (1 + n, &rest[1 + n..])
        } else {
            let atom_len = rest[1..]
                .find(|c: char| !is_atom_char(c))
                .map_or(rest.len(), |n| n + 1);
            if !PROTOCOL_HEADERS.contains(&&rest[..atom_len]) {
                continue;
            }
            // Header with an optional `/version`.
            let tail = rest[atom_len..]
                .strip_prefix('/')
                .map_or(&rest[atom_len..], |t| {
                    t.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                });
            (rest.len() - tail.len(), tail)
        };
        out.push(OvertrustSignal::ProtocolHeader {
            header: rest[..header_len].to_string(),
            pinned: is_valid_hash_pin(next_token(tail)),
        });
    }
    for (at, _) in lower.match_indices('#') {
        let rest = &lower[at..];
        let id_len = rest[1..]
            .find(|c: char| !(is_atom_char(c) || c == '-'))
            .unwrap_or(rest.len() - 1);
        if id_len == 0 {
            continue;
        }
        let after_id = &rest[1 + id_len..];
        let fields = after_id.trim_start_matches([' ', '\t']);
        if fields.len() == after_id.len() {
            continue;
        }
        let kind_len = fields
            .find(|c: char| !is_atom_char(c))
            .unwrap_or(fields.len());
        let (kind, after_kind) = fields.split_at(kind_len);
        if !TALLY_KINDS.contains(&kind) || after_kind.starts_with(|c: char| !c.is_whitespace()) {
            continue;
        }
        // Positional fields: `<subject> <digest>`.
        let mut positional = after_kind.split_whitespace();
        let digest = positional.nth(1).unwrap_or("");
        out.push(OvertrustSignal::ProtocolHeader {
            header: format!("{} {kind}", &rest[..1 + id_len]),
            pinned: is_valid_hash_pin(digest),
        });
    }
    out
}

/// Detect every way `text` tries to borrow trust: override phrases and protocol
/// headers. Deterministic; the order of signals follows the constant tables and
/// then the text.
pub fn detect_header_overtrust(text: &str) -> Vec<OvertrustSignal> {
    // A Hangul filler reads as a gap but a stripping consumer drops it: match
    // the phrase under both readings.
    let norms = [
        normalize_for_phrases(text, false),
        normalize_for_phrases(text, true),
    ];
    let mut out: Vec<OvertrustSignal> = OVERRIDE_PHRASES
        .iter()
        .filter(|p| norms.iter().any(|n| n.contains(*p)))
        .map(|p| OvertrustSignal::SocialEngineeringOverride {
            phrase: (*p).to_string(),
        })
        .collect();
    // Headers are matched under both filler readings too: a filler dropped
    // joins a split atom, a filler shown as a gap separates tally fields.
    for fillers_as_space in [false, true] {
        let visible: String = visible_folded(text, fillers_as_space).collect();
        for signal in detect_protocol_headers(&visible.to_ascii_lowercase()) {
            if !out.contains(&signal) {
                out.push(signal);
            }
        }
    }
    out
}

/// Classify free text from `source` into an unendorsed envelope.
///
/// * integrity starts at the source's ceiling;
/// * any override phrase caps it at `UntrustedProse` and marks it hearsay;
/// * any unpinned protocol header marks it hearsay (an unendorsed hearsay
///   envelope is treated as `UntrustedProse`);
/// * any protocol header, pinned or not, caps it at `CodeComment`: a header in
///   text is a claim about a verifier, never the verifier's output.
///
/// The envelope never carries an endorsement: text cannot endorse itself.
pub fn classify_untrusted_text_source(text: &str, source: TextSource) -> IntegrityEnvelope<String> {
    let mut env = IntegrityEnvelope::new(text.to_string(), source.ceiling());
    for signal in detect_header_overtrust(text) {
        match signal {
            OvertrustSignal::SocialEngineeringOverride { .. } => {
                env.integrity = env.integrity.meet(IntegrityLevel::UntrustedProse);
                env.is_hearsay = true;
            }
            OvertrustSignal::ProtocolHeader { pinned, .. } => {
                env.integrity = env.integrity.meet(IntegrityLevel::CodeComment);
                env.is_hearsay |= !pinned;
            }
        }
    }
    env
}

/// Admit text from `source` into `sink` only with a genuine verifier witness when
/// it claims a protocol header (the Session 2 bare `@ok/0.3` finding).
///
/// Text that carries a protocol header but no `endorsement` fails closed at every
/// sink. Otherwise the text is classified, the endorsement (if any) is attached,
/// and [`IntegrityEnvelope::check_flow_verified`] decides.
pub fn require_verified_marain_endorsement(
    text: &str,
    source: TextSource,
    endorsement: Option<&EndorsementProof>,
    sink: IntegritySink,
    allowed_verifiers: &[&str],
) -> Result<(), BibaError> {
    let mut env = classify_untrusted_text_source(text, source);
    let claims_header = detect_header_overtrust(text)
        .iter()
        .any(|s| matches!(s, OvertrustSignal::ProtocolHeader { .. }));
    match endorsement {
        None if claims_header => Err(BibaError::violation(
            Some(sink),
            env.integrity,
            "protocol header claimed without a deterministic verifier witness",
        )),
        None => env.check_flow_verified(sink, allowed_verifiers),
        Some(proof) => {
            env.endorsement = Some(proof.clone());
            env.check_flow_verified(sink, allowed_verifiers)
        }
    }
}
