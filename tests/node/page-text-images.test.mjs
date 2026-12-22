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
  });

  test("text inside the hole of an even-odd clipping path is left out", () => {
    const page = firstPageText(
      makePdf([`q 0 0 612 792 re 90 690 200 30 re W* n ${text("SECRETCLIP")} Q`]),
    );
    assert.doesNotMatch(page.text, /SECRETCLIP/, "clipped-away text came back as page text");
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
