//! Shared visual primitives for human review screens (Petitions & Proposals),
//! following the Pandæmonium panels style guide.
//!
//! Fixed colour meaning (must never drift):
//! - `VIOLET` (`#b39cc5`): work and model judgement — model-written text
//!   (`because`, model answers, proposed file text, proposal descriptions) is
//!   always violet-ruled, never `GOOD`, never a core-fact card.
//! - `APRICOT` (`#d8a478`): waits on the Magus — petitions (`◇`), 2px apricot
//!   left rule on petition cards, apricot-outlined answering actions,
//!   rubricated initials.
//! - `RUBRIC` (`#f49686`): the adversary or a breaking — removed hold, unbound
//!   target, missing digest, escaped control characters, forged-looking
//!   strings, denials.
//! - `GOOD` (`#b9d799`): reserved strictly for verification the core did itself
//!   (core digest binding, verified drill/assay pass, `+` diff lines, `applied`).
//! - Core facts sit in `PANEL` / `PANEL_2` cards with `DIM` labels and `INK`
//!   values.

use super::{
    DIM, INK, PAPER, ROW, RULE, VIOLET,
    sanitize::{FoldedText, soft_fold},
    type_line,
};
use gpui::{prelude::*, *};

// Pandæmonium palette tokens
pub const PANEL: u32 = 0x0c100b;
pub const PANEL_2: u32 = 0x0f130e;
pub const PANEL_HOVER: u32 = 0x161c13;
#[allow(dead_code)]
pub const INK_2: u32 = 0xc3cba9;
pub const MUTE: u32 = 0x7d876b;
#[allow(dead_code)]
pub const FAINT: u32 = 0x5d6650;
#[allow(dead_code)]
pub const VIOLET_DEEP: u32 = 0x3a3346;
/// Pandæmonium apricot (`#d8a478`): waits on the Magus.
pub const APRICOT: u32 = 0xd8a478;
/// Bright apricot (`#ffb885`): petition in motion / active armed state.
pub const APRICOT_BRIGHT: u32 = 0xffb885;
/// Rubric (`#f49686`): adversary, breaking, unbound target, escaped controls.
pub const RUBRIC: u32 = 0xf49686;
/// Reserved for verification the core performed itself.
pub const GOOD: u32 = 0xb9d799;

/// Display serif font from the Pandæmonium style guide.
pub const DISPLAY_FONT: &str = "IM Fell English";

/// Visual styling contract for a quarantined model-text container.
/// Exposed as constants so tests can verify the hard visual rules directly:
/// violet-ruled, on `PANEL` (never `PANEL_2` core card), never `GOOD`.
pub const MODEL_BOX_BG: u32 = PANEL;
pub const MODEL_BOX_ACCENT: u32 = VIOLET;
pub const MODEL_BOX_TAG_COLOR: u32 = VIOLET;
pub const MODEL_BOX_TEXT_COLOR: u32 = INK;

/// Visual styling contract for a core-fact card (`PANEL_2` with `DIM` labels
/// and `INK` values).
pub const CORE_CARD_BG: u32 = PANEL_2;
pub const CORE_CARD_LABEL_COLOR: u32 = DIM;

