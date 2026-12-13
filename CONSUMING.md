# Consuming DocYantra

DocYantra publishes four public packages on npmjs.com. The first-party
source and wrapper code is licensed under AGPL-3.0-or-later in [`LICENSE`](LICENSE).
Enterprise licensing is available only through a separate signed agreement;
see [`COMMERCIAL-LICENSING.md`](COMMERCIAL-LICENSING.md).

For deployment, offline fonts, source builds, and operational verification, see
[Running DocYantra on your own infrastructure](SELF-HOSTING.md). To run the full
application, follow [DocKosha self-hosting](https://github.com/samarthmn/doc-kosha/blob/HEAD/docs/self-hosting.md).

## Install

The packages are public on npmjs.com. Install them like any other npm package:
no token, `.npmrc` entry or registry setting is needed.

Pin all required packages to the same release candidate (currently `0.0.28`):

```json
{
  "dependencies": {
    "@samarthmn/doc-yantra": "0.0.28",
    "@samarthmn/doc-yantra-office": "0.0.28",
    "@samarthmn/dockosha-provider-docyantra": "0.0.28"
  }
}
```

DocKosha explicitly installs the matching font package even though the engine
packages declare it as an optional peer.

Earlier releases were served from GitHub Packages; `0.0.28` is also on
npmjs.com, byte-identical to its GitHub Packages copy. To move a consumer,
delete the `@samarthmn` scope mapping from `.npmrc` and from `registries` in
`pnpm-workspace.yaml`, remove the GitHub token kept for it, and let the package
manager re-resolve the four DocYantra lockfile entries from npmjs.com. Their
integrity values do not change; never hand-edit them or disable supply-chain
checks. Validate the result with a fresh `pnpm install --frozen-lockfile`.

Fonts are optional and are never installed by default. For an offline
deployment, add the separate font pack at the same version:

```json
"@samarthmn/doc-yantra-fonts": "0.0.28"
```

The default font-free path keeps font-independent operations local. Hosts that
need Unicode faces may install the optional pack or provide a validated runtime
font provider.

## Local development

To try engine changes in a consumer before they are released, build and pack
all four packages from your doc-yantra checkout into an empty folder:

```bash
scripts/pack-local.sh tmp/local-engine
```

The script copies the current source, including uncommitted changes, into
`tmp/pack-local/` and builds there: both wasm engines with their `build.sh`,
then the adapter with `scripts/build-adapter.sh`. The committed `pkg/` and
`dist/` folders are never touched. The folder you name receives the four
tarballs and `local-engine.json`, which records the version, the commit,
whether the checkout had local changes (`dirty`), and each tarball's package
name, file name and integrity. A run takes a few minutes, mostly spent in
`wasm-opt`; the first run also compiles every Rust dependency, which later
runs reuse from `tmp/pack-local/`.

Install the tarballs in the consumer without saving them, for example
`npm install --no-save <folder>/*.tgz`, or in a disposable copy of the
consumer. Never commit a `file:` or `link:` dependency, or a manifest or
lockfile that points at local tarballs. Local packs are for testing only: the
wasm bytes depend on the build machine and checkout path, so a local pack is
never a release candidate.

## API overview

`@samarthmn/doc-yantra` provides PDF merge, split, watermark, metadata,
CSV/Markdown/text/image generation, validation, page counting, and fail-closed
redaction. Its root entry point is Node CJS; `@samarthmn/doc-yantra/web` is the
browser ESM entry point.

`@samarthmn/doc-yantra-office` provides the Office profile and conversion
exports for DOCX/PPTX/XLSX, plus host font registration and worker APIs. It is
fontless by default and fails closed outside its supported envelope.

PowerPoint shapes are drawn from Ecma's ECMA-376 preset table (all 187 preset
types), with dashed, compound and arrow-ended lines, theme styles, picture
frames and shape links. A shadow, glow, soft edge or reflection is left out and
both the profile and the conversion carry the warning `effect_omitted`, whose
detail names the effect and the shape. 3D shapes still refuse with
`unknown_element` and warped text with `word_art`. See
[`office-core/README.md`](office-core/README.md#powerpoint-shapes).

Charts in Word, PowerPoint and Excel files are drawn from the values cached in
the file: column and bar (clustered, stacked, 100%), line (markers, smoothed),
area (stacked too), pie, doughnut and scatter, and a column or bar chart with a
line on one or two value axes. Negative values, axis minimum, maximum and step,
reversed axes, every legend position, data labels (value, category,
percentage, series name) and colours varied by point are drawn, the chart's
own fills, lines and text styles are honoured, and chart typefaces join
`office_font_requests()`. Styling the engine cannot match (gradient, pattern or
picture fills on chart parts, shadows and other effects) is left out and both
the profile and the conversion carry the warning `chart_style_omitted`, whose
detail names what was left out and where. Bubble, radar, stock, surface and 3D
charts, trendlines, error bars, up/down bars, drop and high-low lines,
logarithmic scales, pie explosion and any other mix of chart types refuse with
`chart`, naming the part (for example `trendline on series 2`). See
[`office-core/README.md`](office-core/README.md#charts).

SmartArt in Word and PowerPoint files is drawn from the drawing Office saves
next to the diagram (`diagrams/drawingN.xml`), found through the relationships
of the slide or Word part that holds it first, then the diagram data part's.
Its shapes are drawn like PowerPoint shapes, theme styles included, and its
text keeps Office's lines, size, bold, colour, alignment and text box; Word and
PowerPoint give the same picture. SmartArt text joins
`office_font_requests()`. SmartArt with no saved drawing refuses with
`smart_art`, and SmartArt on an Excel sheet with `anchored_drawing`. See
[`office-core/README.md`](office-core/README.md#smartart).

A see-through DrawingML colour (`a:alpha`) keeps its opacity in the PDF: on
slide shapes, lines, text, tables and backgrounds, SmartArt, chart parts and
Excel drawing shapes, fills and text paint with the PDF fill opacity (`/ca`)
and lines with the stroke opacity (`/CA`), through an ExtGState set for that
part alone. Opaque content carries no transparency state, and gradient stops
are still painted opaque. See
[`office-core/README.md`](office-core/README.md#powerpoint-shapes).

GIF and TIFF pictures convert wherever PNG and JPEG do: Word inline and
floating pictures, PowerPoint pictures, picture fills and backgrounds, and
Excel pictures. A GIF shows its first frame with its transparency kept; a TIFF
shows page 1 when it is uncompressed, LZW, Deflate, PackBits, JPEG or Group 4
fax, in black and white, grey (8 or 16 bit), palette colour, RGB, RGBA or
CMYK. CMYK is turned into RGB with the plain formula, without colour
management, so a CMYK picture's embedded ICC profile is not applied and its
colours can differ from Office's. The bytes decide the type: TIFF
bytes labelled PNG still refuse with `unsupported_image_encoding`. Other kinds
(tiled or floating-point TIFF, old-style JPEG, BigTIFF, Group 3 fax) refuse
with `unsupported_image_encoding`, naming the kind; broken pictures refuse
with `image_decode_failure`, and a picture over 50 million pixels with
`image_dimensions_exceed_limit`, read from its header before any pixel memory
is reserved. See
[`office-core/README.md`](office-core/README.md#gif-and-tiff-pictures).

`@samarthmn/dockosha-provider-docyantra` adapts both engines to DocKosha's
provider contract. DocKosha declares DocYantra as a mandatory direct `0.0.28`
dependency; there is no provider-selection environment variable or fallback.

```js
const pdf = require("@samarthmn/doc-yantra");
const output = pdf.text_to_pdf("hello from DocYantra");
```

## Safety and limits

Malformed, unsupported, encrypted, or oversized inputs fail closed with a
recoverable `unsupported:*` error. A WebAssembly panic/trap is not recoverable;
validate input sizes before passing untrusted bytes to the synchronous exports.
Worker APIs isolate the engine and expose structured failures.

## Maintainer release preparation

Versions remain lockstep on the `0.0.x` line and published versions are
immutable. The default release preparation is side-effect-free. Once the exact
candidate commit is reviewed, `--publish` pushes its version tag. The tag starts
the release workflow, which uses npm trusted publishing (no stored npm token) to
stage the four packages on npmjs.com and creates the GitHub release. Nothing is
live until the owner approves each staged package with
`npm stage approve <stage-id>` and a second factor; the workflow log prints each
stage id with its tarball integrity.

```bash
node scripts/package-audit.mjs
node --test tests/smoke/*.test.mjs
scripts/release.sh --publish
```

See [`SECURITY.md`](SECURITY.md),
[`SUPPORT.md`](SUPPORT.md), and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
