# Tests

Every test suite and fixture in the repository lives under this folder.

| Folder | Runner | What it covers |
| --- | --- | --- |
| `node/` | `node --test tests/node/all.test.mjs` | The **built** npm packages (`pdf-core/wasm/pkg`, `office-core/wasm/pkg`, the adapter and the font pack), loaded by path with no install: every PDF export, redaction, Office conversion, font providers, workers, error envelopes and the release contract. |
| `smoke/` | `node --test tests/smoke/*.test.mjs` | Self-contained package checks that need no document fixtures. `scripts/release.sh` runs these. |
| `pdf-core/` | `cargo test` in `pdf-core/` | `pdf-core` integration tests (assembly, watermark, meta, generate, raster, extract, redaction, forms, real-file pipeline). The redaction suites are listed under [Redaction suites](#redaction-suites). |
| `office-core/` | `cargo test` in `office-core/` | `office-core` integration tests (DOCX/PPTX/XLSX parsing, layout, fonts, PDF emission, envelope parity). |
| `text-core/` | `cargo test` in `text-core/` | Shaping and bidi tests. |
| `image-core/` | `cargo test` in `image-core/` | GIF and TIFF decoding (DK-22): every listed kind against its reference picture, the typed refusals, and the limits read from the header before any pixel memory is reserved. |
| `fidelity/` | `cargo test --release` in `office-core/fidelity/` | Fidelity-harness parity tests against the legacy goldens. The harness itself scores the reference corpus: see [Fidelity harness](#fidelity-harness). |
| `failure-list/` | `node tests/failure-list/run-failure-list.mjs --check` | The Office failure list (DK-26): 442 real and squad-made Office files, each expected to convert or to be refused with a named reason code. See [`failure-list/README.md`](failure-list/README.md). |
| `fixtures/` | — | Shared inputs: `samples/` (csv, md, pdf, docx, pptx, xlsx and image samples), `corpus/` (the fidelity reference corpus and legacy goldens), `pdf-core/` (small engine fixtures) and `office-probes/` (30 squad-made Office probe files from the failure list and, in `images/pictures/`, 64 squad-made GIF, TIFF and reference PNG pictures, with `manifest.json`). |

Each crate's `Cargo.toml` sets `autotests = false` and lists its integration
tests from this folder as `[[test]]` targets, so `cargo test` in the crate
directory runs them as before.

## Self-contained checks

These use committed generated packages and synthetic bytes only:

```bash
node --test tests/smoke/*.test.mjs tests/node/font-cdn-tools.test.mjs tests/node/license-metadata.test.mjs
cargo test --manifest-path pdf-core/Cargo.toml --lib --no-default-features --features wasm
cargo metadata --manifest-path office-core/Cargo.toml --locked --no-deps --format-version 1
cargo check --manifest-path office-core/Cargo.toml --locked --lib --no-default-features --features wasm
```

## Package regression suite (Node)

```bash
node --test tests/node/all.test.mjs
```

- Both committed wasm packages must exist; rebuild them with
  `pdf-core/wasm/build.sh` and `office-core/wasm/build.sh` after Rust changes.
- `tests/node/package.json` declares the PDF.js paint regression's only
  dependencies (`pdfjs-dist@3.11.174`, DocKosha's viewer, and `@napi-rs/canvas`).
  Run `npm install` inside `tests/node/` once to enable
  `office-cjk-pdfjs-paint.test.mjs`; without it that file skips loudly.
- Office tests never use a public CDN: `node/fixtures/mock-office-font-provider.cjs`
  serves pinned local OFL fonts through the production provider/cache path.
- Avoid bare `node --test`: auto-discovery runs each suite directly and again
  through `all.test.mjs`.
- Requires Node ≥ 18.

## Office failure list

```bash
node tests/failure-list/run-failure-list.mjs --check
```

- Converts every real Office file under `fixtures/corpus/` and
  `fixtures/samples/` and the 395 squad-made probe files with the built Office
  package (`office-core/wasm/pkg`), and fails on any verdict that differs from
  `failure-list/expected.json`, on any file where `profile()` and `convert()`
  disagree, and on any squad-made file whose bytes differ from the generator's
  manifest. About 11 seconds.
- Needs Python 3 with Pillow: the runner makes the squad-made files into
  `tmp/failure-list/made/` with `failure-list/make-probe-files.py` when they are
  missing. Results go to `tmp/failure-list/` (`results.json`,
  `failure-list.csv`).
- An engine change that fixes files updates their entries in `expected.json`
  in the same commit (`--accept-fixed` flips only refusals that now convert).
  How to read a failure and how to add files: `failure-list/README.md`.

## Rust suites

```bash
cd pdf-core && cargo test        # needs pdfium; see pdf-core/README.md
cd office-core && cargo test
cd text-core && cargo test
cd image-core && cargo test
```

### Redaction suites

| Suite | What it covers |
| --- | --- |
| `page_rewrite_test` | Page content read into a list and written again: text, places and drawing stay. |
| `redact_text_test` | Which letters go, the bars, and that two sources that differ only in removed text of the same width give the same bytes. |
| `redact_objects_test` | Paths, clips, pictures, shadings, masks and forms at an area. |
| `redact_fonts_test` | Fonts written again from the letters still drawn: TrueType, Type 1, CFF and Type 3. |
| `redact_document_test` | The document around the pages: what is always removed and what stays. |
| `redact_hidden_copies_test` | Copies of removed text outside the page content: found and refused, or reported. |
| `redact_audit_test` | The check of the output refuses each kind of mistake that a test makes on purpose. |
| `redact_pure_test` | Requests, page boxes and rotation, comments, form fields and limits. |

`fixtures/pdf-core/kept-fonts/` holds the font samples; its `README.md` says how
they were made. `node/redact-package.test.mjs` runs the built package, and
`node/hostile-inputs.test.mjs` makes small files that repeat, nest or point at
themselves and expects a result or a typed error in little time.

## Fidelity harness

`office-core/fidelity` converts each case of the reference corpus
(`fixtures/corpus/<format>/<case>/`) with office-core, rasterizes our PDF and
the Office reference PDF with pdfium, and scores them: SSIM plus vector
geometry. A run is report only: it reports every case of one format and exits
0 unless the harness itself cannot run (no corpus folder for the format, an
unknown `--case`, or a report folder it may not write to).

### Run one format

From `office-core/fidelity/`, with pdfium available (see `pdf-core/README.md`;
`PDFIUM_DYNAMIC_LIB_PATH` names the folder that holds the library):

```bash
cargo run --release -- run --format docx      # or pptx, xlsx
cargo run --release -- run --format pptx --case chart-pptx-office-col
cargo run --release -- run --format xlsx --report-dir ../../tmp/xlsx-report
cargo run --release -- missing --format pptx --format xlsx
cargo run --release -- lock-fonts --format pptx
```

- `missing` lists the cases that have no reference PDF yet (all formats when
  no `--format` is given).
- `lock-fonts` downloads and pins the fonts the corpus sources ask for in
  `office-core/fidelity/fonts.lock`. With `--format` it scans only those
  formats and keeps the other pinned fonts.
- The report goes to `tmp/fidelity-report/` unless `--report-dir` names
  another folder (never one inside `fixtures/corpus/`): `report.md` (a summary
  and one row per case), `report.json` (every field), `index.html` (the same
  with the page renders and heatmaps) and `pages/`.

### Read the report

Each case has one status:

| Status | Meaning |
| --- | --- |
| `passed` | Converted, at or above its pass mark (`ssim_threshold`), and every page within its geometry bounds. |
| `below_threshold` | Converted, but under its pass mark or outside a geometry bound. A different page count, page size or embedded font set scores 0. `detail` says which. |
| `refused` | The engine refused the file: `reason_code` is its reason code (for example `chart`) and `detail` its message. A refusal is not scored. |
| `regressed` | More than 0.005 under the case's `baseline_ssim`, or refused although a baseline score was recorded. This is the status to act on. |
| `awaiting_reference` | The case has its source and manifest but no `ground-truth.pdf` yet. |
| `error` | The harness could not score the case: a manifest it cannot read, a file whose SHA-256 is not the pinned one, missing provenance, a font it could not provide, or a conversion failure without a reason code. |

- `ssim` is the score that the pass mark and the baseline use: the frozen
  legacy SSIM, the lowest over the pages. `baseline_ssim` is the score recorded
  in the manifest, measured with the engine version in `baseline_engine`, and
  `delta` is `ssim − baseline_ssim`. Baselines marked `0.0.28` were measured
  with the Sprint 2 build, which still carries that version number before its
  release, not with the `0.0.28` on npmjs.com; re-record them under the next
  version when it is cut. The weighted SSIM, the heatmaps and the geometry
  figures are diagnostics.
- `core` cases are must-pass and `extended` cases are tracked (`experimental`
  cases are only reported). The summary says how many must-pass cases do not
  pass and how many tracked cases pass.

### Add a case

1. Make a folder `fixtures/corpus/<format>/<case>/` with the source file as
   `source.<format>` (`source.xlsm` for a macro-enabled workbook). Only
   squad-made or openly licensed files go here; private files never do.
2. Export the reference PDF with Word, PowerPoint or Excel and save it as
   `ground-truth.pdf`. Until it is there, the case reports `awaiting_reference`.
3. Write `manifest.toml`: `title`, `tier` (`core`, `extended` or
   `experimental`), `ssim_threshold` (0.85 to 1.0), `expected_fonts`,
   `max_page_count_delta`, `word_version` (the Office app and version that
   exported the PDF), `ground_truth_exported_at` (the date in the PDF's
   metadata), `input_sha256` and `golden_sha256` (the SHA-256 of the source and
   of the PDF), `origin`, `licence` and `notes`. A PDF from Office for the web
   may have no producer metadata: then set
   `provenance = "web-export-unattested"` and say "web export" in `notes`.
4. Run the format and record the case's `ssim` as `baseline_ssim`, with the
   engine version (`office-core/Cargo.toml`) as `baseline_engine`. A case the
   engine refuses gets only `baseline_engine`, and a note that says
   "refused at baseline".
5. Add the source to the failure list: its id is `real-corpus-<format>-<case>`
   in `failure-list/expected.json` (see `failure-list/README.md`).

### Score a private folder locally

`--corpus-root` points a run, or `missing`, at another folder laid out the
same way (`<folder>/<format>/<case>/`), such as a private corpus:

```bash
cargo run --release -- run --format pptx \
  --corpus-root /path/to/private-corpus --report-dir ../../tmp/private-pptx
```

The files are read where they are; nothing is copied into this repository.
The report holds page renders of those files, so it must go to this
repository's `tmp/` (ignored by git) or outside the repository, and never into
the scored folder: the harness refuses any other report folder. Never commit
the report or paste it anywhere public.
