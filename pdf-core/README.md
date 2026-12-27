# pdf-core — DocKosha's native PDF engine

AGPL-3.0-or-later Rust engine for every PDF-native operation DocKosha performs.
Replaces the pdf-lib (Node) + PyMuPDF (Python, AGPL) paths inside DocYantra
with one in-process, memory-safe library — no subprocess spawns, no
cross-language hops. First-party code is under AGPL-3.0-or-later;
upstream dependencies retain their own notices (lopdf/pdf-writer: MIT/Apache-2.0;
pdfium: BSD — the AGPL PyMuPDF dependency is gone).

## Scope

**Zone 1 — pure Rust (lopdf + pdf-writer), embeddable anywhere (service, N-API, WASM):**

| Module | Operations |
|---|---|
| `assembly` | merge, split, extract/delete/reorder pages, rotate |
| `watermark` | text/image/hybrid watermarks (single + grid, rotation, opacity) — an exact port of DocYantra's pdf-lib algorithm; page-number / Bates stamping |
| `meta` | page count, validate, page sizes, metadata get/set, compress, encrypt (RC4-128) |
| `generate` | CSV → PDF (paginated tables), Markdown → PDF, text → PDF, images → PDF (PNG, JPEG, WebP, and GIF first frames and TIFF first pages through the shared `image-core` crate) — replaces the Chromium html-to-pdf route for csv/md |
| `redact_pure` | fail-closed redaction: displayed-page percentage rects; the page is written again from what stays, with one black bar for each run of removed text; fonts reduced to the letters still drawn; removal of hidden document data (document information, XMP, attachments, bookmarks, named destinations, page labels, thumbnails, `/PieceInfo`, tags, scripts, XFA, hidden pages); a search for copies of the redacted text and a check of the output against the source by a second reader |
| `page_text` | visible text per page (redaction's font decoding), with what was left out (invisible, clipped, covered, outside the page, unmapped), page box and rotation, recognition flags, whether visible comments or form fields have text (`has_comment_text`), and text inside displayed-percentage regions |
| `page_find` | where a phrase is in a page's visible text: per line, `area` (the full letters, for showing) and `redact_area` (a thin strip, for redacting) |
| `page_reason` | one reason for each page that cannot be read, the same for `page_text` and `page_images` unless the text of requested regions is over the limit |
| `page_images` | embedded pictures per page with pixel size and placement; JPEG passed through, Flate/raw samples as PNG, undecodable formats and partly hidden pictures `unreadable`, limits `too_large`; `draw_refusal` when a viewer cannot draw a picture completely; region mapping between displayed-page percent, PDF points and image pixels |

**Zone 2 — Rust + pdfium (bundled BSD dylib):**

| Module | Operations |
|---|---|
| `raster` | page rendering, thumbnails (PNG/JPEG) |
| `extract` | full/per-page text extraction (rotation-safe), search with match rects |
| `redact` | legacy pdfium redactor retained for native cross-validation of `redact_pure` |
| `forms` | AcroForm field listing, text-field fill, flatten |

**Out of scope:** Office → PDF (see the sibling `office-core` crate) and
arbitrary HTML → PDF (dropped with the retired DocYantra HTTP service — no
Chromium remains in the stack).

## Speed (measured, release build, Apple Silicon)

| Operation | pdf-core | DocYantra today |
|---|---|---|
| CSV → PDF | ~5 ms | ~1–3 s (Chromium) |
| Markdown → PDF | ~4 ms | ~1–3 s (Chromium) |
| Merge | ~5 ms | ~500 ms–2 s (HTTP + pdf-lib) |
| Watermark (grid, 2 lines) | ~6 ms | ~500 ms–2 s (HTTP + pdf-lib) |
| Redact + verify | ~22 ms | ~300 ms–1 s (spawn python3 + PyMuPDF) |
| Thumbnail 480px | ~20 ms | n/a (client-side only today) |
| Text extraction | ~50 ms | n/a |

## Usage

```rust
use pdf_core::{assembly, watermark::{self, WatermarkSpec, Pattern}};

let merged = assembly::merge(&[&doc_a, &doc_b])?;
let stamped = watermark::apply_watermark(&merged, &WatermarkSpec {
    pattern: Pattern::Grid,
    rotation_deg: -40.0,
    lines: vec!["CONFIDENTIAL".into(), "viewer@example.com".into()],
    ..WatermarkSpec::default()
})?;
```

CLI (`cargo build --release`, binary at `target/release/pdfcore`):

```
pdfcore csv data.csv -o out.pdf
pdfcore watermark in.pdf -o out.pdf -l CONFIDENTIAL -l user@x.com
pdfcore redact in.pdf -o out.pdf --page 0 --left 5 --top 2 --width 60 --height 12
pdfcore thumb in.pdf -o page0.png --width 480
```

## Setup

```
PDFIUM_SHA256_LINUX_X64=<reviewed-sha256> ./scripts/fetch-pdfium.sh
cargo test                  # 162 tests (includes regressions from an adversarial audit)
```

pdfium resolution order: `PDFIUM_DYNAMIC_LIB_PATH` env var → crate-local
`pdfium/lib/` → system library.

Use the checksum variable matching the host (`PDFIUM_SHA256_MAC_ARM64`,
`PDFIUM_SHA256_MAC_X64`, `PDFIUM_SHA256_LINUX_ARM64`, or
`PDFIUM_SHA256_LINUX_X64`). Obtain the SHA-256 for the exact build-7763 release
asset through a trusted channel; the fetch script refuses unverified downloads.

## Design notes & known limitations

- **pdfium is not thread-safe** (pdfium-render's `thread_safe` feature only
  adds Send/Sync markers — it does not lock). All pdfium work goes through
  `crate::pdfium::lock()`, a process-wide mutex whose handle lifetime-bounds
  every document borrowed from it. Zone 1 modules are lock-free and fully
  parallel; Zone 2 operations serialize per process.
- **Pure redaction writes the page again:** the content of a redacted page and
  its forms is read into a list of what it draws (`redact_ir`), what lies under
  the areas is taken out (`redact_select`), and the page is written from the rest
  with a few plain operators (`redact_write`). The writer never sees what was
  removed. Letters go one by one, judged by their outline where the font has one;
  pictures go as a whole; paths, shadings and clips by their outline. Accents,
  blanks, emphasis marks, underlines and highlights go with their letters. Forms
  that are clear of every area stay byte for byte.
- **One bar for each run (`redact_bars`):** removed text on a line gets one
  black bar that ends at the kept neighbours or on the next half font size. A
  requested box is drawn when a bar does not stand for it. Bars therefore differ
  from the areas in size, and there can be fewer of them.
- **Fonts keep the letters that are drawn (`redact_fonts`):** a font that draws
  fewer codes than before, and other copies of it, get a new program, widths and
  ToUnicode table for the drawn codes, numbered by first use. TrueType, Type 1,
  CFF and Type 3 fonts keep their kind. Strings on other pages that use such a
  font get the new codes, and their text and places are compared. Other fonts
  stay byte for byte. A simple TrueType font without an encoding and a ToUnicode
  table keeps its codes, since only these tell its text, if they are characters
  and do not just count the letters. A font that has to be written again and
  cannot be refuses the file with the detail `font_not_reducible`.
- **Pure redaction always removes hidden document data:** the trailer `/Info`
  dictionary, every XMP `/Metadata` stream, embedded files (`/EmbeddedFiles`,
  `/AF`, `/EF`, `/RF`) and file-attachment annotations with their pop-ups and
  replies, outlines, named destinations (`/Dests`; links and GoTo actions that
  named one are rewritten to the explicit destination first), `/PageLabels`,
  page `/Thumb` images, `/PieceInfo`, the structure tree, scripts and `/AA`
  actions, XFA, and page templates and pages outside the page tree. Each
  carrier type removed adds one warning with kind `document` and page 0:
  `document_info_removed`, `xmp_metadata_removed`, `attachments_removed`,
  `bookmarks_removed`, `named_destinations_removed`, `page_labels_removed`,
  `thumbnails_removed`, `piece_info_removed`, `tags_removed`,
  `scripts_removed`, `form_data_removed`, `hidden_pages_removed`. The file is
  then built again from its pages (`redact_rebuild`), without the file
  identifier, unknown catalog and page entries, and objects that no page needs.
  Portfolios (`/Collection`) return `Unsupported`.
- **Page warnings:** `over_redaction` (more was removed than the areas cover,
  with the kind of object), `hidden_text_removed` (text that nobody could see),
  `covered_text_kept` (black covers text that stays) and `possible_copy_kept`
  (a link, note, field or picture that stays may show what was removed, or could
  not be compared). Reports hold at most `MAX_REDACTION_WARNINGS` (1,024)
  warnings; extra `over_redaction` warnings are dropped first and those about
  the document last.
- **Pure redaction searches for copies (`redact_copies`):** the removed glyphs
  are spelled through their fonts (ToUnicode, CMap, encoding and glyph names)
  into runs of redacted text, joined with the text of removed annotations and
  field values. Verification refuses the output if any carrier above remains, or
  if a redacted text of four or more characters appears, in UTF-8, UTF-16 or
  PDFDocEncoding, in a string or decoded stream outside the page content
  (content streams, resources, appearance streams and `/DR` are page content;
  images, image-codec streams and date strings are skipped). Flate and LZW
  streams are decoded with their PNG or TIFF predictors; damaged data is an
  error, and a stream outside the page content that cannot be decoded refuses
  the output. Each such stream is searched as stored and as decoded, and
  stored bytes its filters do not read, other than white space (bytes after a
  filter's end marker, or anything but hex digits before an ASCIIHex `>`),
  count as a stream that cannot be decoded; the Flate checksum is not checked.
  Links, notes and fields that only resemble the removed text are reported, and
  layers that do get another name.
- **A second reader checks every redacted file (`redact_audit`):** it gets the
  source, the output, the areas and the warnings, reads both files with the
  reader of `page_text`, and works out for itself what has to be gone. It refuses
  the output with the detail `audit_letters`, `audit_content`, `audit_bars` or
  `audit_fonts`.
- **Pure redaction fails closed:** unresolved content, geometry, fonts, or
  malformed streams return `Unsupported`, and work past a limit
  `Unsupported` or `ResourceLimit`. Rare layouts are refused rather than guessed.
  Page content may be plain or Flate data, also written as ASCII 85 or
  hexadecimal text. Type3 and non-Identity CMaps have bounded validated support.
  What is refused, and how callers see it, is in
  [`CONSUMING.md`](../CONSUMING.md#refusals). The native legacy pdfium redactor
  is a separate cross-validation implementation.
- **Files are looked at before they are parsed (`pdf_load`):** a file whose
  cross-reference sections or stream lengths lead in a circle, or cannot be
  read, is refused as malformed by every Zone 1 function that opens a PDF.
- **Page text returns only what a reader sees:** a letter is judged by the
  strip above its baseline in which every letter has ink (0 to 0.4 font sizes),
  or by the middle of its outline's box when the font gives the outline. It is
  left out when less than a fifth of that strip, or a tenth of that middle, can
  be seen, inside every clip at once and under everything painted later (fills,
  lines, pictures, forms and comments). A line that is cut off at the bottom is
  read as long as its small letters show, and left out as a whole after that.
  Letters of Arabic, Syriac, Mandaic, N'Ko and Thaana are lower and are left
  out earlier. A letter is also left out when it is invisible, under 1 pt, on a
  switched-off layer, or in the colour of what is directly behind it. When the
  engine cannot tell (patterns, shadings, unusual blend modes, unreadable
  masks, layers whose state is not clear), the page gives no text and the
  reason `visibility_unclear`; the other pages are still read.
- **Each page that needs recognition has one reason,** the first that applies:

  | Reason | When | Sentence for people |
  |---|---|---|
  | `damaged` | The page's data is broken or cut off | This page is damaged. |
  | `too_complex` | Past a limit on size, memory or time | This page is too large or too complex to read. |
  | `unsupported` | Uses something the engine does not know | This page uses a format that cannot be read. |
  | `visibility_unclear` | The engine cannot tell what a reader sees | It is not certain what a reader sees on this page. |
  | `scan` | Pictures cover at least a quarter of the page | This page is a scan or a picture. |
  | `unknown_letters` | The font does not say which letters it shows, for all of the text or for at least 20 letters and a fifth of them | The font on this page does not say which letters it shows. |
  | `no_text` | Shapes, small pictures or comments only | This page has no text of its own. |

- **Known limits of page text and pictures:** text over a picture, pattern or
  shading counts as shown, even in the same colour. Comment and form-field text
  is reported (`has_comment_text`) but not read. A partly hidden picture is
  refused, not cut; a picture's own mask is not applied. Damage that still
  decodes cannot be noticed in fax, LZW, JBIG2 or JPEG 2000 data. A JPEG without
  its end marker is refused, and a picture over 50 million pixels has a
  `draw_refusal`. Options, results and the full rules are in
  [`CONSUMING.md`](../CONSUMING.md#page-text-page-images-and-region-mapping).
- **Redaction leak workaround:** the bundled pdfium segfaults destroying
  removed text objects, so their tiny handles are deliberately leaked
  (`mem::forget`, ~1.2KB per removed object, process-lifetime, bounded).
- **Encrypted PDFs are refused** by `compress()`/`set_metadata()` (lopdf
  would silently strip or corrupt them); `validate()` detects `/Encrypt`
  including owner-locked (empty user password) documents. Metadata is
  written spec-compliantly (ASCII literal or UTF-16BE with BOM) and read
  with PDFDocEncoding fallback; files with trailing garbage after `%%EOF`
  are tolerated.
- **Fonts:** standard-14 (Helvetica/Courier) with AFM metrics; text encodes
  to WinAnsi (non-Latin-1 chars become `?`). Full Unicode needs embedded-font
  support (deferred).
- **`generate::images_to_pdf` embeds raw RGB** (no Flate) to avoid a deflate
  dependency — large photos produce large PDFs. Switch to FlateDecode when a
  deflate crate is added. GIF and TIFF go through `image-core` (DK-22): a
  header over 50,000,000 pixels is refused with `resource_limit` before any
  pixel memory is reserved, a kind outside its list (tiled or floating-point
  TIFF, old-style JPEG, BigTIFF, Group 3 fax) with `unsupported_feature`
  naming the kind, and broken bytes with `invalid_input`. CMYK becomes RGB by
  the plain formula, without colour management. `images_to_pdf` is not
  exported by the wasm package yet.
- **Encryption** is RC4-128 (what lopdf 0.42 writes today); AES-256 deferred.
- Merge drops bookmarks/outlines (v1).

## WebAssembly package (Zone 1 in the Next.js app)

`wasm/` wraps Zone 1 for Node via wasm-bindgen. The watermark entry points
accept the **same JSON payload** DocKosha sends to DocYantra's
`/docyantra/pdf/merge`, so the app switches engines without reshaping data.

```bash
cd wasm && ./build.sh
```

The build script generates both Node and browser targets with pinned
wasm-pack 0.15.0, stamps the package contract, and leaves the publishable output
under `wasm/pkg`.

The output (`wasm/pkg`, ~8.4 MB `.wasm`, 3.3 MB packed) is published as
`@samarthmn/doc-yantra`, pinned exactly by the app, and listed in
`serverExternalPackages` in `next.config.ts` so Vercel file-traces the
binary into each function. **`wasm/pkg` must be committed** — Vercel builds
don't have a Rust toolchain. Rebuild + re-commit after changing Rust code.

Wired in the app; every operation is in-process and failures are terminal
(the DocYantra HTTP service is retired):
- `src/server/pdfCoreWasm.ts` — adapter (lazy load, never throws)
- `src/server/watermarkService.ts` — merge + watermark (all download routes)
- `src/server/conversionService.ts` — csv/md conversion (no more Chromium)

Feature flags: the crate's `pdfium` feature (default on) gates Zone 2;
wasm builds use `--no-default-features --features wasm` (also disables
lopdf's rayon, which cannot run threads in wasm).

## Not supported

Complex-script/RTL shaping (embedded CID fonts are supported; shaping fails
closed) · AES-256 encryption · linearization · attachment and bookmark
editing · an annotations API · OCR · PAdES signing.
