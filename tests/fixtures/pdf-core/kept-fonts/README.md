# Fonts after content was dropped

Used by `tests/pdf-core/redact_fonts_test.rs`. All names and numbers are
invented.

The `-a`, `-b` and `-c` files of a kind differ in lines 2 and 3 of the first
page only; `-c` has fewer different letters there. Later text uses many of the
same letters again.

| File | Made with | Fonts |
| --- | --- | --- |
| `chrome-*.pdf` | Chromium, printed to PDF | Type0 TrueType (Liberation Sans) |
| `chrome-scripts-*.pdf` | Chromium, printed to PDF | Also Noto Sans Devanagari and Thai, and Noto Color Emoji as Type 3 |
| `libreoffice-*.pdf` | LibreOffice Writer | Simple TrueType (Liberation Sans), codes that count the letters |
| `ghostscript-*.pdf` | The LibreOffice files through Ghostscript | The same with new names and tables |
| `libreoffice-scripts-*.pdf` | LibreOffice Writer | Simple TrueType (Noto Sans Devanagari and Thai); a letter has the text of the syllable that used it first, and `/ActualText` where that is wrong |
| `ghostscript-scripts-*.pdf` | The files above through Ghostscript | The same with new names and tables |
| `libreoffice-type1-*.pdf` | LibreOffice Writer | Simple Type 1 (Noto Sans CJK JP) |
| `ghostscript-cff-*.pdf` | The files above through Ghostscript | Simple CFF |
| `office-cff-*.pdf` | The DocYantra Office engine | Type0 CFF (Noto Sans CJK JP) with a code table of its own |
| `ghostscript-cid-*.pdf` | The files above through Ghostscript | The same, written again by Ghostscript |

The fonts are under the SIL Open Font License.

`made-up-type1.pfa` is a Type 1 program made by hand for these tests, with
simple shapes for A, B, Z and an accented letter. It uses changes of hints, a
flat curve, shared parts, a division and an accent, and it has a code table of
its own.
