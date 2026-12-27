# @samarthmn/doc-yantra

DocYantra's PDF engine, compiled from Rust to WebAssembly. It runs inside your
application: there is no conversion server, and no native pdfium, LibreOffice or
Chromium.

- Merge PDFs, with an optional watermark
- Watermark a PDF
- Redact areas of a PDF. The content underneath is removed, not covered by a box,
  and so is the hidden document data that could hold a copy of it (document
  information, XMP metadata, attachments, bookmarks, named destinations, page
  labels, thumbnails, private application data, accessibility tags, scripts, XFA
  form data and hidden pages). Files that cannot be redacted safely are refused
- Count pages and validate a PDF
- Make a PDF from plain text, Markdown or CSV

Malformed, encrypted, unsupported or oversized input fails closed with an
error instead of producing a wrong PDF.

## Install

```bash
npm install @samarthmn/doc-yantra
```

The package is public on npmjs.com; no token or registry setting is needed.
Pin the exact version. Releases stay on `0.0.x`, where `^0.0.n` matches only
`0.0.n`, and every DocYantra package you use must be on the same version.
Office documents need [`@samarthmn/doc-yantra-office`](https://www.npmjs.com/package/@samarthmn/doc-yantra-office).

## Use

Node (CommonJS):

```js
const pdf = require("@samarthmn/doc-yantra");

const bytes = pdf.text_to_pdf("Hello from DocYantra");
console.log(pdf.page_count(bytes)); // 1
console.log(pdf.validate_pdf(bytes)); // {"pageCount":1,"version":"1.7","encrypted":false}
```

For untrusted or large input on a server, use the worker API. It runs the
engine in a worker thread with deadlines, size limits and typed errors:

```js
const { createPdfEngineWorker } = require("@samarthmn/doc-yantra/worker");

const worker = createPdfEngineWorker({ defaultTimeoutMs: 30_000 });
const pages = await worker.pageCount({ pdf: bytes });
await worker.close();
```

Browser (ESM): import `@samarthmn/doc-yantra/web` and await its default export
once to load the WebAssembly, then call the same functions. It fetches
`pdf_core_wasm_bg.wasm` from the package root, so serve that file with your app
or pass its URL to the default export.

## Entry points

| Entry point                                | What it is                                                                                                                                                                             |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `@samarthmn/doc-yantra`                    | Node CommonJS: `merge_pdfs`, `apply_watermark`, `redact_pdf`, `redact_pdf_with_report`, `page_count`, `validate_pdf`, `text_to_pdf`, `markdown_to_pdf`, `csv_to_pdf`, `stamp_page_numbers`, `stamp_bates`, `extract_pages`, `delete_pages`, `reorder_pages`, `rotate_pages`, `split_pdf`, `get_metadata`, `set_metadata`, `images_to_pdf`, `page_text`, `page_images`, `page_image`, `map_page_region`, `register_font`, `version` (options and limits: CONSUMING.md) |
| `@samarthmn/doc-yantra/web`                | The same functions as browser ESM                                                                                                                                                      |
| `@samarthmn/doc-yantra/worker`             | `createPdfEngineWorker()`: the engine in a Node worker thread                                                                                                                          |
| `@samarthmn/doc-yantra/font-provider`      | Exact, hash-checked font loading from caches, the offline font pack or first-party HTTPS assets                                                                                        |
| `@samarthmn/doc-yantra/font-manifest.json` | The font faces the engine can ask for, with their SHA-256 hashes                                                                                                                       |

TypeScript types ship with every entry point.

## Fonts

The package contains no fonts. Merge, redaction, validation and page counting
never load fonts. Text outside the built-in Latin faces needs Unicode faces:

- The worker loads only the exact faces a call uses. It looks in its memory and
  persistent caches, then the installed
  [`@samarthmn/doc-yantra-fonts`](https://www.npmjs.com/package/@samarthmn/doc-yantra-fonts)
  pack, then immutable first-party HTTPS assets, and checks every face against
  its hash.
- The synchronous functions use only faces you registered with
  `register_font(bytes)`. Without one, they fail with a `missing_glyph` error.

Install the font pack at the same version to work fully offline.

## Licence

First-party code is AGPL-3.0-or-later (`LICENSE`). Enterprise licensing needs
a separate signed agreement (`COMMERCIAL-LICENSING.md`). Third-party terms are
in `THIRD_PARTY_NOTICES.md`, `THIRD_PARTY_RUST_LICENSES.txt` and
`NOTICE-ADOBE-CMAP.md`.

Source, issues and the full guides (`CONSUMING.md`, `SELF-HOSTING.md`):
<https://github.com/samarthmn/doc-yantra>.
