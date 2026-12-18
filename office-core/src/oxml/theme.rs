//! `theme1.xml`: the color scheme, the major/minor Latin fonts, and DrawingML
//! color resolution (`resolve_color`) shared by WML `themeColor` attributes and
//! PPTX `a:schemeClr`.

use super::pml::{Fill, LineProps, parse_effect_list, parse_line_props, parse_one_fill};
use super::{A, Node, Rgb, Rgba, attr, child, children, parse_f64};
use crate::Result;
use std::collections::HashMap;

/// A theme: its named color slots and major/minor script typefaces.
#[derive(Debug, Clone, Default)]
pub struct Theme {
    colors: HashMap<String, Rgb>,
    /// The major (heading) Latin typeface (`+mj-lt`).
    pub major_latin: Option<String>,
    /// The minor (body) Latin typeface (`+mn-lt`).
    pub minor_latin: Option<String>,
    /// The major East Asian typeface (`+mj-ea`).
    pub major_east_asia: Option<String>,
    /// The minor East Asian typeface (`+mn-ea`).
    pub minor_east_asia: Option<String>,
    /// The major complex-script typeface (`+mj-cs`).
    pub major_complex_script: Option<String>,
    /// The minor complex-script typeface (`+mn-cs`).
    pub minor_complex_script: Option<String>,
    /// Script-specific major faces (`a:font script="Jpan" …`), in document order.
    pub major_script_fonts: Vec<(String, String)>,
    /// Script-specific minor faces, in document order.
    pub minor_script_fonts: Vec<(String, String)>,
    /// `w:themeFontLang/@w:eastAsia` from settings — selects which script
    /// font an East Asian theme reference resolves to (Word behavior).
    pub east_asia_lang: Option<String>,
    /// The formatting styles (`a:fmtScheme`) that `p:style` references index.
    pub format_scheme: FormatScheme,
}

/// A theme's formatting styles (`a:fmtScheme`). Colors inside are usually the
/// `phClr` placeholder, which the referencing style supplies.
#[derive(Debug, Clone, Default)]
pub struct FormatScheme {
    /// `a:fillStyleLst`, referenced by `a:fillRef` 1 to 999.
    pub fills: Vec<Fill>,
    /// `a:bgFillStyleLst`, referenced by `a:fillRef` 1001 and up.
    pub background_fills: Vec<Fill>,
    /// `a:lnStyleLst`, referenced by `a:lnRef`.
    pub lines: Vec<LineProps>,
    /// `a:effectStyleLst`, referenced by `a:effectRef`.
    pub effects: Vec<EffectStyle>,
}

/// One theme effect style (`a:effectStyle`).
#[derive(Debug, Clone, Default)]
pub struct EffectStyle {
    /// Soft effects it applies (left out with a warning), as `a:` names.
    pub effects: Vec<String>,
    /// Effects outside what is drawn or left out (3D, blur, …), which refuse.
    pub unsupported: Vec<String>,
}

impl FormatScheme {
    fn parse(node: Node) -> FormatScheme {
        let fills = |name| -> Vec<Fill> {
            child(node, A, name)
                .into_iter()
                .flat_map(children)
                .map(|fill| parse_one_fill(fill).unwrap_or_else(Fill::Unsupported))
                .collect()
        };
        let lines = child(node, A, "lnStyleLst")
            .into_iter()
            .flat_map(children)
            .filter(|line| line.tag_name().name() == "ln")
            .map(parse_line_props)
            .collect();
        let effects = child(node, A, "effectStyleLst")
            .into_iter()
            .flat_map(children)
            .filter(|style| style.tag_name().name() == "effectStyle")
            .map(|style| {
                let mut parsed = EffectStyle::default();
                for part in children(style) {
                    match part.tag_name().name() {
                        "effectLst" => {
                            let (effects, unsupported) = parse_effect_list(part);
                            parsed.effects.extend(effects);
                            parsed.unsupported.extend(unsupported);
                        }
                        other => parsed.unsupported.push(format!("a:{other}")),
                    }
                }
                parsed
            })
            .collect();
        FormatScheme {
            fills: fills("fillStyleLst"),
            background_fills: fills("bgFillStyleLst"),
            lines,
            effects,
        }
    }
}

