# @samarthmn/doc-yantra-office

DocYantra's Office engine, compiled from Rust to WebAssembly. It turns DOCX,
PPTX and XLSX files into PDF inside your application, with no LibreOffice,
Chromium or conversion server.

The engine profiles each document first. A document that uses features outside
its supported envelope fails closed with typed reasons instead of being
converted badly.

## Install

```bash
npm install @samarthmn/doc-yantra-office
```

The package is public on npmjs.com; no token or registry setting is needed.
Pin the exact version. Releases stay on `0.0.x`, where `^0.0.n` matches only
`0.0.n`, and every DocYantra package you use must be on the same version.

## Use

Profile a document before converting it:

```js
const { readFile } = require("node:fs/promises");
const { createOfficeEngineWorker } = require("@samarthmn/doc-yantra-office/worker");

const worker = createOfficeEngineWorker();
const bytes = await readFile("report.docx");
const profile = await worker.profile({ bytes, extension: "docx" });
if (!profile.supported) console.log(profile.reasons); // [{ code, detail }, ...]
await worker.close();
```

Conversion needs the fonts the document asks for. Either pass a `fontProvider`
to `createOfficeEngineWorker()` and call `convertOnDemand()`, which fetches only
the requested faces, or use the synchronous functions in this order:

1. `office_font_requests(bytes, extension)` lists the faces the document needs (JSON).
2. `office_register_font(fontBytes)` registers each face you supply.
3. `office_profile(bytes, extension)` reports whether the document is supported (JSON).
4. `office_to_pdf(bytes, extension)` returns the PDF bytes.

DocKosha's adapter,
[`@samarthmn/dockosha-provider-docyantra`](https://www.npmjs.com/package/@samarthmn/dockosha-provider-docyantra),
already wires the worker to an exact, hash-checked font provider.

## Entry points

| Entry point                                       | What it is                                                                                                                        |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| `@samarthmn/doc-yantra-office`                    | Node CommonJS: `office_profile`, `office_to_pdf` (and their `_with_options` forms), `office_font_requests`, `office_register_font`, `register_font`, `version`, plus the font helpers below |
| `@samarthmn/doc-yantra-office/web`                | The same functions as browser ESM; await its default export once to load the WebAssembly                                          |
| `@samarthmn/doc-yantra-office/worker`             | `createOfficeEngineWorker()`: the engine in a Node worker thread, with deadlines, size limits and typed errors                    |
| `@samarthmn/doc-yantra-office/fontsource-provider` | A font provider that downloads faces from the Fontsource catalogue                                                               |
| `@samarthmn/doc-yantra-office/noto-fallback`      | Hash-pinned Noto fallback faces                                                                                                   |

TypeScript types ship with every entry point.

## Fonts

The package contains no fonts, so its WebAssembly stays small. For network-free
conversion, install
[`@samarthmn/doc-yantra-fonts`](https://www.npmjs.com/package/@samarthmn/doc-yantra-fonts)
at the same version and supply its faces through your font provider.

## Licence

First-party code is AGPL-3.0-or-later (`LICENSE`). Enterprise licensing needs
a separate signed agreement (`COMMERCIAL-LICENSING.md`). Third-party terms are
in `THIRD_PARTY_NOTICES.md` and `THIRD_PARTY_RUST_LICENSES.txt`.

Source, issues, the supported envelope and the full guides:
<https://github.com/samarthmn/doc-yantra>.
