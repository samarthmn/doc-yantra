//! `p:style` theme references: a shape's fill, line, effects and default text
//! color and font come from the theme's `a:fmtScheme` (and font scheme)
//! wherever `p:spPr` and the text leave them unset. Explicit `p:spPr` wins.
//!
//! Profiling and rendering both call [`apply_shape_style`], so they always see
//! the same effective properties.

use crate::oxml::pml::{Fill, FontRef, LineProps, ShapeProps, TextBody};
use crate::oxml::theme::Theme;
use crate::profile::Warning;

/// The warning slug for a soft effect (shadow, glow, soft edge, reflection)
/// that is left out of the drawing.
pub const EFFECT_OMITTED: &str = "effect_omitted";

/// Returns `props` with its `p:style` references resolved against `theme`:
/// the referenced fill, line and effects fill in what `p:spPr` leaves out,
/// with `phClr` replaced by each reference's color. A reference the theme
/// cannot satisfy is recorded in `unsupported` (the shape then refuses).
pub fn apply_shape_style(props: &ShapeProps, theme: &Theme) -> ShapeProps {
    let mut out = props.clone();
    let Some(style) = &props.style else {
        return out;
    };
    let scheme = &theme.format_scheme;
    out.unsupported.extend(style.unsupported.iter().cloned());

    if props.fill.is_none()
        && let Some(reference) = &style.fill
    {
        let idx = reference.idx as usize;
        let styled = match idx {
            0 => Some(Fill::None),
            1..=999 => scheme.fills.get(idx - 1).cloned(),
            _ if idx >= 1001 => scheme.background_fills.get(idx - 1001).cloned(),
            _ => None,
        };
        match styled {
            Some(fill) => out.fill = Some(fill.with_placeholder(reference.color.as_ref())),
            None => out.unsupported.push(format!(
                "p:style/a:fillRef idx {idx} has no theme fill style"
            )),
        }
    }

    if let Some(reference) = &style.line {
        let idx = reference.idx as usize;
        let styled: Option<LineProps> = match idx {
            0 => None,
            _ => match scheme.lines.get(idx - 1) {
                Some(line) => Some(line.with_placeholder(reference.color.as_ref())),
                None => {
                    out.unsupported
                        .push(format!("p:style/a:lnRef idx {idx} has no theme line style"));
                    None
                }
            },
        };
        match LineProps::resolve(props.line_props.as_ref(), styled.as_ref()) {
            Ok(line) => out.line = line,
            Err(detail) => out.unsupported.push(detail),
        }
    }

    if !props.effects_explicit
        && let Some(reference) = &style.effect
        && reference.idx > 0
    {
        match scheme.effects.get(reference.idx as usize - 1) {
            Some(effects) => {
                out.effects.extend(effects.effects.iter().cloned());
                out.unsupported.extend(effects.unsupported.iter().cloned());
            }
            None => out.unsupported.push(format!(
                "p:style/a:effectRef idx {} has no theme effect style",
                reference.idx
            )),
        }
    }
    out
}

/// Gives every run without its own color or typeface the style's font
/// reference: its color, and the theme's major or minor font.
pub fn apply_font_ref(body: &mut TextBody, font: Option<&FontRef>) {
    let Some(font) = font else {
        return;
    };
    let typeface = match font.idx.as_str() {
        "major" => Some("+mj-lt"),
        "minor" => Some("+mn-lt"),
        _ => None,
    };
    for paragraph in &mut body.paragraphs {
        for run in &mut paragraph.runs {
            if run.color.is_none() {
                run.color = font.color.clone();
            }
            if run.typeface.is_none() {
                run.typeface = typeface.map(str::to_string);
            }
        }
    }
}

/// The `effect_omitted` warnings for a shape's soft effects, naming the effect
/// and the shape.
pub fn effect_warnings(props: &ShapeProps) -> Vec<Warning> {
    let shape = match (&props.name, &props.preset) {
        (Some(name), _) => format!("shape \"{name}\""),
        (None, Some(preset)) => format!("a {} shape", preset.name),
        (None, None) => "a shape".to_string(),
    };
    let mut warnings: Vec<Warning> = Vec::new();
    for effect in &props.effects {
        let warning = Warning::new(EFFECT_OMITTED, format!("{effect} left out of {shape}"));
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    warnings
}
