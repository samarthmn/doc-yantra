# doc-yantra — DocKosha's native PDF engine (Rust + WebAssembly)

This repo is DocKosha's **PDF engine** and its distributable
**npm package**. It contains:

| Path                                 | What it is                                                                                                                                                                                                                                                                                     |
| ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pdf-core/`                          | The Rust engine: merge, split, extract, delete, reorder and rotate pages, watermark, page-number and Bates stamps, metadata (Info and XMP), CSV/Markdown/text/image → PDF, and pure-Rust redaction (Zone 1), plus pdfium-backed raster/extract/forms and legacy redaction cross-validation (Zone 2, native-only). See [`pdf-core/README.md`](pdf-core/README.md).                      |
| `pdf-core/wasm/`                     | The **`@samarthmn/doc-yantra`** npm package (built output committed at `pdf-core/wasm/pkg`; consumers never need Rust). Two modules: main (Node CJS), `./web` (browser ESM); both expose Zone 1, including fail-closed redaction. Office→PDF is provided by the separate Office package below. |
| `office-core/`                       | The pure-Rust **Office → PDF** engine: DOCX/PPTX/XLSX layout + PDF emission, fail-closed envelope, DocProfile router contract. PowerPoint's 187 preset shapes come from Ecma's ECMA-376 table; column, bar, line, area, pie, doughnut, scatter and column-line combo charts are drawn from their cached values; SmartArt in Word and PowerPoint files is drawn from the drawing Office saves with it; see-through fills, lines and text keep their opacity; GIF and TIFF pictures convert wherever PNG and JPEG do. No LibreOffice/Chromium/pdfium in the conversion path. See [`office-core/README.md`](office-core/README.md). |
| `office-core/wasm/`                  | The **`@samarthmn/doc-yantra-office`** npm package (Node CJS + browser ESM). `office_profile()` / `office_to_pdf()` / `register_font()`. DocKosha routes all office conversions here; envelope misses fail closed (no LibreOffice anywhere).                                                   |
| `packages/dockosha-provider/`        | The **`@samarthmn/dockosha-provider-docyantra`** TypeScript adapter. Its committed `dist/` and exact engine pins release in lockstep with both wasm engines.                                                                                                                                   |
| `packages/doc-yantra-fonts/`         | The optional **`@samarthmn/doc-yantra-fonts`** offline pack. It owns the one canonical copy of all 17 hash-pinned distribution fonts and their licences; neither engine package contains font binaries.                                                                                        |
| `.github/workflows/publish-wasm.yml` | PR/manual readiness checks: rebuilds and audits the four lockstep packages without publishing.                                                                                                                                                                                                 |
| `.github/workflows/publish-npm.yml`  | Tag-triggered publishing of the four packages to npmjs.com (trusted publishing) and GitHub release creation after immutable version and tarball checks. A `verify` job without publish rights runs the checks and builds; only the `publish` job after it can publish.                                                          |
| `tests/`                             | Every test suite and fixture: `node/` (package regression suite), `smoke/` (self-contained package checks), `pdf-core/`, `office-core/`, `text-core/`, `image-core/` and `fidelity/` (Rust integration tests), `failure-list/` (the Office failure list and its `--check`), and `fixtures/` (shared documents, the fidelity corpus and the Office probe files). See [`tests/README.md`](tests/README.md). |

The first-party source and wrapper code is licensed under the AGPL-3.0-or-later
terms in [`LICENSE`](LICENSE). Enterprise licensing is available only through a
separate signed agreement; see [`COMMERCIAL-LICENSING.md`](COMMERCIAL-LICENSING.md).
See
[`SECURITY.md`](SECURITY.md),
[`SUPPORT.md`](SUPPORT.md), and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

> **History note:** the DocYantra HTTP service (NestJS + Gotenberg) has been
> retired and deleted from the DocKosha app repo. These packages are the only
> conversion path; anything the engines cannot prove fails closed.

## Quick start (consume the package)

Deployment and offline use: **[SELF-HOSTING.md](SELF-HOSTING.md)**.
Full API and install guide: **[CONSUMING.md](CONSUMING.md)**. The packages are
public on npmjs.com, so no token or registry setting is needed; consume the
exact release:

```jsonc
// app package.json
"@samarthmn/doc-yantra": "0.0.30",
"@samarthmn/doc-yantra-office": "0.0.30"
```

> Releases stay on the **0.0.x** line. On `0.0.x`, a caret pins the exact patch
> (`^0.0.7` resolves only `0.0.7`), so pin the exact version and bump it in the
> consumer each time a new patch is published.

For local engine iteration, `scripts/pack-local.sh <out-dir>` builds and packs
all four packages from the current source; install the tarballs in the
consumer without saving them (see
[Local development](CONSUMING.md#local-development)). Keep application
manifests on released versions.

The default install is fontless. Unicode text operations resolve only the
required exact faces, in this order: memory cache, persistent cache, installed
offline font pack, then immutable first-party HTTPS assets. Font-independent
merge, redaction, validation, and page counting perform no font I/O. Install
`@samarthmn/doc-yantra-fonts` at the same exact version only when the deployment
must work fully offline.

```ts
import * as pdf from "@samarthmn/doc-yantra"; // server-side only (CJS)

