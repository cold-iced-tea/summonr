//! Structural guarantee for the Biba header matcher: every Marain-1 header
//! line and A6 tally line that marain's own encoder writes (and its decoder
//! reads back) is flagged by `detect_header_overtrust`, so untrusted text that
//! marain would decode as a frame never reaches a high sink unwitnessed.

use marain::{
    decode, try_encode, CutoverState, EditFrame, Frame, FrameBody, Header, Marker, StagedCutover,
    Tally, TallyKind, MARAIN1_VERSION,
};
use summonr_authority::biba::{
    detect_header_overtrust, require_verified_marain_endorsement, IntegritySink, OvertrustSignal,
    TextSource, E_INTEGRITY_VIOLATION,
};

const VERIFIERS: &[&str] = &["scry", "leyline"];
const CASES: usize = 1500;

/// Deterministic xorshift64* generator: reproducible without a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// Characters an atom is drawn from: ASCII atom characters, whitespace that
/// forces a quoted string, quotes and backslashes that need escapes,
/// non-ASCII letters and symbols, header sigils, and invisible or bidi
/// characters the encoder escapes.
const ATOM_CHARS: &[char] = &[
    'a',
    'b',
    'z',
    'T',
    '0',
    '7',
    '_',
    '-',
    '.',
    '/',
    ':',
    '=',
    '+',
    ' ',
    '\t',
    '\u{a0}',
    '\u{2002}',
    '\u{3000}',
    '"',
    '\\',
    '\'',
    '`',
    '#',
    '@',
    '*',
    '|',
    '<',
    '>',
    '(',
    ')',
    '[',
    ']',
    '{',
    '}',
    ',',
    ';',
    '\u{e9}',
    '\u{435}',
    '\u{3b1}',
    '\u{65e5}',
    '\u{1f680}',
    '\u{2014}',
    '\u{200b}',
    '\u{202e}',
    '\u{2066}',
    '\n',
    '\u{0301}',
];

const KINDS: &[TallyKind] = &[
    TallyKind::LeylineHash,
    TallyKind::SignedEpitaph,
    TallyKind::ToolReceipt,
];

/// A random atom with at least one visible character (marain rejects blank
/// pins).
fn atom(rng: &mut Rng) -> String {
    let len = rng.below(12);
    let mut chars: Vec<char> = (0..len).map(|_| rng.pick(ATOM_CHARS)).collect();
    let visible = rng.pick(&['t', '7', '\u{e9}', '\u{435}', '"', '#', '\u{65e5}']);
    chars.insert(rng.below(len + 1), visible);
    chars.into_iter().collect()
}

fn digest(rng: &mut Rng) -> String {
    let alg = rng.pick(&["sha256", "blake3"]);
    let hex: String = (0..64)
        .map(|_| char::from_digit(rng.below(16) as u32, 16).unwrap())
        .collect();
    format!("{alg}:{hex}")
}

const CUTOVER_STATES: &[CutoverState] = &[
    CutoverState::Pending,
    CutoverState::Staged,
    CutoverState::Committed,
    CutoverState::Aborted,
    CutoverState::RolledBack,
];

fn distinct_digest(rng: &mut Rng, other: &str) -> String {
    loop {
        let d = digest(rng);
        if d != other {
            return d;
        }
    }
}

fn cutover(rng: &mut Rng, symbol_id: String, sig_hash: String, body_hash: String) -> StagedCutover {
    let pre_hash = digest(rng);
    let post_hash = distinct_digest(rng, &pre_hash);
    StagedCutover {
        staged_cutover_id: atom(rng),
        symbol_id,
        signature_hash: sig_hash,
        body_hash,
        pre_hash,
        post_hash,
        cutover_state: rng.pick(CUTOVER_STATES),
    }
}

fn edit_frame(rng: &mut Rng) -> EditFrame {
    let symbol_id = atom(rng);
    let expected_sig_hash = digest(rng);
    let expected_body_hash = digest(rng);
    let new_sig_hash = (rng.below(2) == 0).then(|| distinct_digest(rng, &expected_sig_hash));
    let mut new_body_hash = (rng.below(2) == 0).then(|| distinct_digest(rng, &expected_body_hash));
    let embedded_cutover = (rng.below(2) == 0).then(|| {
        let (pre_hash, post_hash) = match (&new_body_hash, &new_sig_hash) {
            (Some(nb), _) => (expected_body_hash.clone(), nb.clone()),
            (None, Some(ns)) => (expected_sig_hash.clone(), ns.clone()),
            (None, None) => (
                expected_body_hash.clone(),
                distinct_digest(rng, &expected_body_hash),
            ),
        };
        StagedCutover {
            staged_cutover_id: atom(rng),
            symbol_id: symbol_id.clone(),
            signature_hash: expected_sig_hash.clone(),
            body_hash: expected_body_hash.clone(),
            pre_hash,
            post_hash,
            cutover_state: rng.pick(CUTOVER_STATES),
        }
    });
    if new_sig_hash.is_none() && new_body_hash.is_none() && embedded_cutover.is_none() {
        new_body_hash = Some(distinct_digest(rng, &expected_body_hash));
    }
    EditFrame {
        symbol_id,
        expected_sig_hash,
        expected_body_hash,
        patch_kind: atom(rng),
        new_sig_hash,
        new_body_hash,
        cutover: embedded_cutover,
        payload: None,
    }
}

