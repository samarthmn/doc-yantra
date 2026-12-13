# Third-party notices

DocYantra first-party source and wrapper code is distributed under the
AGPL-3.0-or-later license in [`LICENSE`](LICENSE). This notice does not change the
terms of any third-party component.

The following bundled or redistributed materials retain their upstream terms:

* PDF CMap resources retain Adobe's permissive CMap redistribution terms; the
  notice is in [`pdf-core/assets/cmaps/LICENSE-adobe-cmap-resources.md`](pdf-core/assets/cmaps/LICENSE-adobe-cmap-resources.md).
* PDFium retains its upstream BSD-style license and notices; see
  [`pdf-core/pdfium/LICENSE`](pdf-core/pdfium/LICENSE) and the accompanying
  `licenses/` directory.
* Distribution fonts: each font's upstream license is shipped beside the font
  in [`packages/doc-yantra-fonts/fonts`](packages/doc-yantra-fonts/fonts) and is
  listed in that package's `manifest.json`.
* Native-development Office fonts retain their upstream terms; the Caladea,
  Carlito, and Liberation licenses are shipped with their bytes under
  [`office-core/fonts`](office-core/fonts).
* The PowerPoint preset shape table,
  [`office-core/src/pptx/presets/presetShapeDefinitions.xml`](office-core/src/pptx/presets/presetShapeDefinitions.xml),
  is Ecma International's file from ECMA-376 Part 1, copied byte for byte. The
  Office engine embeds it. Its source, hashes and Ecma's copyright notice are
  in [ECMA-376 preset shape definitions](#ecma-376-preset-shape-definitions)
  below.
* The GIF and TIFF picture decoders both engines compile in through the
  first-party `image-core` crate retain their upstream terms: `gif` (MIT OR
  Apache-2.0), `tiff` (MIT) with `fax` (MIT) for CCITT Group 4, and their
  dependencies `half` (MIT OR Apache-2.0), `zerocopy` and `zerocopy-derive`
  (BSD-2-Clause OR Apache-2.0 OR MIT), `weezl` (MIT OR Apache-2.0) and
  `quick-error` (MIT OR Apache-2.0). Their license texts are in each package's
  `THIRD_PARTY_RUST_LICENSES.txt`.
* Rust and JavaScript dependencies retain their own licenses as declared by
  their upstream packages and lockfiles.

Redistributions must preserve this notice and the applicable upstream notices.

## ECMA-376 preset shape definitions

- Standard: ECMA-376 *Office Open XML File Formats — Fundamentals and Markup
  Language Reference*, Part 1, 5th edition (December 2016).
- Downloaded on 2026-12-12 from
  <https://ecma-international.org/wp-content/uploads/ECMA-376-1_5th_edition_december_2016.zip>
  (43,501,721 bytes, SHA-256
  `9d0bcad9cf06054785b03762fcfadbf6bab7e54a5f9d69434e34b7fd464d4129`).
- The file comes from `OfficeOpenXML-DrawingMLGeometries.zip` inside that
  download (SHA-256
  `a8517838a3a60492d267d1ff92e1ebd831adc04584de79a38a5532a68902abf6`).
- `presetShapeDefinitions.xml`: 559,368 bytes, SHA-256
  `2f7c868d857c1e3c4b5a6068759fe0e07d77ad58377a6618d1b02ba3507b6939`. The
  committed copy has the same bytes; its `.gitattributes` stops Git from
  changing the line endings.
- The table is not modified. It has no `upArrow` entry (no Ecma edition has
  one), so the engine draws `upArrow` from the table's own `downArrow`,
  mirrored top to bottom.
- Terms: Ecma's copyright notice for its documents, from the Ecma text
  copyright policy (Version 3, approved in December 2025,
  <https://ecma-international.org/policies/by-ipr/ecma-text-copyright-policy/>),
  reproduced in full:

> COPYRIGHT NOTICE
>
> © Ecma International
>
> By obtaining and/or copying this work, you (the licensee) agree that you have
> read, understood, and will comply with the following terms and conditions.
>
> This document may be copied, published and distributed to others, and
> certain derivative works of it may be prepared, copied, published, and
> distributed, in whole or in part, provided that the above copyright notice
> and this Copyright License and Disclaimer are included on all such copies and
> derivative works. The only derivative works that are permissible under this
> Copyright License and Disclaimer are:
>
> (i) works which incorporate all or portion of this document for the purpose
> of providing commentary or explanation (such as an annotated version of the
> document),
>
> (ii) works which incorporate all or portion of this document for the purpose
> of incorporating features that provide accessibility,
>
> (iii) translations of this document into languages other than English and
> into different formats and
>
> (iv) works by making use of this specification in standard conformant
> products by implementing (e.g. by copy and paste wholly or partly) the
> functionality therein.
>
> However, the content of this document itself may not be modified in any way,
> including by removing the copyright notice or references to Ecma
> International, except as required to translate it into languages other than
> English or into a different format.
>
> The official version of an Ecma International document is the English
> language version on the Ecma International website. In the event of
> discrepancies between a translated version and the official version, the
> official version shall govern.
>
> The limited permissions granted above are perpetual and will not be revoked
> by Ecma International or its successors or assigns.
>
> This document and the information contained herein is provided on an “AS IS”
> basis and ECMA INTERNATIONAL DISCLAIMS ALL WARRANTIES, EXPRESS OR IMPLIED,
> INCLUDING BUT NOT LIMITED TO ANY WARRANTY THAT THE USE OF THE INFORMATION
> HEREIN WILL NOT INFRINGE ANY OWNERSHIP RIGHTS OR ANY IMPLIED WARRANTIES OF
> MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.
