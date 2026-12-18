# The Office failure list (DK-26)

The failure list converts 442 Office files with the built Office engine and
records, for each one, whether it converts or which reason code refuses it.
`--check` compares every result with `expected.json`, so an engine change that
breaks a file that converts, changes a refusal, or makes `profile()` and
`convert()` disagree fails the check.

The 442 files:

- **47 real Office files**: every distinct `.docx`, `.pptx`, `.xlsx` and `.xlsm`
  under `tests/fixtures/corpus/` and `tests/fixtures/samples/` (copies with the
  same bytes count once). Ten of them are the DK-31 corpus cases: squad-made
  charts, a shape, SmartArt, GIF and TIFF pictures that the owner opened in
  Microsoft Office for the web and exported to PDF (PowerPoint and Excel
  re-saved theirs; the two Word files are the squad-made bytes). The owner
  said, with the exports, that these files may be public. All 47 convert
  except the Word SmartArt case, which is refused with `unknown_element`.
- **395 squad-made files**, written from scratch by `make-probe-files.py`
  (hand-written Office XML and pictures drawn by the script, no third-party
  content). Each tests one feature, so a refusal points at that feature:
  216 PowerPoint shapes (all 187 presets and 29 styling cases), 123 charts in
  Word, PowerPoint and Excel, 20 SmartArt files, 26 GIF and TIFF pictures, and
  10 controls (plain text, a rectangle, PNG and JPEG pictures) that must always
  convert. They are modelled on what Office writes; they were not saved by
  Microsoft Office.

## Run it

From the `doc-yantra` root:

```bash
node tests/failure-list/run-failure-list.mjs --check
```

It takes about 11 seconds (six files at a time, one fresh Node process per
file). It needs Node, Python 3 with Pillow (for the generator) and `unzip` (for
the producer column only). Nothing touches the network.