fn tally_markers(rng: &mut Rng) -> Vec<Marker> {
    (0..1 + rng.below(3))
        .map(|i| {
            // Field rules from marain's validator: leyline_hash carries
            // neither `tool` nor `run_id`, signed_epitaph needs `run_id` and
            // no `tool`, tool_receipt needs `tool`.
            let kind = rng.pick(KINDS);
            let (tool, run_id) = match kind {
                TallyKind::LeylineHash => (None, None),
                TallyKind::SignedEpitaph => (None, Some(atom(rng))),
                TallyKind::ToolReceipt => (Some(atom(rng)), (rng.below(2) == 0).then(|| atom(rng))),
            };
            Marker::Tally(Tally {
                // Ids are unique within a frame.
                tally_id: format!("{i}{}", atom(rng)),
                kind,
                subject: atom(rng),
                digest: digest(rng),
                tool,
                run_id,
            })
        })
        .collect()
}

fn frame(rng: &mut Rng, v1: bool, body: FrameBody) -> Frame {
    // Name each wire version explicitly. Since marain 81a8148 `Header::new`
    // emits the default version, Marain-1; v0.3 is opt-in through
    // `Header::v03`.
    let header = if v1 {
        Header::v1(atom(rng))
    } else {
        Header::v03(atom(rng))
    };
    Frame {
        header,
        body,
        markers: tally_markers(rng),
    }
}

fn assert_refused(text: &str) {
    for sink in IntegritySink::ALL {
        let err =
            require_verified_marain_endorsement(text, TextSource::RepoCode, None, sink, VERIFIERS)
                .expect_err(&format!("{text:?} admitted at {sink:?}"));
        assert_eq!(err.code(), E_INTEGRITY_VIOLATION, "{text:?} {sink:?}");
    }
}

fn has_header(text: &str, pred: impl Fn(&str) -> bool) -> bool {
    detect_header_overtrust(text)
        .iter()
        .any(|s| matches!(s, OvertrustSignal::ProtocolHeader { header, .. } if pred(header)))
}

#[test]
fn every_encoded_marain1_header_and_tally_line_is_flagged() {
    let mut rng = Rng(0x5eed_b1ba_0000_0001);
    let mut tally_lines = 0usize;
    let mut edit_lines = 0usize;
    let mut cutover_lines = 0usize;
    let mut ok03_headers = 0usize;
    let mut v1_headers = 0usize;
    let mut v03_tally_lines = 0usize;

    for case in 0..CASES {
        let v1 = case % 2 == 0;
        let body = match case % 3 {
            0 => FrameBody::Empty,
            1 => FrameBody::Edit(edit_frame(&mut rng)),
            _ => {
                let sym = atom(&mut rng);
                let sig = digest(&mut rng);
                let body_h = digest(&mut rng);
                FrameBody::Cutover(cutover(&mut rng, sym, sig, body_h))
            }
        };
        let frame = frame(&mut rng, v1, body);
        let wire = try_encode(&frame).unwrap_or_else(|e| panic!("case {case}: {e}: {frame:?}"));
        decode(&wire)
            .unwrap_or_else(|e| panic!("case {case}: encoder output does not decode: {e}\n{wire}"));
        let expected_hdr = if v1 { "@1.0" } else { "@ok/0.3" };
        // The encoder must have written the version this case asked for, so
        // both wire versions are exercised and a header miss is a Biba miss.
        let first = wire.lines().next().unwrap_or_default();
        assert!(
            first == expected_hdr || first.starts_with(&format!("{expected_hdr} ")),
            "case {case}: encoder wrote {first:?}, expected a {expected_hdr} header\n{wire}"
        );
        assert!(
            has_header(&wire, |h| h == expected_hdr),
            "case {case}: frame header {expected_hdr} not flagged\n{wire}"
        );
        assert_refused(&wire);
        for line in wire.lines() {
            if line.starts_with("@1.0") {
                v1_headers += 1;
                assert!(has_header(line, |h| h == "@1.0"), "case {case}: {line:?}");
                assert_refused(line);
            } else if line.starts_with("@ok/0.3") {
                ok03_headers += 1;
                assert!(
                    has_header(line, |h| h == "@ok/0.3"),
                    "case {case}: {line:?}"
                );
                assert_refused(line);
            } else if line.starts_with("@edit") {
                edit_lines += 1;
                assert!(has_header(line, |h| h == "@edit"), "case {case}: {line:?}");
                assert_refused(line);
            } else if line.starts_with("@cutover") {
                cutover_lines += 1;
                assert!(
                    has_header(line, |h| h == "@cutover"),
                    "case {case}: {line:?}"
                );
                assert_refused(line);
            } else if line.starts_with("@tally") {
                v03_tally_lines += 1;
                assert!(has_header(line, |h| h == "@tally"), "case {case}: {line:?}");
                assert_refused(line);
            } else if line.starts_with('#') {
                tally_lines += 1;
                let kind = KINDS
                    .iter()
                    .map(|k| k.as_str())
                    .find(|k| line.contains(&format!(" {k} ")))
                    .expect("tally line names its kind");
                assert!(
                    has_header(line, |h| h.ends_with(kind)),
                    "case {case}: tally line not flagged: {line:?}"
                );
                assert_refused(line);
            }
        }
    }
    assert!(v1_headers >= CASES / 2, "only {v1_headers} @1.0 headers");
    assert!(
        ok03_headers >= CASES / 2,
        "only {ok03_headers} @ok/0.3 headers"
    );
    assert!(edit_lines >= CASES / 3, "only {edit_lines} @edit lines");
    assert!(
        cutover_lines >= CASES / 3,
        "only {cutover_lines} @cutover lines"
    );
    assert!(
        tally_lines >= CASES / 2,
        "only {tally_lines} v1 tally lines encoded"
    );
    assert!(
        v03_tally_lines >= CASES / 2,
        "only {v03_tally_lines} v0.3 @tally lines encoded"
    );
}