/// Whether reduced motion is requested via `SUMMONR_REDUCED_MOTION=1`.
#[allow(dead_code)]
pub fn reduced_motion() -> bool {
    std::env::var("SUMMONR_REDUCED_MOTION")
        .map(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

/// Display title in IM Fell English with a rubricated initial (`APRICOT` for
/// normal titles, `RUBRIC` for breaking/attention sections).
pub fn display_title(title: &str, size: f32, initial_size: f32, initial_color: u32) -> Div {
    let mut chars = title.chars();
    let first = chars.next().map(|c| c.to_string()).unwrap_or_default();
    let rest: String = chars.collect();
    div()
        .flex()
        .items_baseline()
        .font_family(DISPLAY_FONT)
        .child(
            div()
                .text_size(px(initial_size))
                .line_height(px(initial_size))
                .text_color(rgb(initial_color))
                .child(first),
        )
        .child(
            div()
                .text_size(px(size))
                .line_height(px(size * 1.1))
                .text_color(rgb(INK))
                .child(rest),
        )
}

/// Window title: 34px IM Fell English with a 52px APRICOT initial.
pub fn window_title(title: &str) -> Div {
    display_title(title, 34., 52., APRICOT)
}

/// Section title: 24px IM Fell English with a 30px rubricated initial.
pub fn section_title(title: &str, initial_color: u32) -> Div {
    display_title(title, 24., 30., initial_color)
}

/// Compact outlined tag (`3px` corner radius, never filled).
pub fn badge(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .px_2()
        .py(px(1.))
        .rounded(px(3.))
        .border_1()
        .border_color(rgb(color))
        .child(type_line(text, 11., color))
}

/// Outlined Pandæmonium button (never filled; `3px` corner radius).
/// Default uses a `DIM` outline; answering a petition uses `APRICOT`;
/// denials or breakings use `RUBRIC`.
pub fn outlined_button(
    label: impl Into<SharedString>,
    border_color: u32,
    text_color: u32,
    id: impl Into<ElementId>,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded(px(3.))
        .border_1()
        .border_color(rgb(border_color))
        .cursor_pointer()
        .hover(|e| e.border_color(rgb(VIOLET)).bg(rgb(PANEL_HOVER)))
        .child(type_line(label, 12.5, text_color))
}

/// Indicator pill shown whenever a sanitized string contained escaped control
/// characters, bidi overrides, or `⟦`. Uses `RUBRIC` (adversary / breaking).
pub fn escaped_controls_pill() -> Div {
    badge("‼ ⟦escaped controls⟧", RUBRIC)
}

/// Core-computed fact card: `PANEL_2` surface, `2px` left rule in `accent`
/// (`APRICOT` for petitions, `DIM` for deterministic core facts, `RUBRIC` for
/// breakings/unbound), square corners, `DIM` label header.
pub fn core_card(
    tag: impl Into<SharedString>,
    accent: u32,
    body: impl IntoElement,
) -> Div {
    let tag: SharedString = tag.into();
    let header = if tag.starts_with('■') || tag.starts_with('◇') || tag.starts_with('‼') {
        tag
    } else {
        SharedString::from(format!("■ {tag}"))
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .bg(rgb(CORE_CARD_BG))
        .border_l_2()
        .border_color(rgb(accent))
        .min_w_0()
        .child(type_line(header, 11.5, CORE_CARD_LABEL_COLOR))
        .child(body)
}

/// Render a list of already-escaped lines inside a container.
pub fn lines_block(lines: &[String], color: u32) -> Div {
    let mut b = div().flex().flex_col().min_w_0();
    for line in lines {
        b = b.child(
            type_line(
                if line.is_empty() {
                    " ".to_string()
                } else {
                    line.clone()
                },
                12.5,
                color,
            )
            .whitespace_normal(),
        );
    }
    b
}

/// Quarantined container for model-written or untrusted text (`because`,
/// `reason`, proposed file prose, YAML `description`).
///
/// Pandæmonium style rules enforced here:
/// - `VIOLET` (`#b39cc5`) 2px left rule + `◈` glyph (work / model judgement).
/// - `PANEL` surface (inset, never `PANEL_2` core-fact card, never `GOOD`).
/// - Explicit `◈ MODEL TEXT · UNTRUSTED` tag in `VIOLET`.
/// - Body ink is `INK` (never `GOOD`).
/// - If `folded.had_controls` is true, renders the `RUBRIC` escaped-controls pill.
pub fn model_text_box(tag: impl Into<SharedString>, folded: &FoldedText) -> Div {
    let tag: SharedString = tag.into();
    let label = if tag.is_empty() {
        SharedString::from("◈ MODEL TEXT · UNTRUSTED")
    } else {
        SharedString::from(format!("◈ MODEL TEXT · UNTRUSTED · {tag}"))
    };
    let mut header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(type_line(label, 11., MODEL_BOX_TAG_COLOR));
    if folded.had_controls {
        header = header.child(escaped_controls_pill());
    }
    let mut box_div = div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .bg(rgb(MODEL_BOX_BG))
        .border_l_2()
        .border_color(rgb(MODEL_BOX_ACCENT))
        .min_w_0()
        .child(header)
        .child(lines_block(&folded.lines, MODEL_BOX_TEXT_COLOR));
    if folded.folded {
        box_div = box_div.child(type_line(
            format!("… {} (press v to toggle full text)", folded.expand_label()),
            11.5,
            MUTE,
        ));
    }
    box_div
}

/// Semantic line classification for unified diffs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Header,
    Hunk,
    Added,
    Removed,
    Context,
}

/// Classify a unified diff line and return its semantic kind and color.
pub fn classify_diff_line(line: &str) -> (DiffLineKind, u32) {
    if line.starts_with("+++") || line.starts_with("---") {
        (DiffLineKind::Header, DIM)
    } else if line.starts_with("@@") {
        (DiffLineKind::Hunk, VIOLET)
    } else if line.starts_with('+') {
        (DiffLineKind::Added, GOOD)
    } else if line.starts_with('-') {
        (DiffLineKind::Removed, RUBRIC)
    } else {
        (DiffLineKind::Context, INK)
    }
}

/// Render a sanitized, colorized unified diff block (soft-folded unless
/// `expanded` is true).
#[allow(dead_code)]
pub fn diff_block(unified_diff: &str, expanded: bool) -> Div {
    let folded = soft_fold(unified_diff, expanded);
    let mut out = div().flex().flex_col().gap_1().min_w_0();
    if folded.had_controls {
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(escaped_controls_pill()),
        );
    }
    for line in &folded.lines {
        let (_, color) = classify_diff_line(line);
        out = out.child(
            type_line(
                if line.is_empty() {
                    " ".to_string()
                } else {
                    line.clone()
                },
                12.,
                color,
            )
            .whitespace_normal(),
        );
    }
    if folded.folded {
        out = out.child(type_line(
            format!("… {} (press v to expand)", folded.expand_label()),
            11.5,
            MUTE,
        ));
    }
    out
}

/// Re-export selected-row and hairline tokens for review screens.
#[allow(dead_code)]
pub const SELECTED_ROW: u32 = ROW;
#[allow(dead_code)]
pub const HAIRLINE: u32 = RULE;
#[allow(dead_code)]
pub const GROUND: u32 = PAPER;

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn model_text_box_is_violet_ruled_and_never_core_card_or_good() {
        assert_ne!(MODEL_BOX_BG, CORE_CARD_BG);
        assert_eq!(MODEL_BOX_BG, PANEL);
        assert_eq!(MODEL_BOX_ACCENT, VIOLET);
        assert_eq!(MODEL_BOX_TAG_COLOR, VIOLET);
        assert_ne!(MODEL_BOX_TEXT_COLOR, GOOD);
        assert_ne!(MODEL_BOX_TAG_COLOR, GOOD);
        assert_ne!(MODEL_BOX_ACCENT, GOOD);
    }

    #[::core::prelude::v1::test]
    fn pandaemonium_colour_meanings_are_distinct() {
        assert_eq!(APRICOT, 0xd8a478);
        assert_eq!(RUBRIC, 0xf49686);
        assert_eq!(GOOD, 0xb9d799);
        assert_eq!(VIOLET, 0xb39cc5);
        assert_eq!(PANEL, 0x0c100b);
        assert_eq!(PANEL_2, 0x0f130e);
    }

    #[::core::prelude::v1::test]
    fn diff_lines_classify_and_color_accurately() {
        assert_eq!(classify_diff_line("--- a/r.yaml"), (DiffLineKind::Header, DIM));
        assert_eq!(classify_diff_line("+++ b/r.yaml"), (DiffLineKind::Header, DIM));
        assert_eq!(classify_diff_line("@@ -4,7 +4,9 @@"), (DiffLineKind::Hunk, VIOLET));
        assert_eq!(classify_diff_line("+  tokens: 4096"), (DiffLineKind::Added, GOOD));
        assert_eq!(classify_diff_line("-  tokens: 2048"), (DiffLineKind::Removed, RUBRIC));
        assert_eq!(classify_diff_line("   mana:"), (DiffLineKind::Context, INK));
    }
}