impl Theme {
    /// Parses `word/theme/theme1.xml` (or a slide theme). An absent part yields
    /// an empty theme (color lookups miss; fonts fall back to Calibri).
    pub fn parse(xml: &str) -> Result<Theme> {
        let doc = super::parse_xml(xml, "theme")?;
        let root = doc.root_element();
        let mut theme = Theme::default();

        let Some(elements) = child(root, A, "themeElements") else {
            return Ok(theme);
        };
        if let Some(clr_scheme) = child(elements, A, "clrScheme") {
            for slot in children(clr_scheme) {
                let name = canonical_slot(slot.tag_name().name());
                if let Some(rgb) = parse_scheme_color_value(slot) {
                    theme.colors.insert(name, rgb);
                }
            }
        }
        if let Some(font_scheme) = child(elements, A, "fontScheme") {
            theme.major_latin = latin_typeface(font_scheme, "majorFont");
            theme.minor_latin = latin_typeface(font_scheme, "minorFont");
            theme.major_east_asia = script_typeface(font_scheme, "majorFont", "ea");
            theme.minor_east_asia = script_typeface(font_scheme, "minorFont", "ea");
            theme.major_complex_script = script_typeface(font_scheme, "majorFont", "cs");
            theme.minor_complex_script = script_typeface(font_scheme, "minorFont", "cs");
            theme.major_script_fonts = script_font_list(font_scheme, "majorFont");
            theme.minor_script_fonts = script_font_list(font_scheme, "minorFont");
        }
        if let Some(format_scheme) = child(elements, A, "fmtScheme") {
            theme.format_scheme = FormatScheme::parse(format_scheme);
        }
        Ok(theme)
    }

    /// Looks up a theme color slot (`accent1`, `dk1`, `hlink`, …). Handles the
    /// `window`/`windowText` aliases (→ `lt1`/`dk1`) and the `tx1`/`bg1` style
    /// scheme-map names.
    pub fn color(&self, slot: &str) -> Option<Rgb> {
        self.colors.get(&canonical_slot(slot)).copied()
    }

    /// Returns a theme with DrawingML color-map aliases applied.
    pub fn with_color_map(&self, mapping: &HashMap<String, String>) -> Theme {
        let mut mapped = self.clone();
        for (logical, source) in mapping {
            if let Some(color) = self.color(source) {
                mapped.colors.insert(canonical_slot(logical), color);
            }
        }
        mapped
    }

    /// Resolves an OOXML theme-font reference to a concrete family.
    pub fn resolve_font_reference(&self, reference: &str) -> Option<String> {
        match reference {
            "+mj-lt" | "majorAscii" | "majorHAnsi" => self.major_latin.clone(),
            "+mn-lt" | "minorAscii" | "minorHAnsi" => self.minor_latin.clone(),
            "+mj-ea" | "majorEastAsia" => self
                .major_east_asia
                .clone()
                .or_else(|| self.script_east_asia(&self.major_script_fonts)),
            "+mn-ea" | "minorEastAsia" => self
                .minor_east_asia
                .clone()
                .or_else(|| self.script_east_asia(&self.minor_script_fonts)),
            "+mj-cs" | "majorBidi" => self.major_complex_script.clone(),
            "+mn-cs" | "minorBidi" => self.minor_complex_script.clone(),
            _ => None,
        }
    }

    /// Word themes commonly leave `a:ea` empty and carry the East Asian
    /// faces as per-script `a:font` overrides. The settings' theme font
    /// language picks the script, exactly as Word resolves the reference;
    /// without one, the first declared script face keeps this deterministic.
    fn script_east_asia(&self, fonts: &[(String, String)]) -> Option<String> {
        let by_tag = |tag: &str| {
            fonts
                .iter()
                .find(|(script, _)| script == tag)
                .map(|(_, typeface)| typeface.clone())
        };
        self.east_asia_lang
            .as_deref()
            .and_then(east_asia_script_tag)
            .and_then(by_tag)
            .or_else(|| fonts.first().map(|(_, typeface)| typeface.clone()))
    }
}

