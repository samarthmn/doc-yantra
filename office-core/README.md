# office-core — DocKosha's pure-Rust Office → PDF engine

Own OOXML parsing, own layout, own PDF emission. **No LibreOffice, Chromium,
pdfium, or Typst in the conversion path** — first-party code is under
AGPL-3.0-or-later and upstream dependencies retain their own terms; only small,
pure-Rust
leaf crates. Ships as a native CLI (`officecore`) and a WebAssembly npm package
(`@samarthmn/doc-yantra-office`), mirroring `pdf-core`'s conventions.

Two contracts anchor everything: a fail-closed conversion envelope and the
predictive `DocProfile` router contract.

1. **Fail-closed envelope.** `convert()` returns `Err(Unsupported{code})` for
   anything outside the documented envelope — never a silently-degraded page.
2. **DocProfile.** `profile()` predicts the same verdict without PDF emission;
   documents with multiple body anchors may run the layout preflight so profile
   and conversion cannot disagree about an overlap.

## Formats

| Format | Status | Notes |
|---|---|---|
| DOCX | validated v1 envelope | paragraphs/runs (including paragraph-mark `rPr`), style cascade, lists, tables (nested/merges), headers/footers, sequential footnotes/endnotes, cross-paragraph field results, PAGE/NUMPAGES fields, tab leaders, internal link destinations, inline images, [charts](#charts), [SmartArt](#smartart), bounded page/paragraph anchors (including multiple anchors), floating-table side wrap, continuously balanced multi-column section bands, decimal measurements, sections, breaks, tracked-changes final view |
| PPTX | common-deck v1 | master/layout/slide inheritance, placeholder text, all 187 ECMA-376 preset shapes and custom geometry, line dashes/caps/joins/compound lines/arrowheads, `p:style` theme styles, pictures (preset frames clip them), shape and text links, tables, [charts](#charts), [SmartArt](#smartart); 3D and warped text fail closed |
| XLSX | print v1 | number-format engine, MDW column widths, gridlines, cell fills, multi-sheet pagination, sheet pictures, notes, shapes and [charts](#charts) |

## Envelope (summary)

`convert()` is fail-closed: anything not enumerated is `Unsupported`. The stable
`reasons[].code` strings appear in both `Err(Unsupported)` and the DocProfile
JSON. DocKosha records an out-of-envelope conversion as failed and keeps the
original asset available; it does not invoke a compatibility converter.

DOCX anchor support is deliberately bounded. The engine renders top-level body
`wp:anchor` drawings with horizontal page, margin, or column origins and
vertical page, margin, or paragraph origins. It supports authored offsets plus
left/center/right and top/center/bottom alignment where the selected origin has
a stable page box. `simplePos` must be disabled, and `allowOverlap`, `behindDoc`,
and `relativeHeight` must be valid. Supported wrapping is `wrapNone`,
`wrapTopAndBottom`, rectangular `wrapSquare`, and `wrapTight` with a canonical
full-image rectangular polygon. Authored wrap distances and front/behind paint
order are preserved. Multiple body anchors are supported, with at most one
paragraph-relative anchor per paragraph; their exclusion bands must pass the
layout overlap and minimum-text-window preflight. Text-relative floating tables
can occupy a side band when at least 36 pt remains for text.

Other anchor forms fail with the typed `anchored_drawing` code. This includes
`simplePos=true`, inside/outside alignment, line/character reference origins,
`wrapThrough`, non-rectangular tight polygons, relative sizing, anchors in
multi-column sections, overlapping same-side exclusion bands, layouts that
leave no text window, non-convergent page-float placement, hidden or
overlap-disabled anchors, and anchors inside frames, table cells,
headers/footers, text boxes, or notes. The engine never substitutes no-wrap or
silently omits an out-of-envelope anchor.

Supported conversions may report additive warning codes without changing the
profile/convert verdict: `bullet_substituted` for a deterministic fallback
bullet, `floating_table_block_fallback` when a side-wrapped table leaves less
than the 36 pt text window and is laid out as a block instead, and
`effect_omitted` when a PowerPoint shadow, glow, soft edge or reflection is left
out (see [PowerPoint shapes](#powerpoint-shapes); SmartArt shapes too), and `chart_style_omitted`
when chart styling the engine cannot match is left out (see
[Charts](#charts)). Bundled faces
cover the supported superscript code points in the U+207x block as actual
glyphs; an uncovered superscript fails closed with `missing_glyph` rather than
being synthesized.

Other representative envelope misses include:

- legacy binary (`.doc`/`.ppt`/`.xls`) → `legacy_format`; encrypted → `encrypted`
- feature forms outside their documented bounded subsets
- chart types and parts outside the [chart envelope](#charts) → `chart`
- SmartArt without Office's saved drawing → `smart_art` and SmartArt on Excel
  sheets → `anchored_drawing` (see [SmartArt](#smartart)); OLE, WordArt,
  equations
- PPTX 3D shapes and scenes (`a:scene3d`, `a:sp3d`) → `unknown_element`,
  warped text (`a:prstTxWarp`) → `word_art`, and a shape link to a target
  text links also refuse → `hyperlink`
- complex-script (Arabic/Indic/Thai) and RTL; CJK without a covering font
  (hosts register the pan-CJK Noto Sans/Serif CJK faces — serif lineages such
  as SimSun/MingLiU/Mincho/Batang substitute the Serif sibling, bold CJK runs
  render with synthetic stroke emboldening, and `w:autoSpaceDE`/`DN` East
  Asian auto-spacing is applied — see CONSUMING.md)
- image crops, and picture kinds outside the [picture list](#gif-and-tiff-pictures):
  EMF, WMF, and the GIF and TIFF kinds refused there (`unsupported_image_encoding`)
- xlsx: uncached formulas, sheet drawings other than pictures, notes, simple
  shapes and charts, conditional formatting
- packages past the decompression budgets (entry count, 64 MiB per part,
  proportional total) → `decompression_limit` — an envelope miss, not corruption
- anything genuinely unknown → `unknown_element`

## PowerPoint shapes

Every preset shape type in ECMA-376 (`ST_ShapeType`, 187 names) is drawn from
Ecma's own `presetShapeDefinitions.xml` (Part 1, 5th edition), committed
unchanged in `src/pptx/presets/` and parsed once. Its source, hashes and
Ecma's notice are in [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md).
The table has no `upArrow`, so `upArrow` is the table's `downArrow` mirrored
top to bottom. Guides, adjustments and arcs follow the table, paths marked
`darken`/`darkenLess`/`lighten`/`lightenLess` are shaded 40%/20% toward black
or white, and text sits in the preset's text rectangle. Two things differ
from the table, as PowerPoint draws them: `pie`'s text rectangle names its
top and right guides the wrong way round, so they are swapped back, and
filled paths are painted before line-only ones, so the lines of `chartPlus`,
`chartStar` and `chartX` show over the fill.

- **Lines.** Preset and custom dashes, caps, joins and the miter limit become
  PDF line settings. Compound lines (`dbl`, `thickThin`, `thinThick`, `tri`)
  are cut from one stroke with a luminosity soft mask at Ecma's ratios; the
  first line of an uneven pair is on the left of the path's direction (the
  outside of a clockwise shape). Arrowheads (`triangle`, `stealth`, `diamond`,
  `oval`, `arrow`; `sm`/`med`/`lg`) are drawn on every line and connector.
- **Theme styles.** `p:style` fill, line, effect and font references resolve
  against the theme's `a:fmtScheme`; `phClr` takes the reference colour and an
  explicit `p:spPr` setting wins. A reference with no theme style fails closed
  with `unknown_element`.
- **Opacity.** A colour's opacity (`a:alpha`, `a:alphaOff`) is kept on slides
  (shapes, lines, text, tables and backgrounds), on SmartArt in Word and
  PowerPoint, on chart parts in all three formats and on Excel drawing shapes.
  Fills and text paint with the PDF fill opacity (`/ca`) and lines with the
  stroke opacity (`/CA`), set for that part alone, so a see-through shape
  leaves what lies under it visible; opaque content carries no transparency
  state. A pattern's background and marks each keep their own opacity.
  Gradient stops are painted opaque, as before. Word text boxes read only an
  opaque `a:srgbClr` colour.
- **Gradients.** A linear gradient is one smooth PDF shading clipped to the
  shape, exactly each stop's colour at its stop and blending in between; the
  angle is taken in the shape's own box, which stretches with the shape. A
  gradient with more than 256 colour stops (PowerPoint's editor allows 10)
  refuses with `gradient_fill`.
- **Soft effects.** Shadows (`a:outerShdw`, `a:innerShdw`, `a:prstShdw`),
  `a:glow`, `a:softEdge` and `a:reflection`, set on the shape or through its
  theme effect style, are left out. `profile()` and `convert()` both report
  the warning `effect_omitted`; the detail names the effect and the shape.
- **Flips and text.** A flipped shape's outline is mirrored, its text never
  is. The whole transform decides, groups included: when the shape's flips
  and its groups' flips together mirror (an odd number of flips), a
  left-to-right mirror moves the text box with the shape and a top-to-bottom
  one turns the text half a turn; flips that cancel, or make a half turn,
  apply to the text as they are. Text taller than its box keeps its anchor,
  overflowing evenly above and below when centred and upward when anchored
  at the bottom.
- **Pictures.** A picture whose frame is a non-rectangular preset is clipped
  to that shape's path.
- **Links.** A shape's `a:hlinkClick` becomes a PDF link over the shape, with
  exactly the targets text links allow (web, `mailto:` and slide links);
  anything else fails closed with `hyperlink`.

A path the engine cannot draw faithfully fails closed with `shape_geometry`
naming the shape (for example a picture fill on a darkened path).

## Charts

Charts in Word, PowerPoint and Excel files are drawn from the values cached in
the chart part (`c:strCache`, `c:numCache` and literals); the embedded workbook
is never opened. The code is in `src/drawing/chart.rs` (model and drawing),
`chart_axis.rs` (axes and scales) and `chart_style.rs` (styling, text and
the legend).

- **Types.** Column and bar (clustered, stacked, 100%), line (markers,
  smoothed), area (standard, stacked, 100%), pie, doughnut and scatter
  (markers, straight or smoothed lines). A column or bar chart with a line
  chart is drawn as a combo, on one value axis or with the line on a secondary
  axis.
- **Options.** Negative values, axis minimum, maximum and major unit, reversed
  axes, axis titles and number formats, gridlines and tick marks, every legend
  position (`r`, `l`, `t`, `b`, `tr`, overlay, manual layout), data labels
  (value, category, percentage, series name, legend key, position) and colours
  varied by point, first-slice angle and doughnut hole size. Bars follow
  Office: a bar is `categoryWidth / (n − (n − 1)·overlap/100 + gapWidth/100)`
  wide for `n` series. Automatic value axes follow Office (Microsoft KB 214075
  as corrected by Peltier Tech's Excel tests): the maximum is the first major
  unit above `max + (max − min)/20`, and the minimum is zero unless the data
  lie within the top sixth of the maximum, when it is the first major unit at
  or below `min − (max − min)/20` (negative data mirror this). The automatic
  major unit is the smallest 1, 2 or 5 × 10ⁿ giving at most ten intervals
  whose labels have room: each interval is at least 1.25 times as long as a
  label along the axis (fitted to Office's exports), so a shorter axis takes
  a larger step. A 100% axis runs 0% to 100% in steps of 10%, 20% or 50% by
  the same rule. The file's minimum, maximum and major unit win; with only an
  end fixed, the unit is still a round one.
- **Styling.** Chart-part `c:spPr` (solid or no fill; line width, colour and
  dash; the opacity of both) and `c:txPr` or rich text (size, bold, italic,
  colour, typeface and rotation) are honoured. A part the file leaves
  unstyled takes Office's automatic look, with automatic colours from the
  theme's accents. Chart text joins the profile's font requests under its own
  typefaces.
- **Left out with a warning.** Gradient, pattern and picture fills on the chart
  area, plot area, legend, titles, axes or labels, shadows, glows, soft edges
  and other effects, label shapes other than a rectangle, manual data-label
  positions, rounded chart corners, stacked or East Asian vertical text and
  inverted fills for negative bars are left out. `profile()` and `convert()`
  both report the warning `chart_style_omitted`, whose detail names what was
  left out and where (for example `gradient fill left out of the plot area`).
  This happens only when the chart's type and data are still drawn right.
- **Fail closed.** Bubble, radar, stock, surface and 3D charts, pie-of-pie and
  bar-of-pie charts, any other mix of chart types, stacked line charts,
  trendlines, error bars, up/down bars, drop, high-low and series lines,
  logarithmic scales, display units, pie explosion, data tables, picture
  markers, multi-level categories, data-label fields and labels from cells,
  gradient, pattern or picture fills and gradient or pattern lines on a series
  or data point, and automatic colours of a chart style other than Office's
  default fail with `chart`. The detail names the part, for example
  `trendline on series 2` or `combo of area and line charts`.

## SmartArt

Office saves every SmartArt diagram twice: as diagram data with its layout
definitions, and as the drawing it laid the diagram out as
(`diagrams/drawingN.xml`, a `dsp:drawing`). The engine does not lay SmartArt
out. It draws that saved drawing, in Word and in PowerPoint with one renderer
(`src/drawing/diagram.rs`), so both give the same picture.

- **Finding the drawing.** The drawing relationship named by the data part's
  `dsp:dataModelExt/@relId` is looked up in the relationships of the part that
  holds the SmartArt (the slide, or the Word document, header, footer or notes
  part) first, then in the data part's own. A relationship with that id that
  does not lead to a saved drawing is passed over.
- **Shapes.** Each saved `dsp:sp` is drawn by the
  [PowerPoint shape](#powerpoint-shapes) code: preset and custom geometry,
  `dsp:style` fill, line, effect and font references against the theme, solid,
  gradient, pattern and picture fills, lines, rotation and flips, groups, and
  shape links (web and `mailto:` targets; slide links too in PowerPoint). Soft
  effects are left out with `effect_omitted`, as on slides.
- **Text.** Text is laid out in its saved text box (`dsp:txXfrm`), which turns
  by its own rotation only; a shape without one keeps its text in the
  geometry's text rectangle, turning with the shape. Lines, size, bold,
  italic, colour, alignment and anchoring are kept, and the text joins the
  font requests. The markup Office writes on SmartArt text is read there:
  line spacing (`a:lnSpc`: a percentage scales the line, points set its
  pitch), the smallest kerned size (`a:rPr/@kern`), a default tab size on text
  without tabs, end-of-paragraph run properties (`a:endParaRPr`, whose size
  sets an empty paragraph's line) and column spacing with one column. Slide
  text still refuses them. Text without a size is 18 pt. As on slides, the
  letters are never mirrored, whether the shape, a group in the drawing, the
  SmartArt frame or a slide group around it is flipped, and text taller than
  its box keeps its anchor.
- **Colours.** `a:scrgbClr` and the `a:hueOff`, `a:satOff` and `a:alphaOff`
  transforms (and negative offsets) that Office writes on SmartArt colours
  resolve exactly, wherever DrawingML colours are read. See-through fills,
  such as the circles of a Venn layout, keep their
  [opacity](#powerpoint-shapes), so text under them stays visible.
- **Fail closed.** SmartArt with no saved drawing (as non-Office tools write
  it), a drawing relationship that leads nowhere, or a drawing element other
  than `dsp:sp` and `dsp:grpSp` refuses with `smart_art`, as does a flipped
  text box. A cropped picture fill refuses with `image_crop`, and a style
  reference the theme does not have with `unknown_element`, naming
  `dsp:style`. SmartArt on an Excel sheet refuses with `anchored_drawing`.

## GIF and TIFF pictures

GIF and TIFF pictures convert wherever PNG and JPEG do (DK-22): Word inline
and floating pictures, PowerPoint pictures, picture fills and slide
backgrounds, Excel pictures, cropped pictures and OLE previews. They are
decoded by the shared [`image-core`](../image-core) crate, which `pdf-core`'s
`images_to_pdf` uses too. PNG and JPEG keep their own code.

- **GIF:** the first frame; transparency is kept as an alpha mask (the
  picture becomes an RGBA image with a PDF soft mask).
- **TIFF:** page 1, uncompressed, LZW (with or without the horizontal
  predictor), Deflate, PackBits, JPEG or CCITT Group 4; black and white, grey
  (1 to 16 bits, 16-bit samples keep their high byte), palette colour, RGB,
  RGBA (straight or premultiplied alpha), grey with alpha, CMYK and YCbCr
  JPEG. CMYK becomes RGB through the plain formula
  `R = (255 - C) * (255 - K) / 255` (likewise G and B) without colour
  management, so ICC profiles in the file are not applied.
- **The bytes decide the type.** A part must hold the kind its content type
  declares (`image/gif`, `image/tiff`); TIFF bytes labelled PNG, GIF bytes
  labelled TIFF and the like refuse with `unsupported_image_encoding`.
- **Fail closed.** Other kinds refuse with `unsupported_image_encoding`, the
  detail naming the kind: tiled TIFF, floating-point or signed samples,
  old-style JPEG (compression 6), BigTIFF, CCITT Group 3 and modified Huffman
  fax, separate colour planes, reversed bit order, and any other compression
  or colour model. Broken bytes refuse with `image_decode_failure`. The size is
  read from the header first: a picture over 50,000,000 pixels refuses with
  `image_dimensions_exceed_limit` before any pixel memory is reserved, and a
  decode that would need more than the transient image budget refuses with
  `image_allocation_exceeds_limit`. `profile()` decodes the same way, so its
  verdict and reason always match `convert()`.
- The TIFF orientation tag, like a JPEG's EXIF orientation, is not applied.

## Quick start

**CLI** (native):

```sh
officecore convert report.docx -o report.pdf     # exit 3 on Unsupported
officecore profile report.docx | jq .            # DocProfile JSON
```

**npm** (`@samarthmn/doc-yantra-office`, Node/Vercel + browser):

```js
const engine = require("@samarthmn/doc-yantra-office");
const provider = new engine.FontsourceProvider();
const result = await engine.convertOnDemand(bytes, "docx", {
  provider,                                      // allowlisted Fontsource aliases
  mode: "compatible",                          // or "strict"
  persistentCache: new engine.NodeFontCache(cacheDirectory),
});
const pdf = result.pdf;

// Advanced staged flow:
engine.office_font_requests(bytes, "docx");     // metadata only; never text
engine.office_register_font(fontBytes, expectationJson);
engine.office_profile(bytes, "docx");
engine.office_to_pdf(bytes, "docx");
```

The server worker also accepts `extraFontDirs: string[]`. At boot it registers
every `.ttf`, `.ttc`, `.otf`, and `.otc` file found there in deterministic path
order. This is an explicit host-authorized asset path; the production wasm
package itself contains no fonts. `convertOnDemand` and `profileOnDemand`
resolve missing faces through the DocYantra font resolver and cache the
checked, hash-pinned assets.

For the isolated Node worker, `FontsourceProvider` maps Office families to
fetchable metric-compatible faces (for example Calibri → Carlito and Courier
New → Cousine). Ubuntu and Ubuntu Mono use the verified Fontsource 5.2.8
artifacts whose internal versions are 0.83 and 0.80; other catalog families use
the documented `latest` policy. In compatible mode the worker also boot-loads
six SHA-256-pinned Noto Sans/Symbols faces from DocKosha's first-party origin.
They are persisted through the same cache, re-registered after worker
replacement, and selected only after normal resolution fails. Strict mode
never fetches or considers this fallback. CI injects the local mock provider
and disables fallback networking; package tests never call a public CDN.

The `unsupported:` message prefix and the 50 MiB pre-copy input guard are a
stable API (DocKosha parses them). Trap contract is identical to `pdf-core`:
recoverable failures are `JsError`; a panic/OOM traps and the instance must be
discarded.

## Verification

Self-contained package checks live in `tests/smoke/`; run those checks before
sharing a package. Integration tests live in `tests/office-core/`, and the
fidelity harness (`office-core/fidelity`) scores the reference corpus in
`tests/fixtures/corpus/` with `cargo run --release -- run --format docx`.

## Design notes

- **Determinism.** Byte-identical output for identical input: object numbering by
  emission order, `/ID` = first 16 bytes of `SHA-256(input ‖ version)`,
  CreationDate/ModDate from `docProps/core.xml` (else a fixed literal), streams
  FlateDecode-compressed.
- **Fonts.** Native default builds bundle metric-compatible OFL fonts for
  hermetic fidelity. Production wasm is fontless and accepts validated
  provider/host-supplied SFNT faces; output uses subset Type0/CIDFontType2
  embedding with ToUnicode (or policy-bounded whole-font embedding when
  `fsType` forbids subsetting). OpenType/CFF faces (e.g. the pan-CJK Noto
  OTFs) embed as Type0/CIDFontType0 with a bare-CFF `FontFile3`
  (`CIDFontType0C`) and an embedded `/Encoding` CMap. That CMap lists **only
  content-reachable codes, painted codes allocated lowest**: pdf.js resolves
  CIDFontType0C glyphs by inverting the CMap per CID (lowest charcode wins),
  so any extra alias — an identity prelude over the subset glyph ids, or a
  raw glyph-id fallback code — silently blanks the code the content stream
  actually uses while extraction stays perfect. Paint-only glyphs in mixed
  CFF runs draw as vector outlines instead of raw codes; a visible glyph
  needing two painted codes, or a whole-embedded CFF whose charset is not the
  `CID == GID` identity, fails closed (`missing_glyph`). `CIDFontType0C` +
  `FontFile3` alone do not prove viewer compatibility — the paint regression
  in `tests/node/office-cjk-pdfjs-paint.test.mjs` renders through pdf.js 3.11.174
  and asserts actual ink.
- **wasm-first.** The engine compiles to `wasm32-unknown-unknown` from day one;
  CI enforces it. Production: `--no-default-features --features wasm`.

## Legacy spreadsheet Notes

`legacyDrawing` is resolved separately from OLE objects and controls. A bounded
legacy Note envelope supports plain comment text, canonical rectangular VML Note
shapes, internal VML/comments relationships, cell anchors with pixel offsets,
point dimensions, yellow or white fill, a black 1pt border, and default Tahoma 9pt
text with wrapping. Textbox margins use the VML defaults (7.2pt horizontal and
3.6pt vertical); see [Microsoft's inset specification](https://learn.microsoft.com/en-us/windows/win32/vml/msdn-online-vml-inset-attribute).

Only visible, printable Notes appear when `pageSetup cellComments="asDisplayed"`.
Hidden Notes and `PrintObject=False` remain absent, and the default `none` print
mode omits Notes. `atEnd` printing, styled/rich comment runs, custom shapes,
decorations, unsupported styles, external/missing relationships, mismatched
comment anchors, overflowing text, and page-crossing Notes fail closed. Profile
and conversion share this validation and the same layout check. This does not
provide general VML, ActiveX, OLE, or threaded-comment support.
