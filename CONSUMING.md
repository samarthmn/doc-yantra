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

Pin all required packages to the same release candidate (currently `0.0.31`):

```json
{
  "dependencies": {
    "@samarthmn/doc-yantra": "0.0.31",
    "@samarthmn/doc-yantra-office": "0.0.31",
    "@samarthmn/dockosha-provider-docyantra": "0.0.31"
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
"@samarthmn/doc-yantra-fonts": "0.0.31"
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

### Page tools, stamps, metadata and images to PDF

The Node and browser builds export these; the worker offers the same as
`stampPageNumbers`, `stampBates`, `extractPages`, `deletePages`,
`reorderPages`, `rotatePages`, `splitPdf`, `getMetadata`, `setMetadata` and
`imagesToPdf` (input `{ pdf, optionsJson }`, or `{ images, optionsJson }`).
Each PDF export takes `(pdf, options_json)` like `redact_pdf`, where
`options_json` is a JSON object; unknown keys are refused. Page numbers are
1-based.

| Export | Options | Returns |
| --- | --- | --- |
| `stamp_page_numbers` | `template` (`{page}`, `{total}`, `{page:0N}`; default `{page}`, at most 256 characters), `position` (`bottom-right` default, `bottom-center`, `bottom-left`, `top-right`, `top-center`, `top-left`), `fontSizePt` (6 to 72, default 10), `startAt` (default 1) | PDF bytes |
| `stamp_bates` | `prefix`, `suffix` (at most 64 characters each, no `{` or `}`), `digits` (1 to 16, default 6; wider numbers print in full), `startAt`, `position`, `fontSizePt` | PDF bytes |
| `extract_pages` | `pages`: `[1, 3]` in output order; a repeated page becomes a second copy | PDF bytes |
| `delete_pages` | `pages`: `[2]`; deleting every page is refused | PDF bytes |
| `reorder_pages` | `order`: `[3, 1, 2]`, every page exactly once | PDF bytes |
| `rotate_pages` | `pages`: `[2]` (not empty), `degrees`: `90`, `180` or `270` clockwise | PDF bytes |
| `split_pdf` | `{}` | array of single-page PDFs |
| `get_metadata` | `{}` | `{ title, author, subject, keywords, creator, producer, hasXmp }`, missing fields `null` |
| `set_metadata` | `title`, `author`, `subject`, `keywords`, `creator`, `producer`: a string sets, `null` clears, a missing key keeps | PDF bytes |
| `images_to_pdf(images, options_json)` | `images`: an array of PNG, JPEG, WebP, GIF or TIFF byte arrays, taken the way `merge_pdfs` takes PDFs; options `pageSize` (`letter` default, `letterLandscape`, `a4`), `marginPt` (default 54; a wider margin is cut to a third of the shorter page side) | PDF bytes |

Stamps draw upright where the page is seen: `/Rotate` is allowed for and the
visible box (CropBox within MediaBox) is used. Latin text is set in Helvetica;
any other text uses the registered fonts (the worker registers the ones the
text needs), and a character no font covers fails with `missing_glyph`, never
`?`. Control characters are refused.

Extract, delete and split rebuild the output from the kept pages only:
outline items, named destinations, links and the opening action that point at
a dropped page are removed (kept children of a removed outline item move up),
page labels are renumbered, form fields keep only widgets on kept pages, and
resource dictionaries keep only what each kept page draws (plus the page's
default colour spaces), so text, pictures and forms of dropped pages are gone
from every stream, compressed ones included. Named destinations of kept pages
stay where the input had them, in the name tree or the catalog `/Dests`
dictionary. A kept page keeps only the entries that describe the page itself
(boxes, content, rotation, transitions, thumbnail, metadata and the like), and
its own comments, attachments included: a kept file-attachment comment keeps
its file, and a kept comment keeps its associated files (`/AF`). The structure
tree (structure destinations included), document parts, document scripts, the
document's attachment list (`/EmbeddedFiles`), the associated files of the
document and of each page (their own `/AF`) and article threads are not
carried over. The document information and the document's XMP metadata are
carried over unchanged; `set_metadata` changes them, and redaction removes
them. Content compressed with a PNG or TIFF predictor is read; content that
uses a filter the page tools cannot read, or whose compressed data is damaged,
refuses with `unsupported_feature`.

`set_metadata` writes the Info dictionary and keeps an existing XMP packet in
step (`dc:title`, `dc:creator`, `dc:description`, `dc:subject`,
`pdf:Keywords`, `pdf:Producer`, `xmp:CreatorTool`); other XMP is kept. A file
without XMP gets none, and a packet that cannot be read is replaced by a new
one. Values are limited to 32 KiB each.

Limits and errors:

- Inputs: each PDF or picture at most 100 MiB, options JSON at most 1 MiB,
  page lists at most 10,000 entries; more gives `resource_limit`.
- `split_pdf` refuses more than 1,000 pages, and `images_to_pdf` more than
  1,000 pictures, a picture set over 200 MiB, a picture over 50 million pixels
  or a PDF over 200 MiB (checked from the picture headers before decoding), all
  with `resource_limit`.
- Bad input gives `invalid_input`: not a PDF, bad JSON or options, an empty
  selection, page 0 or past the end, a repeated page in `order`, deleting every
  page, bad degrees, position or size, a negative margin.
- Write operations refuse files protected against opening or against changes
  (owner password only) with `password_protected`; `get_metadata` reads any
  file that opens without a password.
- A damaged PDF gives `malformed_container`.

### Page text, page images and region mapping

The Node and browser builds export `page_text(pdf, options_json)`,
`page_images(pdf, options_json)`, `page_image(pdf, options_json)` and
`map_page_region(options_json)`; the worker offers the same as `pageText`,
`pageImages`, `pageImage` (input `{ pdf, optionsJson }`) and `mapPageRegion`
(input `{ optionsJson }`). Result shapes are typed in `worker.d.ts`
(`PageTextResult`, `PageImagesResult`, `PageImageResult`,
`MapPageRegionResult`). Pages here are **zero-based** (`pageIndexes`,
`pageIndex`), like redaction areas; unknown option keys are refused.

| Export | Options | Returns |
| --- | --- | --- |
| `page_text` | `pageIndexes` (default all, at most 2,000), `regions`: up to 800 `{ pageIndex, left, top, width, height }` in displayed-page percent on those pages, `phrases`: up to 200 `{ pageIndex, text }` to find on those pages | `{ pageCount, pages, regions, phrases }`; each page has `page` (box in points, rotation, displayed size), `failure`, `text`, `hasVisibleText`, `imageOnly`, `needsRecognition`, `reason`, `hasCommentText`, `empty`, `visibleImages` and `leftOut` counts (`invisible`, `clipped`, `covered`, `outsidePage`, `unmapped`); each region its visible `text`, `glyphCount`, `hiddenGlyphCount`; each phrase its `places` |
| `page_images` | `pageIndexes` (default all, at most 2,000 pages and 1,000 images), `maxPixels` (default 50,000,000, at most 100,000,000), `maxImageBytes` (default 32 MiB, at most 64 MiB) | `{ pageCount, pages }`; each page has `page`, `failure`, `hasVisibleText`, `needsRecognition`, `reason`, `hasCommentText`, `imageAvailable`, `empty`, `images` and `leftOutImages`; each image its pixel size, `matrix`, `points` and `percent` placement, `status` (`ok`, `unreadable`, `too_large`), `reason`, `format`, `mimeType`, `drawRefusal` |
| `page_image` | `pageIndex`, `imageIndex` (from `page_images`), `maxPixels`, `maxImageBytes` | `{ pageIndex, page, image, bytes }`; `bytes` is JPEG or PNG when `image.status` is `ok`, otherwise `null` |
| `map_page_region` | `page` (`{ box, rotation }`), optional `image` (`{ matrix, pixelWidth, pixelHeight }`; the objects `page_images` returns may be passed as they are), `from`: `percent`, `points` or `pixels`, and `region` in that system | `{ percent, points, pixels }`; `pixels` is `null` without an image, or when the region misses it or has no width or height |

#### What counts as visible

Text is read with the same font decoding as redaction, and only what a reader
sees is returned. Each letter is judged by the part where every letter has ink:
a strip from its baseline to 0.4 font sizes above it, without the outer fifth on
each side (two fifths for thin letters such as `l` or a full stop). So a bar
that just covers the ink of a word hides it. The strip follows turned text. When
the font gives the outline of the letter, the engine takes the middle of the
outline's own box instead, and in vertical writing the middle of the letter's
cell.

The engine works out how much of that part lies inside every clipping path at
once and under nothing painted later. "Painted later" means fills, lines,
pictures, forms and comments, with their real outlines, all together.

- **Hidden:** less than a fifth of the strip can be seen, or less than a tenth of
  the middle of the outline. The letter is left out and counted in `leftOut`
  (`clipped`, `covered` or, off the page, `outsidePage`).
- **Shown:** at least that much can be seen for certain.
- **Unclear:** it depends on something the engine does not know exactly. One
  unclear letter makes the whole page unreadable: `text` is empty and the
  reason is `visibility_unclear`. Spaces never do this.

When the strip is covered but the part above it, up to 0.6 font sizes, can still
be seen, a capital, a digit or a letter such as `d` or `t` is unclear: the engine
does not know how high the font's letters are.

A line that is cut off at the bottom, for example in a table cell, is judged by
its small letters. It is read as long as they show, up to about 0.45 font sizes
above the baseline. Once they are cut away, the whole line is left out, capitals
and digits too. Many letters of Arabic, Syriac, Mandaic, N'Ko and Thaana are
lower, so these scripts are read only up to about 0.25 font sizes; numbers and
Latin words in the same line follow the first limit. The border of the cell never makes such a line unclear.

What is painted on top may let light through. A highlighter does, a black box
does not. At most 10% light hides a letter, more than 30% shows it, and
anything between is unclear. Under pictures with masks, the light is worked out
at each sample of the masks, and its average over each small part of the letter
counts. Patterns, shadings, unusual blend modes, masks the engine cannot read
and layers whose state it cannot tell are unclear too.

A layer is off when the document says so, or when a viewer turns it off by the
document's `/AS` rules. Not every viewer follows these rules. So a layer that
only they turn on is one whose state the engine cannot tell. When such a layer
lies behind a letter that would stand out only with it, or only without it, the
letter is unclear. A letter on a pattern or a picture counts as standing out.

These letters are hidden as well, and counted as `invisible`: text drawn
invisibly or fully transparent, letters under 1 pt, layers that a viewer
switches off, and letters in the colour of what is directly behind them, such
as white on the white page or black on a black box.

Region queries count every letter in `glyphCount`, hidden or not. They still do
on a `visibility_unclear` page, with empty `text` and no `failure`.

#### Why a page cannot be read

`needsRecognition: true` means that `text` is not all there is to read. Then,
and only then, the page has a `reason`. The first one that applies counts, and
`page_text` and `page_images` give the same one, with one exception: when the
text of the requested `regions` takes a page over its text limit, `page_text`
answers `too_complex` for it and `page_images` does not. Ask again with fewer
regions.

| `reason` | When | Sentence for people |
| --- | --- | --- |
| `damaged` | The page's data is broken or cut off | This page is damaged. |
| `too_complex` | Past a limit on size, memory or time | This page is too large or too complex to read. |
| `unsupported` | Uses something the engine does not know | This page uses a format that cannot be read. |
| `visibility_unclear` | The engine cannot tell what a reader sees | It is not certain what a reader sees on this page. |
| `scan` | Pictures cover at least a quarter of the page | This page is a scan or a picture. |
| `unknown_letters` | The font does not say which letters it shows, for all of the text or for a good part of it | The font on this page does not say which letters it shows. |
| `no_text` | Shapes, small pictures or comments only | This page has no text of its own. |

The first four also set `failure`, with the engine error code and a `kind`:
`damaged` gives `unreadable`, `too_complex` gives `too_large`, and the other
two give `unsupported`. Only that page is refused; the other pages are still
read. Problems with the whole document (not a PDF, a password, too many pages)
fail the call as usual.

A page with the reason `scan` can still have `text`, for example a scan with a
typed header. So can one with `unknown_letters`: a page with readable text gets
that reason when at least 20 of its letters, and at least a fifth of them, are
unknown. The `text` is what can be read. With `imageAvailable: false` no picture on the page can be
returned, so never treat such a page as blank or finished. `empty` is true only
for a page that draws nothing visible.

`hasCommentText` is true when a comment or form field that a reader can see has
text. The engine does not read that text; it only says that it is there. On a
page that is `damaged`, `too_complex` or `unsupported` it is always false.

#### Finding a phrase

`phrases` takes up to 200 `{ pageIndex, text }` entries of 1 to 500 characters,
on the pages being read. Each gets one entry in the answer's `phrases`, in the
same order: `{ index, pageIndex, reason, places }`. `places` is empty when the
phrase is not in the page's visible text. `reason` is the page's reason: when
it is set, the phrase may still be on the page, in a part that was not read.

```js
const { phrases } = await worker.pageText({
  pdf,
  optionsJson: JSON.stringify({
    pageIndexes: [0],
    phrases: [{ pageIndex: 0, text: "Jane Doe" }],
  }),
});
// With a reason, a part of the page was not searched: a scan, for example, can
// show the name once more. Do not present such a page as fully redacted.
const notFullySearched = phrases.filter(({ reason }) => reason !== null);
if (notFullySearched.length > 0) {
  throw new Error("Some pages could not be searched completely. Check them by eye.");
}
const areas = phrases.flatMap(({ pageIndex, places }) =>
  places.flatMap(({ lines }) =>
    lines.map(({ redactArea }) => ({ pageIndex, ...redactArea })),
  ),
);
const { pdf: redacted, warnings } = await worker.redactPdfWithReport({
  pdf,
  areasJson: JSON.stringify(areas),
});
```

- The search uses the same case and finds whole words only. Whole words do not
  apply to scripts without spaces.
- Any run of spaces or line breaks equals one space, and a hyphen at the end of
  a line may be skipped. Ligatures, curly quotes and long dashes equal their
  plain forms.
- Each place has one entry in `lines` for each line it runs over. `area` is the
  box around the full letters: use it to show the phrase. `redactArea` is a thin
  strip through the letters: use it to redact. Redacting `area` can also remove
  letters from the lines above and below. The strip says where to redact, not
  what will be black: the bar on the page is as high as the line.
- More than 2,000 lines in one answer fail the call with `resource_limit`. The
  list is never shortened silently.

#### Pictures

Pictures come from image XObjects (also inside Form XObjects) and inline
images. JPEG data is passed through unchanged; Flate, ASCII hex, ASCII 85,
run-length and unfiltered samples in gray, RGB, CMYK, ICC-based, calibrated or
indexed colour, and 1-bit masks, are returned as PNG. CMYK becomes RGB by the
plain formula, and masks are not applied (`hasMask`). JBIG2, JPEG 2000, CCITT,
LZW and Crypt data, Lab, Separation, DeviceN and Pattern colour, JPEG with a
non-default `/Decode` and damaged data give `unreadable` with a `reason`; a
picture over the pixel or byte limit gives `too_large`. `maxImageBytes` holds for
the returned bytes and for the decoded samples: an A4 page at 300 dpi in raw CMYK
has 35 MB of them, more than the default. Neither carries bytes.
The engine has no renderer: a page whose content is not one picture cannot be
returned as a whole-page picture.

A picture that is clipped away, on a switched-off layer or almost transparent
(3% opacity or less, together with the groups it is drawn in) is not listed, only
counted in `leftOutImages`.

A picture is handed over only when a reader can see all of it, a strip of up to
1 pt aside. The engine cannot cut a hidden part out, so a picture that is partly
cut away or painted over is `unreadable` with the reason `partly_hidden`, and
one the engine cannot judge with `visibility_unclear`. A picture's own mask does
not count: `hasMask` is set and the picture is returned without the mask. A
`visibility_unclear` page still lists its pictures. A page that is `damaged`,
`too_complex` or `unsupported` lists none.

`drawRefusal` is for hosts that draw the page with a viewer library. Such a
library often reports no error for a broken scan and draws a white, black or
half page instead. `null` means that a viewer can draw the picture completely.
Otherwise it is `damaged` (data is missing or cut off), `too_complex` (past a
size limit, such as 50 million pixels) or `unsupported` (an unknown format): do
not draw the page. It does not depend on `status`. A JBIG2 scan, for example,
is `unreadable`, because the engine cannot return its bytes, but a viewer can
draw it.

#### Known limits

- Text over a picture, pattern or shading counts as shown, even in the same
  colour.
- Damage that still decodes cannot be noticed in fax, LZW, JBIG2 or JPEG 2000
  data. `drawRefusal` is then `null`, and the picture shows what a viewer shows.
- A JPEG without its end marker is refused, even if little is missing. Pictures
  over 50 million pixels get a `drawRefusal`, for example A3 at 600 dpi.
- A font that is not inside the file is drawn by a viewer with a stand-in, which
  the engine does not see.
- A page with a side over 1,000,000 points, or with a font or filter name of
  more than 1,024 bytes, is `too_complex`. So is a page that draws the same form,
  font or layer list so often that reading it again adds up to too much work,
  and one with very large masks over much of its text.
- A font program that unpacks to more than 64 MiB, or that is packed in anything
  but one Flate filter, is not opened. The letters then have the size that the
  PDF gives them, as in fonts of other types. The same holds for the last fonts
  of a page with more than about 250 MB of font programs.
- Page text and pictures can be read on pages whose content is written as
  ASCII 85 or hexadecimal text, Flate data or not, as ReportLab makes them.
  Redaction takes such pages too.
- The scan formats were checked with made-up files written by common encoders,
  not with files from a real scanner.

`@samarthmn/dockosha-provider-docyantra` adapts both engines to DocKosha's
provider contract. DocKosha declares DocYantra as a mandatory direct `0.0.31`
dependency; there is no provider-selection environment variable or fallback.
Its `createPdfTools(engine)` wraps a PDF worker's page tools, stamps, metadata
and images to PDF as `(input, options) => Promise<…>` functions; each returns
`{ ok: true, … }` or a failure in the provider's engine-error shape (stamps
report the `watermark` operation, page tools and metadata `merge`, and images
to PDF `conversion`).

```js
const pdf = require("@samarthmn/doc-yantra");
const output = pdf.text_to_pdf("hello from DocYantra");
```

### Redaction

`redact_pdf(pdf, areas_json)` returns the redacted PDF and
`redact_pdf_with_report(pdf, areas_json)` returns `{ pdf, pageCount, warnings }`;
the worker offers them as `redactPdf` and `redactPdfWithReport` (input
`{ pdf, areasJson }`). `areas_json` is an array of at most 800
`{ pageIndex, left, top, width, height }` objects: `pageIndex` counts from 0
and the other four are percentages of the page as it is displayed.

Redaction removes what is drawn under each area from the page itself, not
just covers it. The page is read into a list of what it draws, the removed
parts are taken out, and the page is written again from what is left. Pages
without an area keep their content; only the character codes in it can change,
when a font is written again.

#### What an area removes

- **Text** goes letter by letter. A letter goes when its box meets an area,
  also when it is clipped away or outside the page, or when its middle lies in
  an area that crosses its line. Accents, blanks and marks for emphasis go with
  the letters they belong to. So does text that nobody could see before and
  that would show up, such as text under a picture that is removed.
- **Pictures** go as a whole when any part of them is in an area. One that has
  text on it leaves a plain grey box, so that the text can still be read. When
  the same picture is drawn in another place too, such as the background of
  slides, it stays there if the areas were for text on it and a reader sees all
  of the same part there, with nothing but letters over it. Otherwise the file is
  refused, also when the picture has transparent parts, such as a PNG logo.
- **Lines, shapes and shadings** go when their outline runs through an area or
  lies in it. A background or border that surrounds an area stays, and so do
  plain boxes and rules that an area only cuts; those end where the area
  starts. Underlines and highlights of removed words are cut back.
- **Forms (reused drawings)** are read like the page. A small one that cannot be
  read goes as a whole.
- **Comments, links and form fields** go when they are in an area, with their
  pop-ups and replies. So do highlights and other marks on text in an area.

A redacted page also loses all text and drawings that are clipped away or
outside the page, wherever they are, and invisible text that repeats the removed
text. The invisible recognised text of a scan goes with its picture and stays
with it. Marks that programs put around text (marked content) are dropped,
except layers and replacement texts of letters that all stay.

Removed text on one line gets **one black bar**, whatever the number of words
or requested boxes. Kept text or a gap of more than three font sizes starts a
new one. A bar ends at the kept text beside it, or at the next half font size
when there is none near, and has about the height of the line. A requested box
is drawn instead when it holds the bar, and as well when it reaches well beyond
it or has something other than text in it. Text on a curve gets the requested
box only. Do not expect the black shapes to have the size of the areas.

**Fonts** that draw fewer letters than before are written again with the
letters that are left, and so are other copies of the same font. Their
character codes change, except in a font where only the codes tell the text.
All other fonts stay as they are.

#### What is always removed

Redaction also removes hidden document data from the whole file, wherever the
areas are:

- the document information (title, author, subject, keywords and the other
  properties) and every XMP metadata packet;
- attached files: the file list, `/AF` file associations and file-attachment
  comments, with their pop-ups and replies;
- bookmarks (the outline);
- named destinations; links and actions that used a name now point at their
  page directly;
- page labels;
- page thumbnails;
- private application data (`/PieceInfo`);
- accessibility tags (the structure tree);
- scripts, and actions that run by themselves, such as when the file is opened
  or a field changes: form fields no longer calculate or check their values.
  The page that a file opens at stays;
- XFA form data; the form fields themselves stay;
- page templates and pages that the page tree does not list.

The file is then built again from its pages. The file identifier, catalog and
page entries that are not known, article threads, digital signature
permissions, objects that no page uses, and earlier versions of an incremental
file are not carried over. A layer whose name resembles the removed text gets
another name. Any digital signature in the file is no longer valid.

#### Checks before the result is returned

Redaction reloads its output and checks it. A second reader compares it with
the source, knowing the areas only. It refuses letters that should be gone,
letters that are missing, moved or changed without a warning, content and black
shapes that stand for nothing, and fonts that list letters nobody draws. Pages
without an area are compared too when one of their fonts was written again.

None of the data above may be left, and no string or stream outside the page
content may hold a redacted text of four or more characters, written in UTF-8,
UTF-16 or PDFDocEncoding; a compressed stream is searched both as stored and as
decoded, PNG and TIFF predictors included. A stream outside the page content
that the check cannot decode refuses the file, except picture data (JPEG, JPEG
2000, JBIG2 and CCITT fax), which decodes to pixels, not text. So does a
stream that stores anything its filters do not read, other than white space:
bytes after the end of its data, or bytes other than hex digits in ASCIIHex
data. Redacted texts are the words of the removed glyphs, as far as their
fonts name them, and the text of removed comments and form fields. Page
content (each page's drawing, its fonts and pictures, and the look of kept
comments and fields) is not searched, so the same words may still show where
they were not redacted. Dates and pictures are not searched.

#### Warnings

Each warning is `{ code, page, kind, message }`. Branch on `code` and `kind`,
never on `message`. No message quotes removed text. Codes may be added in later
versions: treat one you do not know as one that a person should look at.

These are about a page, and a person should look at it:

| Code | Kind | Meaning |
| --- | --- | --- |
| `over_redaction` | `text`, `inline_image`, `image_xobject`, `form_xobject`, `vector_path`, `shading`, `annotation` or `widget` | More was removed than the areas cover: letters that reach beyond an area, or a whole object of this kind |
| `covered_text_kept` | `text` | A black area covers text that was not removed. It cannot be seen, but it can still be copied |
| `possible_copy_kept` | `annotation` | A link or note that stays resembles the removed text |
| `possible_copy_kept` | `widget` | A form field that stays resembles the removed text |
| `possible_copy_kept` | `image_xobject` | A removed picture can still be seen in another place; `page` is the page it was removed from |
| `possible_copy_kept` | `document` | Some removed text could not be read, so links, form fields and notes were not compared with it. `page` is `0` |

This one is for information:

| Code | Kind | Meaning |
| --- | --- | --- |
| `hidden_text_removed` | `text` | Text that nobody could see was removed from a page with an area: it was clipped away, outside the page, invisible or under something |

Each kind of document data that was removed adds one warning with kind
`document` and page `0`, also for information:

| Code | Removed |
| --- | --- |
| `document_info_removed` | document information |
| `xmp_metadata_removed` | XMP metadata |
| `attachments_removed` | attached files |
| `bookmarks_removed` | bookmarks |
| `named_destinations_removed` | named destinations |
| `page_labels_removed` | page labels |
| `thumbnails_removed` | page thumbnails |
| `piece_info_removed` | private application data |
| `tags_removed` | accessibility tags |
| `scripts_removed` | scripts and actions that run by themselves |
| `form_data_removed` | XFA form data |
| `hidden_pages_removed` | page templates and pages outside the page tree |

Codes are at most 64 characters and messages at most 512. A report holds at
most 1,024 warnings: past the limit, `over_redaction` warnings are dropped
first and those about the document last.

#### Refusals

Redaction refuses a file instead of returning one that it is not sure of. The
error has a `code` and sometimes a `detail`:

| Code | Detail | Meaning |
| --- | --- | --- |
| `invalid_input` | | The areas are missing, not valid, or on a page that is not there |
| `malformed_container` | | The file is damaged, or its structure leads in a circle |
| `password_protected` | | The file has a protection that cannot be read |
| `resource_limit` | | The file is too large, or has too much in it |
| `unsupported_feature` | `font_not_reducible` | A font of the text that stays cannot be written again |
| `unsupported_feature` | `audit_letters`, `audit_content`, `audit_bars` or `audit_fonts` | The check of the output found something that does not fit |
| `unsupported_feature` | | Anything else that cannot be redacted safely; the message says what |

Cases of the last kind that ordinary files can have:

- a PDF portfolio (`/Collection`), whose content is the attached files that
  redaction removes;
- files that need a password to open. One that is only protected against changes
  is redacted, and the result has no protection;
- text in an area that is used as a mask or as a clip for something else;
- a soft mask, or a form that cannot be read, over much of the page that
  reaches an area;
- something in an area that may hide text under it, when the engine cannot tell
  whether removing it would show that text;
- a picture in an area that is drawn in another place too, as described above;
- a form field in an area that has another box outside the areas;
- a removed text of four or more characters that is still in a link, a form
  field, a note or other data that stays, letter for letter;
- page content in a format that redaction does not read (LZW, or packed with a
  predictor). Plain and Flate content is read, also when it is written as ASCII
  85 or hexadecimal text.

## Safety and limits

Malformed, unsupported, encrypted, or oversized inputs fail closed with a
recoverable `unsupported:*` error. Every export that opens a PDF first looks at
its cross-reference sections and stream lengths: a file whose structure leads in
a circle, or whose sections cannot be read, fails with `malformed_container`
before it is parsed. A WebAssembly panic/trap is not recoverable;
validate input sizes before passing untrusted bytes to the synchronous exports.
Worker APIs isolate the engine and expose structured failures.

## Maintainer release preparation

Versions remain lockstep on the `0.0.x` line and published versions are
immutable. The default release preparation is side-effect-free. Once the exact
candidate commit is reviewed, `--publish` pushes its version tag. The tag starts
the release workflow, which uses npm trusted publishing (no stored npm token) to
publish the four packages to npmjs.com and creates the GitHub release. Its
`verify` job runs every check, rebuilds the adapter and test-installs the
release downloads without publish rights; only the `publish` job after it, which
installs nothing but the pinned npm and runs only the repository's own scripts,
can publish. The packages go live as soon as that job publishes them; the
workflow log prints each live package with its tarball integrity.

```bash
node scripts/package-audit.mjs
node --test tests/smoke/*.test.mjs
scripts/release.sh --publish
```

See [`SECURITY.md`](SECURITY.md),
[`SUPPORT.md`](SUPPORT.md), and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