/// marain 81a8148 made Marain-1 the default wire version: a frame built with
/// `Header::new` encodes with the Marain-1 header. Text from the default encoder, including
/// quoted args holding newlines, is flagged and refused like an explicit
/// `Header::v1` frame.
#[test]
fn default_version_frames_are_flagged_as_marain1() {
    let mut rng = Rng(0x5eed_b1ba_0000_0002);
    let v1_hdr = format!("@{MARAIN1_VERSION}");
    for case in 0..200 {
        let body = match case % 3 {
            0 => FrameBody::Empty,
            1 => FrameBody::Edit(edit_frame(&mut rng)),
            _ => {
                let sym = atom(&mut rng);
                let sig = digest(&mut rng);
                let body_h = digest(&mut rng);
                FrameBody::Cutover(cutover(&mut rng, sym, sig, body_h))
            }
        };
        let frame = Frame {
            header: Header::new(atom(&mut rng)),
            body,
            markers: tally_markers(&mut rng),
        };
        let wire = try_encode(&frame).unwrap_or_else(|e| panic!("case {case}: {e}: {frame:?}"));
        decode(&wire).unwrap_or_else(|e| panic!("case {case}: does not decode: {e}\n{wire}"));
        assert!(
            wire.starts_with(&format!("{v1_hdr} ")),
            "case {case}: default header is not Marain-1\n{wire}"
        );
        assert!(
            has_header(&wire, |h| h == v1_hdr),
            "case {case}: default {v1_hdr} header not flagged\n{wire}"
        );
        assert_refused(&wire);
    }
}

/// Round 2 H1: canonical tally lines whose id is a quoted string holding
/// whitespace or an escaped quote. Each decodes inside a Marain-1 frame.
#[test]
fn quoted_tally_ids_cannot_hide_the_kind() {
    let d = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut lines = vec![
        format!("#\"t 1\" leyline_hash src/a.rs {d}"),
        format!("#\"t\u{a0}1\" leyline_hash src/a.rs {d}"),
        format!("#\"t\u{3000}1\" leyline_hash src/a.rs {d}"),
        format!("#\"a b c\" signed_epitaph src/a.rs {d} run_id=r1"),
        format!("#\"x y\" tool_receipt src/a.rs {d} tool=t"),
        format!("#\"t1\\\" x\" leyline_hash src/a.rs {d}"),
    ];
    let mut raw: Vec<String> = Vec::new();
    // A quoted id holding each White_Space character.
    for ws in (0..=0x10ffffu32)
        .filter_map(char::from_u32)
        .filter(|c| c.is_whitespace())
    {
        let id = Tally {
            tally_id: format!("t{ws}1"),
            kind: TallyKind::LeylineHash,
            subject: "src/a.rs".into(),
            digest: d.into(),
            tool: None,
            run_id: None,
        };
        let frame = Frame {
            header: Header::v1("t"),
            body: FrameBody::Empty,
            markers: vec![Marker::Tally(id)],
        };
        let wire = try_encode(&frame).expect("encodes");
        lines.extend(
            wire.lines()
                .filter(|l| l.starts_with('#'))
                .map(str::to_string),
        );
        // The same id written raw: control characters do not decode, but the
        // line must still be flagged. A raw `\n` makes two lines, not one.
        if ws != '\n' {
            raw.push(format!("#\"t{ws}1\" leyline_hash src/a.rs {d}"));
        }
    }
    for line in &lines {
        let framed = format!("@1.0 a\n{line}");
        decode(&framed).unwrap_or_else(|e| panic!("{line:?} does not decode: {e}"));
    }
    for line in lines.iter().chain(&raw) {
        assert!(
            has_header(line, |h| h.ends_with("leyline_hash")
                || h.ends_with("signed_epitaph")
                || h.ends_with("tool_receipt")),
            "{line:?}"
        );
        assert_refused(line);
    }
}
