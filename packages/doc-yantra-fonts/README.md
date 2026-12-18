# @samarthmn/doc-yantra-fonts

The optional offline font pack for the DocYantra PDF and Office engines. The
engine packages contain no fonts. Install this pack at the same version as the
engines when a deployment must render Unicode text with no network access.
Without it, the engines fetch the same exact faces from immutable first-party
HTTPS assets and check each one against its SHA-256 hash.

## Install

```bash
npm install @samarthmn/doc-yantra-fonts
```

The package is public on npmjs.com; no token or registry setting is needed.
Pin the exact version used by your DocYantra engine packages. The pack is
large (about 170 MB unpacked), so install it only where offline rendering is
needed.

## What is inside

17 unchanged upstream font files:

- Liberation Sans (regular, bold, italic, bold italic) and Liberation Mono
- Noto Sans CJK and Noto Serif CJK for Simplified Chinese, Traditional Chinese,
  Japanese and Korean
- Noto Sans Arabic, Noto Sans Devanagari and Noto Sans Thai
- Noto Emoji

`fonts/manifest.json` lists every face with its family, PostScript name, byte
length, SHA-256 hash and licence file.

## Use

The PDF engine's worker finds the installed pack by itself. DocKosha's adapter
does the same for Office conversion. To read the pack directly:

```js
const fonts = require("@samarthmn/doc-yantra-fonts");

for (const face of fonts.manifest.fonts) console.log(face.file, face.sha256);
const bytes = fonts.readFont("LiberationSans-Regular.ttf"); // Uint8Array
const path = fonts.resolveFont("NotoEmoji-Variable.ttf"); // absolute path
```

`readFont()` and `resolveFont()` accept only file names listed in the manifest
and throw for any other name.

## Licence

The font files keep their upstream licences, the SIL Open Font License 1.1;
the licence texts ship beside them in `fonts/`. The package code and metadata
are AGPL-3.0-or-later (`LICENSE`). `LICENSES.md` explains the split, and
`THIRD_PARTY_NOTICES.md` has the attributions.

Source and issues: <https://github.com/samarthmn/doc-yantra>.