/// Maps a `themeFontLang` East Asian BCP-47 tag to the theme script key.
fn east_asia_script_tag(lang: &str) -> Option<&'static str> {
    let lang = lang.to_ascii_lowercase();
    if lang.starts_with("ja") {
        Some("Jpan")
    } else if lang.starts_with("ko") {
        Some("Kore")
    } else if lang.starts_with("zh") {
        let traditional = ["zh-tw", "zh-hk", "zh-mo"]
            .iter()
            .any(|tag| lang.starts_with(tag))
            || lang.contains("hant");
        Some(if traditional { "Hant" } else { "Hans" })
    } else {
        None
    }
}

/// Canonicalizes a color-slot name to the `clrScheme` element name.
fn canonical_slot(name: &str) -> String {
    let n = match name {
        "window" => "lt1",
        "windowText" => "dk1",
        "tx1" => "dk1",
        "bg1" => "lt1",
        "tx2" => "dk2",
        "bg2" => "lt2",
        "hyperlink" => "hlink",
        "followedHyperlink" => "folHlink",
        other => other,
    };
    n.to_string()
}

/// Reads the RGB value from a `clrScheme` slot (`a:srgbClr`/`a:sysClr`).
fn parse_scheme_color_value(slot: Node) -> Option<Rgb> {
    for c in children(slot) {
        if super::is(c, A, "srgbClr") {
            return attr(c, A, "val").and_then(Rgb::from_hex);
        }
        if super::is(c, A, "sysClr") {
            return attr(c, A, "lastClr")
                .and_then(Rgb::from_hex)
                .or_else(|| attr(c, A, "val").and_then(Rgb::from_hex));
        }
    }
    None
}

fn latin_typeface(font_scheme: Node, bucket: &str) -> Option<String> {
    script_typeface(font_scheme, bucket, "latin")
}

fn script_typeface(font_scheme: Node, bucket: &str, script: &str) -> Option<String> {
    child(font_scheme, A, bucket)
        .and_then(|b| child(b, A, script))
        .and_then(|l| attr(l, A, "typeface").map(str::to_string))
        .filter(|s| !s.is_empty())
}