const merged = pdf.merge_pdfs(
  [new Uint8Array(a), new Uint8Array(b)],
  JSON.stringify({ pattern: "diagonal_grid", lines: ["CONFIDENTIAL"] }),
  undefined,
);
```

The watermark payload keeps the exact shape of the retired DocYantra
service's `/docyantra/pdf/merge` endpoint, so consumers migrated without
reshaping data. One deliberate refinement: when a grid payload omits
`xSpacingPt`/`ySpacingPt`, the default spacing now scales with each page's
box relative to US-Letter (Letter output is byte-identical to the historical
fixed 320pt lattice; slide-sized and other non-Letter pages get the same
visual stamp density instead of one sparse row). Explicit spacing values are
honored exactly as before.

Redaction removes what lies under each area from the page, not just covers it.
The page is written again from what stays, removed text on a line gets one black
bar, and fonts keep only the letters that are still drawn. It also removes the
hidden document data that can hold a copy of the redacted text: the document
information (title, author and the other properties), XMP metadata, attached
files, bookmarks, named destinations, page labels, page thumbnails, private
application data (`/PieceInfo`), accessibility tags, scripts, XFA form data and
hidden pages. It compares its output with the source before returning it,
refuses files that it cannot redact safely, such as PDF portfolios, and reports
what it removed, and what a person should look at, as warnings. See
[Redaction](CONSUMING.md#redaction).

## Developing the engine

```bash
cd pdf-core
PDFIUM_SHA256_LINUX_X64=<reviewed-sha256> ./scripts/fetch-pdfium.sh
cargo test                  # full engine suite (Zone 1 + Zone 2)
cargo build --release       # CLI at target/release/pdfcore

# rebuild the npm package after Rust changes (updates pkg/)
cd wasm && ./build.sh

# rebuild the fontless Office package after office-core changes
cd ../../office-core/wasm && ./build.sh
```

Requires Rust ≥ 1.89 (`rust-version` is pinned in both Cargo.tomls). The wasm build compiles Zone 1 only
(`--no-default-features --features wasm`); Zone 2 needs native pdfium and stays
out of the package. Its legacy redactor exists only for native
cross-validation. Zone-1 redaction has no HTTP fallback.

The Office wasm package is also built with `--no-default-features --features wasm`.
It contains no fonts: hosts discover canonical requests with
`office_font_requests()`, supply validated SFNT bytes with
`office_register_font()`, then profile and convert. Native Office builds retain
the default `bundled-fonts` feature for local engine tests.

### Clean and rebuild Rust artifacts

Cargo stores compiled dependencies and build artifacts in `target/` directories.
From the repository root, remove all DocYantra `target/` directories with:

```bash
find pdf-core office-core text-core image-core -type d -name target -prune -exec rm -rf {} +
```

Recreate the active crates' artifacts when needed by rebuilding them:

```bash
for manifest in \
  pdf-core/Cargo.toml pdf-core/wasm/Cargo.toml \
  office-core/Cargo.toml office-core/wasm/Cargo.toml \
  text-core/Cargo.toml image-core/Cargo.toml; do
  cargo build --manifest-path "$manifest"
done
```

`uv sync` restores Python dependencies only; it does not recreate Cargo's Rust
build artifacts.

## Verification

Run the self-contained package checks with `node --test tests/smoke/*.test.mjs`
and the package regression suite with `node --test tests/node/all.test.mjs`.
`cargo test` in each crate runs its integration tests from `tests/`. See
[`tests/README.md`](tests/README.md) for the full layout.

## Releasing

Releases stay on the **0.0.x** line — only the patch increments. The release
script is a side-effect-free preparation gate: it validates lockstep manifests,
audits every `npm pack`, enforces core/font byte budgets, and runs package smoke
checks without changing repository or registry state:

```bash
scripts/release.sh            # validate the 0.0.30 candidate
scripts/release.sh --publish  # push its tag; the workflow publishes the packages to npmjs.com
```

Published versions are immutable. The owner-only workflow authenticates with
npm trusted publishing (no stored npm token), checks each version against
npmjs.com before publishing any of them, then publishes all four audited
tarballs with `npm publish`. Each goes live straight away; the workflow confirms
that every live version has the audited integrity and prints it.

The workflow has two jobs. `verify` can read the repository but cannot
publish: it checks the tag, the versions and the licence notices, verifies the
fingerprints, rebuilds the adapter (its `npm install` and `tsc` run here) and
fails if `dist/` would change, audits the packages, and installs the two
release downloads into a clean project to try them. `publish` starts only after
`verify` passes and is the only job that can ask for the trusted-publishing
token. It installs nothing but the pinned npm and runs only git, gh, zip and
this repository's own scripts: it checks the tag and versions again, rebuilds
the downloads and refuses them unless their package checksums match the ones
`verify` tried, publishes the packages and creates the GitHub release.

The release script runs package-integrity and smoke checks before publishing
the release tag. Full test suites run in the PR/manual readiness workflow.