| Option | Default | What it does |
| --- | --- | --- |
| `--pkg <folder>` | `office-core/wasm/pkg` | The built Office engine package to test. |
| `--files <folder>` | `tmp/failure-list/made` | The squad-made files. The default folder is made with `make-probe-files.py` when it is missing, and made again whenever the generator changes (it keeps the generator's SHA-256 in `generator.sha256`). A folder you name is used as it is. |
| `--out <folder>` | `tmp/failure-list` | Where `results.json` (everything the engine said about each file) and `failure-list.csv` (one row per file) are written, on every run. |
| `--check` | off | Compare with `expected.json`; exit 1 on any difference. |
| `--accept-fixed` | off | `--check`, after writing `"converts"` for each entry that was expected to be refused and now converts with `profile()` agreeing. See below. |

Defaults are relative to the `doc-yantra` root; folders you pass are relative
to the current directory. Every run prints the counts by area and by reason.
Exit codes: 0 passed, 1 the check failed, 2 the run could not start (no engine
package, or the files could not be made).

At engine `0.0.28` the list gives 432 files, 155 convert and 277 refused:
`shape_geometry` 138, `chart` 80, `unsupported_image_encoding` 26,
`unknown_element` 18, `smart_art` 13, `word_art` 1, `anchored_drawing` 1.
After DK-20 (shapes) and DK-19 (charts) it gives 366 convert and 66 refused:
`unsupported_image_encoding` 26, `chart` 21, `smart_art` 13,
`unknown_element` 3, `anchored_drawing` 1, `hyperlink` 1, `word_art` 1.
After DK-21 (SmartArt) it gives 378 convert and 54 refused:
`unsupported_image_encoding` 26, `chart` 21, `smart_art` 2,
`unknown_element` 2, `anchored_drawing` 1, `hyperlink` 1, `word_art` 1.
After DK-22 (GIF and TIFF) it gives 403 convert and 29 refused: `chart` 21,
`smart_art` 2, `unknown_element` 2, `anchored_drawing` 1, `hyperlink` 1,
`unsupported_image_encoding` 1 (the TIFF stored as a PNG, which must stay
refused) and `word_art` 1.
DK-25 added the ten DK-31 corpus cases: 442 files, 412 convert and 30
refused, `unknown_element` now 3.

## What `--check` fails on

- A file whose `convert()` verdict is not the one in `expected.json`.
- A file where `profile()` and `convert()` disagree: one converts and the other
  refuses, or both refuse with a different first reason code.
- A file in the run that has no entry in `expected.json`, or an entry with no
  file.
- A squad-made file whose SHA-256 differs from the generator's manifest.
- A committed probe (below) whose bytes differ from its manifest or from what
  the generator makes, whose `origin` or `licence` is not the squad-made one,
  or whose `expected` differs from `expected.json`.
- An `expected.json` value that is not exactly `"converts"` or
  `"refuses:<code>"`, or ids that are not sorted.

Each problem is one line naming the file, so a failure reads like this:

```text
1 difference(s) from expected.json:
  shp-pie: expected converts, actual refuses:shape_geometry (preset:pie)
```

and, when `profile()` and `convert()` disagree:

```text
  shp-pie: expected refuses:shape_geometry, actual converts; profile() says refuses:shape_geometry (preset:pie)
  chart-pptx-plain-col: convert() gives the expected converts, but profile() says refuses:chart (chart/plot/axis formatting is unsupported)
```

## When an engine change fixes files

Each engine phase updates `expected.json` for the files it fixes, in the same
commit as the engine change. `expected.json` maps each id, sorted, to its
verdict, one per line:

```json
  "shp-pie": "converts",
  "shp-plaque": "refuses:shape_geometry",
```

- To flip entries by hand, change `"refuses:<code>"` to `"converts"` (or to the
  new code).
- `--accept-fixed` writes `"converts"` for every entry that was expected to be
  refused and now converts with `profile()` agreeing, prints each id it changed,
  and updates the same ids in `tests/fixtures/office-probes/manifest.json`. It
  never writes anything else: a file that stopped converting, a new reason
  code, or a new or missing file stays a failure until you edit
  `expected.json` yourself and say why in the commit message.
- Keep every id. A file that leaves the list, or a new one, is a deliberate
  change to this list.

## Adding files

- **Real files.** A new Office file under `tests/fixtures/corpus/` or
  `tests/fixtures/samples/` joins the list on the next run, with the id
  `real-<path>` (for example `real-corpus-pptx-company-overview`). Add its
  entry to `expected.json`.
- **Squad-made files.** Add them to `make-probe-files.py` (deterministic: fixed
  timestamps, no randomness) and their entries to `expected.json`. Changing the
  bytes of an existing file changes the list; say so in the commit.

## The committed probe set

`tests/fixtures/office-probes/` holds 30 of the squad-made files, so tests and
the app can use them without Python, and in `images/pictures/` 64 of the raw
pictures the generator makes: the GIFs and TIFFs, and the PNGs they must
decode to, that `tests/image-core/decode_test.rs`, the Office placement tests
and the `images_to_pdf` tests read. Each is listed in its `manifest.json`
with `id`, `area`, `format`, `path`, `sha256`, `origin`
(`squad-made by tests/failure-list/make-probe-files.py`), `licence`
(`AGPL-3.0-or-later`), `probes` (what it tests) and `expected` (the same
verdict as `expected.json`). The runner reads these ids from the committed copy;
`tests/node/failure-list.test.mjs` checks their hashes and converts each one
with the built engine.

| File (under `tests/fixtures/office-probes/`) | What it tests | At 0.0.28 | Note |
| --- | --- | --- | --- |
| `charts/chart-docx-office-col.docx` | Word column chart with Office's default chart XML | `refuses:chart` | DK-31; converts since DK-19 |
| `charts/chart-pptx-office-col.pptx` | PowerPoint column chart with Office's default chart XML | `refuses:chart` | DK-31; converts since DK-19 |
| `charts/chart-xlsx-office-col.xlsx` | Excel column chart with Office's default chart XML | `refuses:chart` | DK-31; converts since DK-19 |
| `controls/ctl-docx-anchor-png.docx` | Word floating PNG picture | `converts` | control |
| `controls/ctl-docx-inline-png.docx` | Word inline PNG picture | `converts` | control |
| `controls/ctl-docx-text.docx` | Two plain paragraphs | `converts` | control |
| `controls/ctl-pptx-bg-png.pptx` | PNG slide background | `converts` | control |
| `controls/ctl-pptx-fill-png.pptx` | PNG shape fill | `converts` | control |
| `controls/ctl-pptx-pic-jpeg.pptx` | PowerPoint JPEG picture | `converts` | control |
| `controls/ctl-pptx-pic-png.pptx` | PowerPoint PNG picture | `converts` | control |
| `controls/ctl-pptx-rect.pptx` | One plain rectangle with text | `converts` | control |
| `controls/ctl-xlsx-cells.xlsx` | A small table of cells | `converts` | control |
| `controls/ctl-xlsx-pic-png.xlsx` | Excel PNG picture | `converts` | control |
| `images/img-docx-anchor-gif.docx` | Word floating GIF picture | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-docx-anchor-tif-lzw.docx` | Word floating TIFF picture (LZW) | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-docx-inline-gif.docx` | Word inline GIF picture | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-docx-inline-tif-labelled-png.docx` | TIFF bytes stored as a PNG | `refuses:unsupported_image_encoding` | must stay refused |
| `images/img-docx-inline-tif-lzw.docx` | Word inline TIFF picture (LZW) | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-pptx-bg-gif.pptx` | GIF slide background | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-pptx-bg-tif-lzw.pptx` | TIFF slide background (LZW) | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-pptx-fill-gif.pptx` | GIF shape fill | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-pptx-fill-tif-lzw.pptx` | TIFF shape fill (LZW) | `refuses:unsupported_image_encoding` | converts since DK-22 |
| `images/img-pptx-pic-gif.pptx` | PowerPoint GIF picture | `refuses:unsupported_image_encoding` | DK-31; converts since DK-22 |
| `images/img-pptx-pic-tif-lzw.pptx` | PowerPoint TIFF picture (LZW) | `refuses:unsupported_image_encoding` | DK-31; converts since DK-22 |
| `images/img-xlsx-pic-gif.xlsx` | Excel GIF picture | `refuses:unsupported_image_encoding` | DK-31; converts since DK-22 |
| `images/img-xlsx-pic-tif-lzw.xlsx` | Excel TIFF picture (LZW) | `refuses:unsupported_image_encoding` | DK-31; converts since DK-22 |
| `shapes/shp-style-inserted-arrow.pptx` | A right arrow as Insert > Shape writes it (theme style) | `refuses:unknown_element` | DK-31; converts since DK-20 |
| `smartart/sa-docx-list-office-hostrel.docx` | Word SmartArt block list as Office writes it | `refuses:smart_art` | DK-31 |
| `smartart/sa-pptx-list-office-hostrel.pptx` | PowerPoint SmartArt block list, drawing linked from the slide | `refuses:smart_art` | DK-31 |
| `smartart/sa-xlsx-list-minimal.xlsx` | SmartArt on an Excel sheet | `refuses:anchored_drawing` | out of scope |

"DK-31" marks the ten files the owner re-saves in Microsoft Office and exports
to PDF, so the engine can be compared with Office. To add a probe, copy the
generated file to the same `<area>/<id>.<ext>` path here and add its manifest
entry; `--check` then holds it to the generator and `expected.json`. Other
squad-made files kept here that are not on the list (raw pictures, for
example) need every field except `expected`, and are held to their SHA-256,
`origin` and `licence` only.

## Fonts

All offline, the same for every file: the metric-compatible Latin faces in
`office-core/fonts/` (Carlito, Caladea, Liberation) and the Liberation faces of
`packages/doc-yantra-fonts/fonts/` are registered up front, and the four Noto
Sans CJK faces only when a file asks for CJK (all eight CJK faces would exceed
the engine's 128 MiB font budget). `convert-one.cjs` makes `fetch()` throw, so
nothing can be downloaded. The app loads its fonts through providers and a
fallback set, so font results can differ in the app; the refusals here come
from feature checks, not fonts. Since DK-19 the engine's font requests include
chart text, under the chart's own typefaces.

## Side-by-side images

For the visual check, `fidelity side-by-side` (in `office-core/fidelity`) draws
each file's engine pages next to a reference PDF, one image per page at the
same scale, and packs the images into contact sheets per area. Nothing is
scored: a person or an agent looks at the pictures.

1. **References.** Where Microsoft Office exported a PDF of the file (the
   `ground-truth.pdf` of the ten DK-31 corpus cases), that PDF is the
   reference. Everything else uses a LibreOffice render, and every image,
   contact-sheet caption and index row that uses one says
   "LibreOffice, not Office". Never present a LibreOffice render as an Office
   reference. A separate LibreOffice profile keeps your own settings out:

   ```bash
   soffice -env:UserInstallation=file://$PWD/tmp/side-by-side/lo-profile \
     --headless --convert-to pdf --outdir tmp/side-by-side/libreoffice \
     tmp/failure-list/made/shapes/*.pptx
   ```

   LibreOffice draws some files unlike Office (the squad-made Word charts come
   out with empty or black plot areas, and SmartArt whose drawing is linked
   only from its data part does not appear at all), so a difference against a
   LibreOffice reference is a note, not a verdict.

2. **The list.** A JSON array, one object per file. Relative paths are read
   from the list's folder.

   ```json
   [
     {"id": "shp-pie", "area": "shapes",
      "source": "../failure-list/made/shapes/shp-pie.pptx",
      "reference": "libreoffice/shp-pie.pdf", "reference_kind": "libreoffice"},
     {"id": "chart-pptx-office-col", "area": "corpus",
      "label": "tests/fixtures/corpus/pptx/chart-pptx-office-col/source.pptx",
      "source": "../../tests/fixtures/corpus/pptx/chart-pptx-office-col/source.pptx",
      "reference": "../../tests/fixtures/corpus/pptx/chart-pptx-office-col/ground-truth.pdf",
      "reference_kind": "office"}
   ]
   ```

   `id` (unique) and `area` use letters, digits, `.`, `_` and `-`. `source` is
   a `.docx`, `.pptx`, `.xlsx` or `.xlsm` file. `reference_kind` is `office`
   only for a PDF that Microsoft Office exported, otherwise `libreoffice`.
   `label` is the name shown on the image (the source's file name when left
   out). A list with a bad entry is refused whole, before anything is drawn.

3. **The run**, from `office-core/fidelity`:

   ```bash
   cargo run --release -- side-by-side \
     --list ../../tmp/side-by-side/list.json --out ../../tmp/side-by-side/out
   ```

| Option | Default | What it does |
| --- | --- | --- |
| `--scale <n>` | `1.5` | Pixels per PDF point, the same for the engine page and the reference page (0.25 to 4). |
| `--sheet-px <n>` | `4000` | The longest side of a contact sheet, in pixels (800 to 8000). |
| `--tile-height <n>` | `280` | The height of one picture on a contact sheet, in pixels. |

It writes, under `--out`:

- `images/<area>/<id>-p<N>.png`, one per page: the engine's page on the left
  and the reference page on the right, under the file name, the area and the
  page number, labelled `Engine: DocYantra office-core <version>` and
  `Reference: Office` or `Reference: LibreOffice, not Office`. A side with no
  page (the engine refused the file, the reference is missing or unreadable,
  or one PDF has fewer pages) is a pink placeholder that says why.
- `sheets/<area>-<n>.png` (or `.jpg`), the contact sheets: each one at most
  `--sheet-px` on both sides and under 5 MB (a JPEG when the PNG would be
  bigger), so it can be attached to an issue comment.
- `index.json` and `index.md`: for each file the engine's verdict (converted,
  or the reason code that refused it), the reference status, both page counts
  and its images; for each sheet its pixels and bytes.

The engine gets the same offline fonts as the failure list (above). `--out`
must be in the repository's `tmp/` or outside the repository, and its
`images/` and `sheets/` folders must be empty: remove them to run again. A
refused file or a missing reference is reported and drawn as a placeholder,
and the run goes on.

## Files

| File | What it is |
| --- | --- |
| `run-failure-list.mjs` | The runner and the check. |
| `convert-one.cjs` | Converts one file: `node tests/failure-list/convert-one.cjs <engine package> <file> [out.pdf]` prints one JSON line (font requests, `profile()` verdict and reasons, `convert()` result) and writes the PDF if asked. |
| `make-probe-files.py` | Makes the 395 squad-made files and their manifest, and the raw pictures in `images/pictures/` (the decode pictures listed in `pictures.json`): `python3 tests/failure-list/make-probe-files.py [<folder>]` (default `tmp/failure-list/made`). The same bytes every time with the same Pillow and zlib. |
| `find-chart-blockers.py` | For each default-styled Office chart, removes one refused construct at a time until it converts, and writes `tmp/failure-list/chart-blocker-chains.json`. |
| `expected.json` | The verdict for each of the 442 ids. |
| `before-0.0.28.csv` | The list as it was before Sprint 2, at engine `0.0.28`, for the before-and-after report. Columns: `id`, `area`, `format`, `converts`, `reason_code`, `detail`, `pages`, `what_it_tests`, `path` (repository-relative), `producer`. |
