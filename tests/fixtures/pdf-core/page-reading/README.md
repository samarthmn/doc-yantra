# Page reading fixtures (DK-134)

Used by `tests/node/page-reading.test.mjs`. Everything here is invented: no
real person, company or document, and no file from a real scanner.

| Folder | Expected answer |
| --- | --- |
| `hidden-text/` | One word, SECRET. 01 and 28 to 33 show it; 02 to 10, 12 to 23 and 34 hide it; 11 and 24 to 27 are `visibility_unclear` |
| `covered/` | A scan whose last line is covered or cropped: `page_image` returns no bytes |
| `reasons/` | Page 1 has the reason it is named after; page 2 says NEXT PAGE |
| `review-comments/` | Page 1 is refused alone; page 2 is read |
| `scans/` | One invented letter in different formats: a viewer can draw it |
| `damaged/` | Page 1 cannot be drawn, page 2 can. `ten-rows-short-is-fine.pdf` is the exception: both can |
| `hostile/` | Page 1 asks for too much memory or time and is refused; page 2 is read. Never open `forms.pdf` or `jbig2-lies.pdf` in a viewer without a time limit |

Text drawn with Pillow in Liberation Serif (SIL Open Font License). Fax and LZW
by Pillow (libtiff), JBIG2 by jbig2enc, shapes by Ghostscript. The PDF files
were written by hand.