/// Collects the bucket's `a:font script="…" typeface="…"` overrides.
fn script_font_list(font_scheme: Node, bucket: &str) -> Vec<(String, String)> {
    child(font_scheme, A, bucket)
        .map(|bucket| {
            children(bucket)
                .filter(|node| super::is(*node, A, "font"))
                .filter_map(|node| {
                    let script = attr(node, A, "script")?;
                    let typeface = attr(node, A, "typeface").filter(|value| !value.is_empty())?;
                    Some((script.to_string(), typeface.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A base color reference for [`resolve_color`].
#[derive(Debug, Clone)]
pub enum ColorRef {
    /// An explicit sRGB value.
    Srgb(Rgb),
    /// A theme slot name (resolved through [`Theme::color`]).
    Scheme(String),
}

/// A DrawingML color transform, applied in order of appearance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorTransform {
    /// Lightens toward white in linear light: `c' = c·t + (1−t)` on each
    /// channel's linear value.
    Tint(f64),
    /// Darkens toward black in linear light: `c' = c·s` on each channel's
    /// linear value.
    Shade(f64),
    /// Scales HSL lightness: `L' = L·m`.
    LumMod(f64),
    /// Offsets HSL lightness: `L' = L + o`.
    LumOff(f64),
    /// Scales HSL saturation: `S' = S·m`.
    SatMod(f64),
    /// Sets opacity (0.0–1.0).
    Alpha(f64),
    /// Turns the HSL hue by a number of degrees (`a:hueOff`, which Office
    /// writes on every SmartArt colour).
    HueOff(f64),
    /// Offsets HSL saturation: `S' = S + o` (`a:satOff`).
    SatOff(f64),
    /// Offsets opacity: `α' = α + o` (`a:alphaOff`).
    AlphaOff(f64),
}

/// Resolves a base color plus its transforms into a concrete [`Rgba`].
///
/// Transforms apply in listed order. `tint`/`shade` decode each sRGB channel
/// to linear light, mix there and encode back, as Office does (PowerPoint
/// exports accent1 4472C4 with `shade 50000` as 2F528F, not the 223962 that
/// halving the sRGB bytes gives); `lumMod`/`lumOff`/`satMod`/`hueOff`/`satOff` convert to HSL for that one
/// op and back; `alpha` sets and `alphaOff` offsets opacity. An offset of
/// zero changes nothing. An unresolved scheme color falls back to black.
pub fn resolve_color(base: ColorRef, transforms: &[ColorTransform], theme: &Theme) -> Rgba {
    let mut rgb = match base {
        ColorRef::Srgb(c) => c,
        ColorRef::Scheme(slot) => theme.color(&slot).unwrap_or(Rgb::new(0, 0, 0)),
    };
    let mut alpha = 1.0_f32;

    for t in transforms {
        match *t {
            ColorTransform::Tint(v) => {
                rgb = Rgb::new(tint(rgb.r, v), tint(rgb.g, v), tint(rgb.b, v));
            }
            ColorTransform::Shade(v) => {
                rgb = Rgb::new(shade(rgb.r, v), shade(rgb.g, v), shade(rgb.b, v));
            }
            ColorTransform::LumMod(m) => {
                let (h, s, l) = rgb_to_hsl(rgb);
                rgb = hsl_to_rgb(h, s, (l * m).clamp(0.0, 1.0));
            }
            ColorTransform::LumOff(o) => {
                if o != 0.0 {
                    let (h, s, l) = rgb_to_hsl(rgb);
                    rgb = hsl_to_rgb(h, s, (l + o).clamp(0.0, 1.0));
                }
            }
            ColorTransform::SatMod(m) => {
                let (h, s, l) = rgb_to_hsl(rgb);
                rgb = hsl_to_rgb(h, (s * m).clamp(0.0, 1.0), l);
            }
            ColorTransform::Alpha(a) => alpha = a.clamp(0.0, 1.0) as f32,
            ColorTransform::HueOff(degrees) => {
                if degrees != 0.0 {
                    let (h, s, l) = rgb_to_hsl(rgb);
                    rgb = hsl_to_rgb((h + degrees / 360.0).rem_euclid(1.0), s, l);
                }
            }
            ColorTransform::SatOff(o) => {
                if o != 0.0 {
                    let (h, s, l) = rgb_to_hsl(rgb);
                    rgb = hsl_to_rgb(h, (s + o).clamp(0.0, 1.0), l);
                }
            }
            ColorTransform::AlphaOff(o) => {
                alpha = (f64::from(alpha) + o).clamp(0.0, 1.0) as f32;
            }
        }
    }
    Rgba {
        r: rgb.r,
        g: rgb.g,
        b: rgb.b,
        a: alpha,
    }
}

/// Parses a DrawingML color element (`a:srgbClr`, `a:schemeClr`, `a:sysClr`,
/// `a:scrgbClr`) into a base ref and its child transforms. Returns `None` for
/// other elements.
pub fn parse_color_element(node: Node) -> Option<(ColorRef, Vec<ColorTransform>)> {
    let base = match node.tag_name().name() {
        "srgbClr" => ColorRef::Srgb(attr(node, A, "val").and_then(Rgb::from_hex)?),
        "schemeClr" => ColorRef::Scheme(attr(node, A, "val")?.to_string()),
        "sysClr" => ColorRef::Srgb(
            attr(node, A, "lastClr")
                .and_then(Rgb::from_hex)
                .unwrap_or(Rgb::new(0, 0, 0)),
        ),
        "scrgbClr" => ColorRef::Srgb(scrgb_color(node)?),
        _ => return None,
    };
    let mut transforms = Vec::new();
    for c in children(node) {
        let pct = |a: &str| parse_f64(attr(c, A, a)).map(|v| v / 100_000.0);
        match c.tag_name().name() {
            "tint" => transforms.extend(pct("val").map(ColorTransform::Tint)),
            "shade" => transforms.extend(pct("val").map(ColorTransform::Shade)),
            "lumMod" => transforms.extend(pct("val").map(ColorTransform::LumMod)),
            "lumOff" => transforms.extend(pct("val").map(ColorTransform::LumOff)),
            "satMod" => transforms.extend(pct("val").map(ColorTransform::SatMod)),
            "alpha" => transforms.extend(pct("val").map(ColorTransform::Alpha)),
            "hueOff" => transforms
                .extend(parse_f64(attr(c, A, "val")).map(|v| ColorTransform::HueOff(v / 60_000.0))),
            "satOff" => transforms.extend(pct("val").map(ColorTransform::SatOff)),
            "alphaOff" => transforms.extend(pct("val").map(ColorTransform::AlphaOff)),
            _ => {}
        }
    }
    Some((base, transforms))
}

/// An `a:scrgbClr`: linear-light red, green and blue percentages (100000 is
/// full), gamma-encoded to sRGB.
fn scrgb_color(node: Node) -> Option<Rgb> {
    let channel = |name: &str| {
        let linear = parse_f64(attr(node, A, name)).filter(|value| value.is_finite())? / 100_000.0;
        Some(encode_srgb(linear))
    };
    Some(Rgb::new(channel("r")?, channel("g")?, channel("b")?))
}

/// An sRGB channel byte as linear light (0.0–1.0).
fn decode_srgb(c: u8) -> f64 {
    let encoded = c as f64 / 255.0;
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light (clamped to 0.0–1.0) as an sRGB channel byte.
fn encode_srgb(linear: f64) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

fn tint(c: u8, t: f64) -> u8 {
    encode_srgb(decode_srgb(c) * t + (1.0 - t))
}

fn shade(c: u8, s: f64) -> u8 {
    encode_srgb(decode_srgb(c) * s)
}

/// sRGB → HSL, all outputs in 0.0–1.0 (hue normalized to a fraction of a turn).
fn rgb_to_hsl(c: Rgb) -> (f64, f64, f64) {
    let r = c.r as f64 / 255.0;
    let g = c.g as f64 / 255.0;
    let b = c.b as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f64::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;
    (h, s, l)
}

/// HSL (0.0–1.0) → sRGB.
fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    if s.abs() < f64::EPSILON {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return Rgb::new(v, v, v);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let r = hue_to_channel(p, q, h + 1.0 / 3.0);
    let g = hue_to_channel(p, q, h);
    let b = hue_to_channel(p, q, h - 1.0 / 3.0);
    Rgb::new(to_u8(r), to_u8(g), to_u8(b))
}

fn hue_to_channel(p: f64, q: f64, mut t: f64) -> f64 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 1.0 / 2.0 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn to_u8(v: f64) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme_with(slot: &str, rgb: Rgb) -> Theme {
        let mut t = Theme::default();
        t.colors.insert(slot.to_string(), rgb);
        t
    }

    #[test]
    fn shade_halves_channels() {
        // 4472C4 shaded 50% → each channel halved in linear light: 2F 52 8F.
        // This expectation used to be 22 39 62 (the sRGB bytes halved), which
        // PowerPoint's own export proves wrong: its PDF strokes accent1 with
        // shade 50000 as 2F528F (visual check ruling R34).
        let out = resolve_color(
            ColorRef::Srgb(Rgb::new(0x44, 0x72, 0xC4)),
            &[ColorTransform::Shade(0.5)],
            &Theme::default(),
        );
        assert_eq!(out.rgb(), Rgb::new(0x2F, 0x52, 0x8F));
    }

    #[test]
    fn office_shades_accent1_by_half_to_2f528f() {
        // The style line of a shape inserted in PowerPoint: accent1 with
        // shade 50000, which PowerPoint's PDF export paints as 2F528F.
        let xml = r#"<a:schemeClr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" val="accent1"><a:shade val="50000"/></a:schemeClr>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let (base, transforms) = parse_color_element(doc.root_element()).unwrap();
        let theme = theme_with("accent1", Rgb::new(0x44, 0x72, 0xC4));
        let out = resolve_color(base, &transforms, &theme);
        assert_eq!(out.rgb(), Rgb::new(0x2F, 0x52, 0x8F));
    }

    #[test]
    fn tint_lightens_toward_white() {
        // 4472C4 tinted 60%: each channel mixed 60 % colour, 40 % white in
        // linear light → B0 BC DE. This expectation used to be 8F AA DC (the
        // sRGB bytes mixed); tint follows shade into linear light (R34).
        let out = resolve_color(
            ColorRef::Srgb(Rgb::new(0x44, 0x72, 0xC4)),
            &[ColorTransform::Tint(0.6)],
            &Theme::default(),
        );
        assert_eq!(out.rgb(), Rgb::new(0xB0, 0xBC, 0xDE));
    }

    #[test]
    fn tint_and_shade_keep_their_end_points() {
        let src = Rgb::new(0x44, 0x72, 0xC4);
        let apply =
            |transform| resolve_color(ColorRef::Srgb(src), &[transform], &Theme::default()).rgb();
        assert_eq!(apply(ColorTransform::Shade(1.0)), src);
        assert_eq!(apply(ColorTransform::Tint(1.0)), src);
        assert_eq!(apply(ColorTransform::Shade(0.0)), Rgb::new(0, 0, 0));
        assert_eq!(apply(ColorTransform::Tint(0.0)), Rgb::new(255, 255, 255));
        // Black tinted 75 %: a quarter of white's linear light, 89 89 89.
        let black = resolve_color(
            ColorRef::Srgb(Rgb::new(0, 0, 0)),
            &[ColorTransform::Tint(0.75)],
            &Theme::default(),
        );
        assert_eq!(black.rgb(), Rgb::new(0x89, 0x89, 0x89));
    }

    #[test]
    fn scheme_color_resolves_through_theme() {
        let theme = theme_with("accent1", Rgb::new(0x44, 0x72, 0xC4));
        let out = resolve_color(ColorRef::Scheme("accent1".into()), &[], &theme);
        assert_eq!(out.rgb(), Rgb::new(0x44, 0x72, 0xC4));
    }

    #[test]
    fn lummod_darkens() {
        // accent1 4472C4 with lumMod 60%: darker than the source (L·0.6),
        // and near the ~2A4C86 region PowerPoint produces. Assert darkening
        // plus a tolerance band rather than an exact byte match.
        let theme = theme_with("accent1", Rgb::new(0x44, 0x72, 0xC4));
        let out = resolve_color(
            ColorRef::Scheme("accent1".into()),
            &[ColorTransform::LumMod(0.6)],
            &theme,
        )
        .rgb();
        let (_, _, l_in) = rgb_to_hsl(Rgb::new(0x44, 0x72, 0xC4));
        let (_, _, l_out) = rgb_to_hsl(out);
        assert!(l_out < l_in, "lumMod 0.6 must lower lightness");
        assert!((l_out - l_in * 0.6).abs() < 0.02, "L' ≈ L·0.6");
    }

    #[test]
    fn lummod_100_lumoff_0_is_identity() {
        let src = Rgb::new(0x44, 0x72, 0xC4);
        let out = resolve_color(
            ColorRef::Srgb(src),
            &[ColorTransform::LumMod(1.0), ColorTransform::LumOff(0.0)],
            &Theme::default(),
        )
        .rgb();
        for (a, b) in [(out.r, src.r), (out.g, src.g), (out.b, src.b)] {
            assert!((a as i32 - b as i32).abs() <= 1, "hsl round-trip within 1");
        }
    }

    #[test]
    fn window_aliases_to_lt1() {
        let theme = theme_with("lt1", Rgb::new(255, 255, 255));
        assert_eq!(theme.color("window"), Some(Rgb::new(255, 255, 255)));
        assert_eq!(theme.color("bg1"), Some(Rgb::new(255, 255, 255)));
    }

    #[test]
    fn color_map_redirects_logical_slots() {
        let mut theme = theme_with("accent2", Rgb::new(10, 20, 30));
        theme
            .colors
            .insert("accent1".to_string(), Rgb::new(1, 2, 3));
        let mapped = theme.with_color_map(&HashMap::from([(
            "accent1".to_string(),
            "accent2".to_string(),
        )]));
        assert_eq!(mapped.color("accent1"), Some(Rgb::new(10, 20, 30)));
    }
}
