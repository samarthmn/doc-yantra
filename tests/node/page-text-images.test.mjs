// Pre-AI (DK-82) items 16 and 17: page text and page images of the built
// WebAssembly package (`pdf-core/wasm/pkg/`), on small synthetic PDFs written
// here. Hidden text must never come back as page text, a page that still
// needs recognition must say so, and a region must map to the same pixels on
// every rotation.

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { describe, test } from "node:test";

const require = createRequire(import.meta.url);
const main = require("../../pdf-core/wasm/pkg/pdf_core_wasm.js");

const IMAGE_SIZE = 100;

/** A PDF with one page per content stream; Helvetica is /F1. */
const makePdf = (contents, { rotate = 0, resources = "", extraObjects = [] } = {}) => {
  const objects = [];
  objects[1] = "<< /Type /Catalog /Pages 2 0 R >>";
  const kids = contents.map((_, index) => `${4 + index * 2} 0 R`).join(" ");
  objects[2] = `<< /Type /Pages /Kids [${kids}] /Count ${contents.length} >>`;
  objects[3] = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
  contents.forEach((content, index) => {
    const page = 4 + index * 2;
    objects[page] =
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate ${rotate} ` +
      `/Resources << /Font << /F1 3 0 R >> ${resources} >> /Contents ${page + 1} 0 R >>`;
    objects[page + 1] =
      `<< /Length ${Buffer.byteLength(content, "latin1")} >>\nstream\n${content}\nendstream`;
  });
  let next = 4 + contents.length * 2;
  for (const extra of extraObjects) objects[next++] = extra;
  let out = "%PDF-1.7\n";
  const offsets = [];
  for (let number = 1; number < objects.length; number++) {
    offsets[number] = Buffer.byteLength(out, "latin1");
    out += `${number} 0 obj\n${objects[number]}\nendobj\n`;
  }
  const xref = Buffer.byteLength(out, "latin1");
  out += `xref\n0 ${objects.length}\n0000000000 65535 f \n`;
  for (let number = 1; number < objects.length; number++) {
    out += `${String(offsets[number]).padStart(10, "0")} 00000 n \n`;
  }
  out += `trailer\n<< /Size ${objects.length} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return new Uint8Array(Buffer.from(out, "latin1"));
};

const text = (words, x = 100, y = 700) => `BT /F1 12 Tf ${x} ${y} Td (${words}) Tj ET`;

/** A grey 100 x 100 RGB image as object 6 of a one-page PDF. */
const rgbImage = () => {
  const length = IMAGE_SIZE * IMAGE_SIZE * 3;
  const bytes = Buffer.alloc(length, 0x80).toString("latin1");
  return (
    `<< /Type /XObject /Subtype /Image /Width ${IMAGE_SIZE} /Height ${IMAGE_SIZE} ` +
    `/ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${length} >>\nstream\n${bytes}\nendstream`
  );
};
const IMAGE_RESOURCES = "/XObject << /Im0 6 0 R >>";
const FULL_PAGE_IMAGE = "q 612 0 0 792 0 0 cm /Im0 Do Q";
const scannedPdf = (rotate = 0) =>
  makePdf([FULL_PAGE_IMAGE], { rotate, resources: IMAGE_RESOURCES, extraObjects: [rgbImage()] });

const firstPageText = (pdf) => main.page_text(pdf, "{}").pages[0];

describe("page text leaves hidden text out (item 16)", () => {
  test("visible text is returned on its page", () => {
    const pages = main.page_text(makePdf([text("FIRSTPAGE"), text("SECONDPAGE")]), "{}").pages;
    assert.equal(pages.length, 2);
    assert.equal(pages[0].text, "FIRSTPAGE");
    assert.equal(pages[1].text, "SECONDPAGE");
    assert.equal(pages[1].pageIndex, 1);
    assert.equal(pages[0].hasVisibleText, true);
  });

  test("invisible render mode, text outside the page and fully transparent text are left out", () => {
    const invisible = firstPageText(makePdf([`BT 3 Tr /F1 12 Tf 100 700 Td (SECRETMODE) Tj ET`]));
    assert.doesNotMatch(invisible.text, /SECRETMODE/);
    assert.ok(invisible.leftOut.invisible > 0);

    const outside = firstPageText(makePdf([text("SECRETOUTSIDE", 900, 900)]));
    assert.doesNotMatch(outside.text, /SECRETOUTSIDE/);
    assert.ok(outside.leftOut.outsidePage > 0);

    const transparent = firstPageText(
      makePdf([`/GS0 gs ${text("SECRETALPHA")}`], {
        resources: "/ExtGState << /GS0 << /ca 0 /CA 0 >> >>",
      }),
    );
    assert.doesNotMatch(transparent.text, /SECRETALPHA/);
  });

  test("text under an opaque rectangle drawn with re is left out", () => {
    const page = firstPageText(makePdf([`${text("SECRETRE")}\n1 1 1 rg 90 690 200 30 re f`]));
    assert.doesNotMatch(page.text, /SECRETRE/);
    assert.ok(page.leftOut.covered > 0);
  });

  test("text under the same opaque rectangle drawn as a path is left out", () => {
    const page = firstPageText(
      makePdf([`${text("SECRETPATH")}\n1 1 1 rg 90 690 m 290 690 l 290 720 l 90 720 l h f`]),
    );
    assert.doesNotMatch(page.text, /SECRETPATH/, "covered text came back as page text");
    // No part of the word may come back, and every glyph is counted as covered.
    assert.equal(page.text.trim(), "", "part of the covered text came back");
    assert.ok(page.leftOut.covered >= "SECRETPATH".length, "not every covered glyph was counted");
  });

  test("text inside the hole of an even-odd clipping path is left out", () => {
    const page = firstPageText(
      makePdf([`q 0 0 612 792 re 90 690 200 30 re W* n ${text("SECRETCLIP")} Q`]),
    );
    assert.doesNotMatch(page.text, /SECRETCLIP/, "clipped-away text came back as page text");
    assert.equal(page.text.trim(), "", "part of the clipped-away text came back");
    assert.ok(page.leftOut.clipped >= "SECRETCLIP".length, "not every clipped glyph was counted");
  });

  test("text clipped away by a rectangle that also has a zero-area line in its clipping path is left out", () => {
    // The line adds no area, so only the small rectangle far from the text is visible.
    for (const rule of ["W", "W*"]) {
      const page = firstPageText(
        makePdf([`q 10 10 50 50 re 0 0 m 612 792 l ${rule} n ${text("SECRETLINE")} Q`]),
      );
      assert.equal(page.text.trim(), "", `${rule}: clipped-away text came back as page text`);
      assert.ok(page.leftOut.clipped >= "SECRETLINE".length, `${rule}: not every clipped glyph was counted`);
    }
  });

  test("the hole of an even-odd clipping path still hides text after many other clipping paths", () => {
    // Each earlier path keeps the whole page; only the last one cuts the hole.
    const keepPage = Array.from({ length: 40 }, () => "-10 -10 m 2000 -10 l -10 2000 l h W n").join(" ");
    const page = firstPageText(
      makePdf([`q ${keepPage} 0 0 612 792 re 90 690 200 30 re W* n ${text("SECRETMANY")} Q`]),
    );
    assert.equal(page.text.trim(), "", "text in the hole came back once the engine stopped tracking clips");
    assert.ok(page.leftOut.clipped >= "SECRETMANY".length);
  });

  test("text under two clipping paths whose intersection is empty is left out (DK-82 final check)", () => {
    // Each path alone crosses the glyphs (two thin bands each), but the bands
    // of the second never overlap those of the first: nothing shows.
    const clips = "0 698 612 2 re 0 706 612 2 re W n 0 702 612 2 re 0 710 612 2 re W n";
    const page = firstPageText(makePdf([`q ${clips} ${text("SECRETBANDS")} Q`]));
    assert.equal(page.text.trim(), "", "text under an empty clip intersection came back as page text");
    assert.ok(page.leftOut.clipped >= "SECRETBANDS".length, "not every clipped glyph was counted");
  });
});

// Owner's N2 conditions: text in plain white on the plain page is left out
// and counted as hidden; white text with something painted behind it is
// visible and returned; when the engine cannot tell, the page has no text
// (`visibility_unclear`, DK-134); and the redaction check still sees the white
// text.
describe("white text (owner's N2)", () => {
  const whiteText = (words, fill = "1 1 1 rg", x = 100, y = 700) => `${fill} ${text(words, x, y)}`;

  test("white text on the plain page is left out and counted as hidden, in gray, RGB and CMYK", () => {
    for (const fill of ["1 g", "1 1 1 rg", "0 0 0 0 k"]) {
      const page = firstPageText(makePdf([`${text("Visible heading", 100, 750)} ${whiteText("SECRETWHITE", fill)}`]));
      assert.doesNotMatch(page.text, /SECRETWHITE/u, `${fill}: white text on a plain page came back`);
      assert.match(page.text, /Visible heading/u, fill);
      assert.ok(page.leftOut.invisible >= "SECRETWHITE".length, `${fill}: not counted as hidden`);
    }
  });

  test("white text on a coloured shape, a table header or a picture is visible and returned", () => {
    const cases = [
      ["coloured rectangle", `0 0 0.6 rg 90 690 200 30 re f ${whiteText("ONBLUE")}`, "", [], /ONBLUE/u],
      ["table header drawn as a path", `0.2 0.2 0.2 rg 90 690 m 290 690 l 290 720 l 90 720 l h f ${whiteText("HEADER")}`, "", [], /HEADER/u],
      ["picture", `q 300 0 0 100 80 670 cm /Im0 Do Q ${whiteText("ONPICTURE")}`, IMAGE_RESOURCES, [rgbImage()], /ONPICTURE/u],
    ];
    for (const [label, content, resources, extraObjects, expected] of cases) {
      const page = firstPageText(makePdf([content], { resources, extraObjects }));
      assert.match(page.text, expected, `${label}: visible white text was left out`);
    }
  });

  test("near-white text and white outline text are left out too (DK-134 replaces the owner's N2 here)", () => {
    const nearWhite = firstPageText(makePdf([whiteText("NEARWHITE", "0.98 0.98 0.98 rg")]));
    assert.equal(nearWhite.text, "");
    assert.equal(nearWhite.leftOut.invisible, "NEARWHITE".length);
    const stroked = firstPageText(makePdf([`1 1 1 RG 0 0 0 rg BT 1 Tr /F1 12 Tf 100 700 Td (STROKED) Tj ET`]));
    assert.equal(stroked.text, "");
    assert.equal(stroked.leftOut.invisible, "STROKED".length);
    const lightGray = firstPageText(makePdf([whiteText("LIGHTGRAY", "0.9 0.9 0.9 rg")]));
    assert.equal(lightGray.text, "LIGHTGRAY", "text a reader can still see was left out");
  });

  test("white text inside a group blended with Difference is visible (black on the page) and returned", () => {
    // White composited with Difference over the white page shows as black.
    const inner = `/GSn gs 1 1 1 rg ${text("WHITEDIFF")}`;
    const form =
      `<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency >> ` +
      `/Resources << /Font << /F1 3 0 R >> /ExtGState << /GSn << /BM /Normal >> >> >> ` +
      `/Length ${inner.length} >>\nstream\n${inner}\nendstream`;
    const page = firstPageText(
      makePdf(["q /GSd gs /Fm0 Do Q"], {
        resources: "/XObject << /Fm0 6 0 R >> /ExtGState << /GSd << /BM /Difference >> >>",
        extraObjects: [form],
      }),
    );
    assert.match(page.text, /WHITEDIFF/u, "visible white text in a Difference group was left out");
  });

  test("a region over white text on the plain page still counts its glyphs, so a redaction check refuses", () => {
    const pdf = makePdf([`${text("Visible heading", 100, 750)} ${whiteText("ACCOUNT 12345678")}`]);
    // 100..300 pt across and 690..720 pt up on a 612 x 792 page, in top-left percent.
    const region = { pageIndex: 0, left: (90 / 612) * 100, top: ((792 - 720) / 792) * 100, width: (220 / 612) * 100, height: (30 / 792) * 100 };
    const result = main.page_text(pdf, JSON.stringify({ regions: [region] }));
    assert.doesNotMatch(result.pages[0].text, /12345678/u);
    const [found] = result.regions;
    assert.equal(found.failure, null);
    assert.ok(found.glyphCount > 0, "the region does not see the white glyphs");
    assert.ok(found.hiddenGlyphCount > 0, "the white glyphs are not counted as hidden in the region");
    assert.equal(found.text.trim(), "", "hidden white text came back as region text");
  });
});

describe("page images and recognition flags (item 17)", () => {
  test("a scanned page needs recognition and has its image", () => {
    const pdf = scannedPdf();
    const page = main.page_images(pdf, "{}").pages[0];
    assert.equal(page.needsRecognition, true);
    assert.equal(page.imageAvailable, true);
    assert.deepEqual(page.images.map((image) => image.status), ["ok"]);
    const one = main.page_image(pdf, JSON.stringify({ pageIndex: 0, imageIndex: 0 }));
    assert.equal(one.image.status, "ok");
    assert.ok(one.bytes instanceof Uint8Array && one.bytes.length > 0);
  });

  test("text drawn as outlines needs recognition with no image, and is not empty (owner's condition)", () => {
    const pdf = makePdf([`0 0 0 rg 100 700 m 150 700 l 150 750 l h f 200 700 m 250 750 l 260 700 l h f`]);
    const images = main.page_images(pdf, "{}").pages[0];
    const textPage = firstPageText(pdf);
    assert.equal(images.needsRecognition, true);
    assert.equal(images.imageAvailable, false);
    assert.equal(images.empty, false);
    assert.equal(textPage.needsRecognition, true);
    assert.equal(textPage.empty, false);
  });

  test("a blank page is empty and needs no recognition", () => {
    const page = main.page_images(makePdf([""]), "{}").pages[0];
    assert.equal(page.empty, true);
    assert.equal(page.needsRecognition, false);
  });

  test("a scanned page with a native text header still needs recognition (mixed page)", () => {
    const pdf = makePdf([`q 612 0 0 700 0 0 cm /Im0 Do Q ${text("HEADER", 100, 750)}`], {
      resources: IMAGE_RESOURCES,
      extraObjects: [rgbImage()],
    });
    const page = main.page_images(pdf, "{}").pages[0];
    assert.equal(page.imageAvailable, true);
    assert.equal(page.needsRecognition, true, "the scanned body of a mixed page is not flagged");
  });

  test("a text page with a small picture (a logo, or a fifth of the page) needs no recognition (B9)", () => {
    // 100 x 50 pt is about 1% of the page; 306 x 316.8 pt is 20%.
    for (const [label, placement] of [
      ["logo", "q 100 0 0 50 450 720 cm /Im0 Do Q"],
      ["a fifth of the page", "q 306 0 0 316.8 150 300 cm /Im0 Do Q"],
    ]) {
      const body = [text("Annual report", 100, 700), text("Revenue grew in every quarter.", 100, 680)].join(" ");
      const pdf = makePdf([`${placement} ${body}`], { resources: IMAGE_RESOURCES, extraObjects: [rgbImage()] });
      const images = main.page_images(pdf, "{}").pages[0];
      const textPage = firstPageText(pdf);
      assert.equal(images.imageAvailable, true, label);
      assert.equal(images.needsRecognition, false, `${label}: page_images flags a text page`);
      assert.equal(textPage.needsRecognition, false, `${label}: page_text flags a text page`);
      assert.match(textPage.text ?? JSON.stringify(textPage), /Annual report/u, label);
    }
  });

  test("an image under two clipping paths whose intersection is empty is left out (DK-82 final check)", () => {
    const clips = "0 698 612 2 re 0 706 612 2 re W n 0 702 612 2 re 0 710 612 2 re W n";
    const pdf = makePdf([`q ${clips} q 100 0 0 100 50 650 cm /Im0 Do Q Q`], {
      resources: IMAGE_RESOURCES,
      extraObjects: [rgbImage()],
    });
    const page = main.page_images(pdf, "{}").pages[0];
    assert.equal(page.images.length, 0, "an image no clip lets through was listed");
    assert.equal(page.imageAvailable, false);
    assert.equal(page.leftOutImages, 1);
  });

  test("a text page whose full-page image is clipped to a logo needs no recognition (B9, visible coverage)", () => {
    const body = [text("Annual report", 100, 700), text("Revenue grew in every quarter.", 100, 680)].join(" ");
    const pdf = makePdf([`q 450 720 50 50 re W n 612 0 0 792 0 0 cm /Im0 Do Q ${body}`], {
      resources: IMAGE_RESOURCES,
      extraObjects: [rgbImage()],
    });
    assert.equal(main.page_images(pdf, "{}").pages[0].needsRecognition, false, "page_images counts the clipped-away image");
    assert.equal(firstPageText(pdf).needsRecognition, false, "page_text counts the clipped-away image");
  });

  test("an image over the byte limit is too_large in the manifest and in the image read, with no bytes", () => {
    const pdf = scannedPdf();
    const manifest = main.page_images(pdf, JSON.stringify({ maxImageBytes: 100 })).pages[0];
    assert.equal(manifest.images[0].status, "too_large");
    assert.equal(manifest.imageAvailable, false);
    const one = main.page_image(pdf, JSON.stringify({ pageIndex: 0, imageIndex: 0, maxImageBytes: 100 }));
    assert.equal(one.image.status, "too_large");
    assert.equal(one.bytes, null);
  });

  test("a pixel region maps back to the same pixels on rotations 0, 90, 180 and 270", () => {
    const region = { x: 10, y: 20, width: 30, height: 10 };
    for (const rotate of [0, 90, 180, 270]) {
      const page = main.page_images(scannedPdf(rotate), "{}").pages[0];
      const forward = main.map_page_region(
        JSON.stringify({ page: page.page, image: page.images[0], from: "pixels", region }),
      );
      const back = main.map_page_region(
        JSON.stringify({ page: page.page, image: page.images[0], from: "percent", region: forward.percent }),
      );
      assert.deepEqual(back.pixels, region, `rotation ${rotate}`);
    }
  });

  test("a one-pixel region stays one pixel", () => {
    const page = main.page_images(scannedPdf(), "{}").pages[0];
    const mapped = main.map_page_region(
      JSON.stringify({
        page: page.page,
        image: page.images[0],
        from: "pixels",
        region: { x: 3, y: 3, width: 1, height: 1 },
      }),
    );
    assert.deepEqual(mapped.pixels, { x: 3, y: 3, width: 1, height: 1 });
  });
});

// DK-82 round 7 (L1): opaque covers must be judged together, the same as
// clipping paths (F9). Today mark_covered checks each cover rectangle alone,
// so two rectangles that together cover a word, while neither alone contains
// the middle of a glyph, leave the text returned.
describe("page text leaves out text hidden by several opaque covers together (item 16, DK-82 L1)", () => {
  const BLACK = "0 0 0 rg";

  test("text under two opaque rectangles that together cover it is left out", () => {
    // SECRET at (100,700), 12pt. Two black bands meet at the glyph mid-line;
    // neither alone holds the middle 80% of a glyph, together they cover it.
    const page = firstPageText(
      makePdf([`${text("SECRET")}\n${BLACK} 96 703 70 8 re f 96 695 70 8 re f`]),
    );
    assert.doesNotMatch(page.text, /SECRET/, "covered text came back as page text");
    assert.equal(page.text.trim(), "", "part of the covered text came back");
    assert.ok(page.leftOut.covered >= "SECRET".length, "not every covered glyph was counted");
  });

  test("text under four opaque strips that tile it is left out", () => {
    const strips = [696, 700, 704, 707]
      .map((y) => `${BLACK} 96 ${y} 70 4 re f`)
      .join("\n");
    const page = firstPageText(makePdf([`${text("SECRET")}\n${strips}`]));
    assert.equal(page.text.trim(), "", "text tiled by several opaque strips came back");
    assert.ok(page.leftOut.covered >= "SECRET".length);
  });

  test("text under two opaque rectangles drawn inside a clip that holds it is left out", () => {
    const page = firstPageText(
      makePdf([`q 0 690 612 30 re W n ${text("SECRET")}\n${BLACK} 96 703 70 8 re f 96 695 70 8 re f Q`]),
    );
    assert.equal(page.text.trim(), "", "covered-under-clip text came back");
    assert.ok(page.leftOut.covered >= "SECRET".length);
  });

  test("visible text with no cover is still returned", () => {
    const page = firstPageText(makePdf([text("VISIBLE")]));
    assert.equal(page.text, "VISIBLE");
    assert.equal(page.hasVisibleText, true);
  });

  test("text a single opaque rectangle only partly overlaps is still returned", () => {
    // A cover that touches only the top sliver of the word leaves it readable.
    const page = firstPageText(makePdf([`${text("VISIBLE")}\n${BLACK} 96 708 80 6 re f`]));
    assert.match(page.text, /VISIBLE/, "text people can still read was dropped");
  });
});
