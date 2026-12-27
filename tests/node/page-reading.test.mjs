// DK-134: the built engine returns only what a reader sees, says why a page
// cannot be read, finds phrases, and says which pictures a viewer cannot draw.
// Fixtures: tests/fixtures/pdf-core/page-reading (see its README.md).

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";

const require = createRequire(import.meta.url);
const main = require("../../pdf-core/wasm/pkg/pdf_core_wasm.js");
const FIXTURES = join(dirname(fileURLToPath(import.meta.url)), "../fixtures/pdf-core/page-reading");

const fixture = (name) => new Uint8Array(readFileSync(join(FIXTURES, name)));
const filesIn = (folder) => readdirSync(join(FIXTURES, folder)).filter((name) => name.endsWith(".pdf"));

/**
 * Writes a PDF. `objects` maps names to a string, or to `{ dict, data }` for a
 * stream; `@name` is a reference. Each page is `{ content, resources, extra }`.
 */
const makePdf = (pages, extraObjects = {}) => {
  const objects = {
    catalog: "<< /Type /Catalog /Pages @pages >>",
    pages: `<< /Type /Pages /Count ${pages.length} /Kids [${pages.map((_, i) => `@page${i}`).join(" ")}] >>`,
    F1: "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  };
  pages.forEach(({ content, resources = "", extra = "", box = "0 0 612 792", fonts = "" }, index) => {
    objects[`page${index}`] =
      `<< /Type /Page /Parent @pages /MediaBox [${box}] ` +
      `/Resources << /Font << /F1 @F1 ${fonts} >> ${resources} >> /Contents @content${index} ${extra} >>`;
    objects[`content${index}`] = { dict: "", data: content };
  });
  Object.assign(objects, extraObjects);
  const names = Object.keys(objects);
  const resolve = (source) =>
    source.replace(/@([A-Za-z0-9]+)/gu, (_, name) => {
      assert.ok(names.includes(name), `no object ${name}`);
      return `${names.indexOf(name) + 1} 0 R`;
    });
  const parts = [Buffer.from("%PDF-1.7\n")];
  const offsets = [];
  let length = parts[0].length;
  const add = (bytes) => {
    parts.push(bytes);
    length += bytes.length;
  };
  names.forEach((name, index) => {
    offsets.push(length);
    const object = objects[name];
    add(Buffer.from(`${index + 1} 0 obj\n`));
    if (typeof object === "string") {
      add(Buffer.from(resolve(object), "latin1"));
    } else {
      const data = Buffer.isBuffer(object.data) ? object.data : Buffer.from(object.data, "latin1");
      add(Buffer.from(`<< ${resolve(object.dict)} /Length ${data.length} >>\nstream\n`, "latin1"));
      add(data);
      add(Buffer.from("\nendstream"));
    }
    add(Buffer.from("\nendobj\n"));
  });
  const xref = length;
  add(
    Buffer.from(
      `xref\n0 ${names.length + 1}\n0000000000 65535 f \n` +
        offsets.map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`).join("") +
        `trailer\n<< /Size ${names.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`,
    ),
  );
  return new Uint8Array(Buffer.concat(parts));
};

const text = (words, x = 100, y = 700, size = 12) => `BT /F1 ${size} Tf ${x} ${y} Td (${words}) Tj ET`;
const NEXT_PAGE = { content: text("NEXT PAGE") };

const grayPicture = (width, height, data = Buffer.alloc(width * height, 0x80), more = "") => ({
  dict:
    `/Type /XObject /Subtype /Image /Width ${width} /Height ${height} ` +
    `/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode ${more}`,
  data: deflateSync(data),
});
const PICTURE_RESOURCES = "/XObject << /Im @im >>";
/** 200 x 100 pt at (100, 600). */
const PICTURE = "q 200 0 0 100 100 600 cm /Im Do Q";

const readText = (pdf, options = {}) => main.page_text(pdf, JSON.stringify(options));
const listPictures = (pdf, options = {}) => main.page_images(pdf, JSON.stringify(options));
const readPicture = (pdf, options = {}) =>
  main.page_image(pdf, JSON.stringify({ pageIndex: 0, imageIndex: 0, ...options }));

describe("text a reader cannot see (DK-134 item 1)", () => {
  const SHOWN = [1, 28, 29, 30, 31, 32, 33];
  const UNCLEAR = [11, 24, 25, 26, 27];

  for (const name of filesIn("hidden-text")) {
    const number = Number(name.slice(0, 2));
    const expected = SHOWN.includes(number) ? "shows" : UNCLEAR.includes(number) ? "unclear" : "hidden";
    test(`${name}: ${expected}`, () => {
      const [page] = readText(fixture(`hidden-text/${name}`)).pages;
      assert.equal(page.text, expected === "shows" ? "SECRET" : "");
      assert.equal(page.reason === "visibility_unclear", expected === "unclear", `reason ${page.reason}`);
      const { invisible, clipped, covered } = page.leftOut;
      assert.equal(invisible + clipped + covered, expected === "hidden" ? 6 : 0, "letters counted as left out");
    });
  }

  test("a table of 10,000 shaded cells stays readable", () => {
    const cells = Array.from({ length: 10_000 }, (_, index) => {
      const x = (index % 50) * 12;
      const y = Math.floor(index / 50) * 3.9;
      return `0.95 g ${x} ${y} 12 3.9 re f 0 g ${text(String(index), x + 1, y + 1, 3)}`;
    });
    const [page] = readText(makePdf([{ content: cells.join("\n") }])).pages;
    assert.equal(page.reason, null);
    assert.equal(page.text.split(/\s+/u).length, 10_000);
  });
});

describe("pictures a reader cannot see in full (DK-134 item 1)", () => {
  const verdict = (content, extra = "", objects = {}) => {
    const pdf = makePdf([{ content, resources: PICTURE_RESOURCES, extra }], { im: grayPicture(20, 10), ...objects });
    const [page] = listPictures(pdf).pages;
    if (page.images.length === 0) {
      assert.equal(page.leftOutImages, 1);
      return "left out";
    }
    const { image, bytes } = readPicture(pdf);
    assert.equal(image.status, page.images[0].status);
    assert.equal(image.reason, page.images[0].reason);
    assert.equal(bytes !== null, image.status === "ok", "bytes only for a picture that shows in full");
    return image.reason ?? image.status;
  };
  const clipped = (first, second) => `q ${first} re W n ${second} re W n ${PICTURE} Q`;

  for (const [label, content, expected] of [
    ["fully visible", PICTURE, "ok"],
    ["behind two clips that touch", clipped("100 600 100 100", "200 600 100 100"), "left out"],
    ["behind two clips 0.01 pt apart", clipped("100 600 100 100", "200.01 600 99 100"), "left out"],
    ["behind two clips 0.02 pt apart", clipped("100 600 100 100", "200.02 600 99 100"), "left out"],
    ["behind clips that touch above each other", clipped("100 600 200 50", "100 650 200 50"), "left out"],
    ["half cropped by a clip", `q 100 600 100 100 re W n ${PICTURE} Q`, "partly_hidden"],
    ["half off the page", "q 200 0 0 100 -100 600 cm /Im Do Q", "partly_hidden"],
    ["under a black box over a part", `${PICTURE} 0 g 100 600 30 20 re f`, "partly_hidden"],
    ["under a white box over a part", `${PICTURE} 1 g 150 620 30 20 re f`, "partly_hidden"],
    ["under a line of 0.9 pt", `${PICTURE} 0 g 100 650 200 0.9 re f`, "ok"],
    ["over a box", `0 g 100 600 30 20 re f ${PICTURE}`, "ok"],
  ]) {
    test(`${label}: ${expected}`, () => assert.equal(verdict(content), expected));
  }

  const comment = (more) => `/Annots [<< /Type /Annot /Subtype /Square /F 4 /Rect [100 600 200 700] ${more} >>]`;
  test("a comment over a part hides it, and one without a drawing makes it unclear", () => {
    const drawing = { dict: "/Type /XObject /Subtype /Form /BBox [0 0 100 100]", data: "0 g 0 0 100 100 re f" };
    assert.equal(verdict(PICTURE, comment("/AP << /N @ap >>"), { ap: drawing }), "partly_hidden");
    assert.equal(verdict(PICTURE, comment("/IC [0 0 0]")), "visibility_unclear");
  });

  for (const name of filesIn("covered")) {
    test(`${name} gives no bytes`, () => {
      const { image, bytes } = readPicture(fixture(`covered/${name}`));
      assert.equal(bytes, null);
      assert.equal(image.reason, name.includes("without-drawing") ? "visibility_unclear" : "partly_hidden");
    });
  }
});

describe("the review comments on pull request 8 (DK-134 item 1)", () => {
  test("1: a filter name of 100 characters is listed in full", () => {
    const im = { dict: `/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /${"B".repeat(100)}`, data: "x" };
    const [image] = listPictures(makePdf([{ content: PICTURE, resources: PICTURE_RESOURCES }], { im })).pages[0].images;
    assert.deepEqual(image.filters, ["B".repeat(100)]);
    assert.equal(image.drawRefusal, "unsupported");
  });

  test("2: a region without width or height maps to no pixels", () => {
    const page = { box: { left: 0, bottom: 0, width: 612, height: 792 }, rotation: 0 };
    const image = { matrix: [612, 0, 0, 792, 0, 0], pixelWidth: 100, pixelHeight: 100 };
    const pixels = (region) => main.map_page_region(JSON.stringify({ page, image, from: "percent", region })).pixels;
    assert.equal(pixels({ left: 10, top: 10, width: 0, height: 5 }), null);
    assert.equal(pixels({ left: 10, top: 10, width: 5, height: 0 }), null);
    assert.notEqual(pixels({ left: 10, top: 10, width: 5, height: 5 }), null);
  });

  test("3: the list and the picture agree about the byte limit", () => {
    let seed = 1;
    const noise = Buffer.from(Array.from({ length: 40_000 }, () => (seed = (seed * 16_807) % 2_147_483_647) & 255));
    const pdf = makePdf([{ content: PICTURE, resources: PICTURE_RESOURCES }], { im: grayPicture(200, 200, noise) });
    const { length } = readPicture(pdf).bytes;
    for (const [maxImageBytes, status] of [[length - 1, "too_large"], [length, "ok"], [length + 1000, "ok"]]) {
      const [listed] = listPictures(pdf, { maxImageBytes }).pages[0].images;
      const read = readPicture(pdf, { maxImageBytes });
      assert.equal(listed.status, status);
      assert.equal(read.image.status, status);
      assert.equal(read.bytes === null, status !== "ok");
    }
  });

  test("4: a JPEG without picture data is corrupt and cannot be drawn", () => {
    const [image] = listPictures(fixture("review-comments/4-jpeg-header-only.pdf")).pages[0].images;
    assert.equal(image.status, "unreadable");
    assert.equal(image.reason, "corrupt_data");
    assert.equal(image.drawRefusal, "damaged");
  });

  test("5: region text counts toward the limit of its page only", () => {
    const content = Array.from({ length: 100 }, (_, line) => text("A".repeat(1000), 0, line * 7, 1)).join("\n");
    const regions = Array.from({ length: 300 }, () => ({ pageIndex: 0, left: 0, top: 0, width: 100, height: 100 }));
    const { pages } = readText(makePdf([{ content }, NEXT_PAGE]), { regions });
    assert.equal(pages[0].reason, "too_complex");
    assert.equal(pages[1].text, "NEXT PAGE");
  });

  for (const name of ["5-and-6-page-text-of-12-mb.pdf", "9-crash-with-20-kb.pdf"]) {
    test(`${name}: only page 1 is too complex`, () => {
      const pdf = fixture(`review-comments/${name}`);
      const { pages } = readText(pdf);
      assert.deepEqual(pages.map((page) => page.reason), ["too_complex", null]);
      assert.equal(pages[1].text, "NEXT PAGE");
      assert.deepEqual(listPictures(pdf).pages.map((page) => page.reason), ["too_complex", null]);
    });
  }

  test("7: cut content is damaged, content past the size limit is too complex", () => {
    const whole = deflateSync(Buffer.from(text("WORD ").repeat(500)));
    const reasonOf = (data) =>
      readText(makePdf([{ content: "" }, NEXT_PAGE], { content0: { dict: "/Filter /FlateDecode", data } })).pages.map(
        (page) => page.reason,
      );
    assert.deepEqual(reasonOf(whole.subarray(0, whole.length >> 1)), ["damaged", null]);
    assert.deepEqual(reasonOf(deflateSync(Buffer.alloc(300 * 1024 * 1024, 32))), ["too_complex", null]);
  });

  test("8: white text over an erased blue box is hidden, on the blue box it shows", () => {
    const blue = "0 0 1 rg 90 690 200 40 re f";
    const read = (content) => readText(makePdf([{ content }])).pages[0].text;
    assert.equal(read(`${blue} 1 g 90 690 200 40 re f 1 g ${text("GHOST")}`), "");
    assert.equal(read(`${blue} 1 g ${text("SHOWN")}`), "SHOWN");
  });

  test("10: text in an empty clip is left out", () => {
    for (const clip of ["100 700 0 0 re", "100 700 m 100 700 l", "100 690 200 0 re"]) {
      const [page] = readText(makePdf([{ content: `q ${clip} W n ${text("GONE")} Q ${text("Kept", 100, 500)}` }])).pages;
      assert.equal(page.text, "Kept", clip);
    }
  });
});

describe("where a phrase is (DK-134 item 2)", () => {
  const LINES = [
    "Above the line stands ordinary text here.",
    "The contract with Jane Doe ends in March and",
    "continues with the Harbour Tea Company Ltd.",
    "Below the line stands ordinary text here.",
  ];
  const find = (pdf, ...phrases) =>
    readText(pdf, { phrases: phrases.map((phrase) => ({ pageIndex: 0, text: phrase })) }).phrases;

  for (const rotate of [0, 90, 180, 270]) {
    test(`a page turned by ${rotate}: found, over two lines, and redacted alone`, () => {
      const content = LINES.map((line, index) => text(line, 100, 700 - index * 14)).join("\n");
      const pdf = makePdf([{ content, extra: `/Rotate ${rotate}` }]);
      const [name, twoLines, missing, part] = find(pdf, "Jane Doe", "March and continues", "Not there", "Jan");
      assert.equal(name.places.length, 1);
      assert.equal(twoLines.places.length, 1);
      assert.equal(twoLines.places[0].lines.length, 2);
      assert.deepEqual(missing.places, []);
      assert.deepEqual(part.places, [], "a part of a longer word was found");

      // pdftotext places "Jane Doe" from 194.7 to 246.1 pt on the baseline 686.
      const { points } = main.map_page_region(
        JSON.stringify({ page: readText(pdf).pages[0].page, from: "percent", region: name.places[0].lines[0].area }),
      );
      assert.ok(Math.abs(points.left - 194.7) < 0.5 && Math.abs(points.width - 51.4) < 0.5, JSON.stringify(points));
      assert.ok(points.bottom < 686 && points.bottom + points.height > 694, JSON.stringify(points));

      const areas = [name, twoLines].flatMap(({ places }) =>
        places.flatMap(({ lines }) => lines.map(({ redactArea }) => ({ pageIndex: 0, ...redactArea }))),
      );
      const redacted = readText(main.redact_pdf(pdf, JSON.stringify(areas))).pages[0].text;
      const expected = LINES.join(" ").replace("Jane Doe", "").replace("March and continues", "");
      assert.equal(redacted.replace(/\s+/gu, " "), expected.replace(/\s+/gu, " "));
    });
  }

  test("a word with a hyphen at the line end is found", () => {
    const pdf = makePdf([{ content: `${text("This is an agree-")} ${text("ment between us.", 100, 686)}` }]);
    assert.equal(find(pdf, "agreement")[0].places[0].lines.length, 2);
  });

  test("a covered or clipped phrase returns nothing, and a scan says why", () => {
    const covered = `${text("SECRET NAME")} 0 g 90 690 200 30 re f`;
    const clipped = `q 100 590 40 30 re W n 140 590 200 30 re W n ${text("CLIPPED NAME", 100, 600)} Q`;
    const pdf = makePdf([{ content: `${covered} ${clipped} ${text("Visible", 100, 500)}` }]);
    assert.deepEqual(find(pdf, "SECRET NAME", "CLIPPED NAME", "Visible").map(({ places }) => places.length), [0, 0, 1]);
    const [onScan] = find(fixture("scans/lzw.pdf"), "Harbour Tea");
    assert.deepEqual([onScan.places, onScan.reason], [[], "scan"]);
  });

  test("too many places fail the call, never a shortened list", () => {
    const content = Array.from({ length: 60 }, (_, line) => text("word ".repeat(20), 20, 780 - line * 12, 8)).join("\n");
    assert.throws(() => find(makePdf([{ content }]), "word", "word"), /resource_limit/u);
  });
});

describe("one reason for each page (DK-134 item 4)", () => {
  for (const name of filesIn("reasons")) {
    test(`${name}: page 1 says so, page 2 is read`, () => {
      const reason = name.replace(".pdf", "");
      const texts = readText(fixture(`reasons/${name}`)).pages;
      const pictures = listPictures(fixture(`reasons/${name}`)).pages;
      for (const pages of [texts, pictures]) {
        assert.deepEqual(pages.map((page) => page.reason), [reason, null]);
        assert.deepEqual(pages.map((page) => page.needsRecognition), [true, false]);
        const stops = ["damaged", "too_complex", "unsupported", "visibility_unclear"].includes(reason);
        assert.equal(pages[0].failure !== null, stops);
      }
      assert.equal(texts[1].text, "NEXT PAGE");
    });
  }

  test("a redaction check still counts the letters of an unclear page", () => {
    const regions = [{ pageIndex: 0, left: 0, top: 0, width: 100, height: 100 }];
    const [region] = readText(fixture("reasons/visibility_unclear.pdf"), { regions }).regions;
    assert.equal(region.failure, null);
    assert.equal(region.text, "");
    assert.ok(region.glyphCount > 0);
  });

  test("hasCommentText is set for text in comments and fields that a reader can see", () => {
    const written = {
      dict: "/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << /Font << /F1 @F1 >> >>",
      data: "BT /F1 10 Tf 2 5 Td (Hello) Tj ET",
    };
    const VISIBLE = 4;
    const HIDDEN = 2;
    const cases = [
      ["no comment", null, false],
      ["comment", `/Subtype /FreeText /F ${VISIBLE} /Contents (Hello) /AP << /N @ap >>`, true],
      ["hidden comment", `/Subtype /FreeText /F ${HIDDEN} /Contents (Hello) /AP << /N @ap >>`, false],
      ["note", `/Subtype /Text /F ${VISIBLE} /Contents (Hello)`, true],
      ["filled field", `/Subtype /Widget /FT /Tx /T (a) /F ${VISIBLE} /V (Hello) /AP << /N @ap >>`, true],
      ["hidden field", `/Subtype /Widget /FT /Tx /T (a) /F ${HIDDEN} /V (Hello) /AP << /N @ap >>`, false],
      ["link", `/Subtype /Link /F ${VISIBLE}`, false],
    ];
    for (const [label, annotation, expected] of cases) {
      const extra = annotation ? `/Annots [<< /Type /Annot /Rect [300 500 400 520] ${annotation} >>]` : "";
      const pdf = makePdf([{ content: text("Body"), extra }], { ap: written });
      const [page] = readText(pdf).pages;
      assert.equal(page.hasCommentText, expected, label);
      assert.equal(listPictures(pdf).pages[0].hasCommentText, expected, label);
      assert.equal(page.text, "Body", `${label}: its text is not read`);
    }
  });
});

describe("pictures a viewer cannot draw (DK-134 item 3)", () => {
  const refusals = (name) =>
    listPictures(fixture(name)).pages.map((page) => page.images.find((image) => image.drawRefusal)?.drawRefusal ?? null);

  for (const name of filesIn("scans")) {
    test(`${name} can be drawn`, () => assert.deepEqual(refusals(`scans/${name}`), [null]));
  }

  for (const name of filesIn("damaged")) {
    const expected =
      name === "ten-rows-short-is-fine.pdf" ? null : name === "unknown-format.pdf" ? "unsupported" : "damaged";
    test(`${name}: page 1 ${expected ?? "can be drawn"}, page 2 can be drawn`, () =>
      assert.deepEqual(refusals(`damaged/${name}`), [expected, null]));
  }

  for (const name of filesIn("hostile")) {
    test(`${name}: page 1 is too complex, page 2 is read`, () => {
      const pdf = fixture(`hostile/${name}`);
      const [first] = listPictures(pdf).pages;
      const refusal = first.reason === "too_complex" ? first.reason : first.images[0].drawRefusal;
      assert.equal(refusal, "too_complex");
      assert.equal(readText(pdf).pages[1].text, "SECOND PAGE");
    });
  }

  test("a cut JPEG cannot be drawn, a whole one can", () => {
    const whole = readFileSync(join(FIXTURES, "../../samples/jpg/file1.jpg"));
    const [width, height, components] = jpegSize(whole);
    const refusalOf = (data) => {
      const dict =
        `/Type /XObject /Subtype /Image /Width ${width} /Height ${height} /BitsPerComponent 8 /Filter /DCTDecode ` +
        `/ColorSpace ${components === 1 ? "/DeviceGray" : "/DeviceRGB"}`;
      return listPictures(makePdf([{ content: PICTURE, resources: PICTURE_RESOURCES }], { im: { dict, data } })).pages[0]
        .images[0].drawRefusal;
    };
    assert.equal(refusalOf(whole), null);
    assert.equal(refusalOf(whole.subarray(0, whole.length >> 1)), "damaged");
  });
});

/** Width, height and number of components from the frame header. */
const jpegSize = (jpeg) => {
  for (let at = 2; at < jpeg.length; ) {
    const marker = jpeg[at + 1];
    if (marker >= 0xc0 && marker <= 0xc2) return [jpeg.readUInt16BE(at + 7), jpeg.readUInt16BE(at + 5), jpeg[at + 9]];
    at += 2 + jpeg.readUInt16BE(at + 2);
  }
  throw new Error("no frame header");
};

/** Data as ASCII 85 text in lines of 60, as ReportLab writes it. */
const ascii85 = (bytes) => {
  let out = "";
  for (let at = 0; at < bytes.length; at += 4) {
    const group = bytes.subarray(at, at + 4);
    let value = 0;
    for (let index = 0; index < 4; index++) value = value * 256 + (group[index] ?? 0);
    if (value === 0 && group.length === 4) {
      out += "z";
      continue;
    }
    let letters = "";
    for (let index = 0; index < 5; index++) {
      letters = String.fromCharCode(33 + (value % 85)) + letters;
      value = Math.floor(value / 85);
    }
    out += letters.slice(0, group.length + 1);
  }
  return `${out}~>`.replace(/(.{60})/gsu, "$1\n");
};

describe("ordinary documents of the first fix round (DK-134)", () => {
  const FILTERS = "/Filter [/ASCII85Decode /FlateDecode]";
  const written = (content) => ascii85(deflateSync(Buffer.from(content)));
  const reportLab = (data) => makePdf([{ content: "" }, NEXT_PAGE], { content0: { dict: FILTERS, data } });
  const agreement = `${text("Signed by Jane Doe")} ${text("SECRET", 100, 600)} 0 g 90 590 80 30 re f`;

  test("a page as ReportLab writes it is read, and still hides what a reader cannot see", () => {
    const pdf = reportLab(written(agreement));
    const { pages, phrases } = readText(pdf, {
      phrases: [{ pageIndex: 0, text: "Jane Doe" }, { pageIndex: 0, text: "SECRET" }],
    });
    assert.deepEqual(pages.map((page) => page.text), ["Signed by Jane Doe", "NEXT PAGE"]);
    assert.deepEqual(phrases.map(({ places }) => places.length), [1, 0]);
    assert.deepEqual(listPictures(pdf).pages.map((page) => page.reason), [null, null]);
  });

  test("such a page is damaged when it is cut off, and too complex past the size limit", () => {
    const long = written(`${agreement}\n`.repeat(200));
    const reasons = (data) => readText(reportLab(data)).pages.map((page) => page.reason);
    assert.deepEqual(reasons(long.slice(0, long.length >> 1)), ["damaged", null]);
    assert.deepEqual(reasons(written(Buffer.alloc(300 * 1024 * 1024, 32))), ["too_complex", null]);
  });

  test("such a page is redacted like any other, also when its data is hexadecimal", () => {
    const hexadecimal = makePdf([{ content: "" }, NEXT_PAGE], {
      content0: { dict: "/Filter /ASCIIHexDecode", data: `${Buffer.from(agreement).toString("hex")}>` },
    });
    for (const pdf of [reportLab(written(agreement)), hexadecimal]) {
      const [phrase] = readText(pdf, { phrases: [{ pageIndex: 0, text: "Jane Doe" }] }).phrases;
      const areas = phrase.places.flatMap(({ lines }) =>
        lines.map(({ redactArea }) => ({ pageIndex: 0, ...redactArea })),
      );
      assert.equal(areas.length, 1);
      const report = main.redact_pdf_with_report(pdf, JSON.stringify(areas));
      assert.deepEqual(readText(report.pdf).pages.map((page) => page.text), ["Signed by", "NEXT PAGE"]);
    }
  });

  test("redaction refuses a page in a format that it cannot read", () => {
    const areas = JSON.stringify([{ pageIndex: 0, left: 10, top: 10, width: 30, height: 5 }]);
    assert.throws(() => main.redact_pdf(fixture("reasons/unsupported.pdf"), areas), /"code":"unsupported_feature"/u);
  });

  test("words in table cells that touch stay apart, although the edge cuts off the space", () => {
    const cell = (words, x, width) => `q ${x} 690 ${width} 20 re W n ${text(`${words} `, x, 695)} Q`;
    // "R0C0" in Helvetica 12 is 30.7 pt wide; the space after it is cut off.
    const pdf = makePdf([{ content: `${cell("R0C0", 100, 31.5)} ${cell("R0C1", 131.5, 31.5)} ${cell("R0C2", 163, 60)}` }]);
    const phrases = ["R0C0", "R0C1", "R0C1 R0C2"].map((phrase) => ({ pageIndex: 0, text: phrase }));
    const regions = [{ pageIndex: 0, left: 0, top: 0, width: 100, height: 100 }];
    const read = readText(pdf, { phrases, regions });
    assert.equal(read.pages[0].text, "R0C0 R0C1 R0C2");
    assert.equal(read.regions[0].text, "R0C0 R0C1 R0C2");
    assert.deepEqual(read.phrases.map(({ places }) => places.length), [1, 1, 1]);
  });

  test("a hidden word between two visible ones leaves a space, never its letters", () => {
    const content = `${text("One", 100)} 3 Tr ${text(" HIDDEN ", 122)} 0 Tr ${text("Two", 180)}`;
    assert.equal(readText(makePdf([{ content }])).pages[0].text, "One Two");
  });
});

describe("one extreme page never costs the others (DK-134 items 1 and 4)", () => {
  test("a page 64 billion points tall does not crash the engine", () => {
    const pdf = makePdf(
      [
        {
          box: "0 0 100 64000000000",
          content: "q 100 0 0 64000000000 0 0 cm /Im Do Q 0 g 10 10 50 50 re f",
          resources: PICTURE_RESOURCES,
        },
        NEXT_PAGE,
      ],
      { im: grayPicture(10, 10) },
    );
    assert.equal(listPictures(pdf).pages[1].reason, null);
  });

  test("60,000 see-through groups over one word are read or refused in time", () => {
    const group = {
      dict:
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency /I true >> " +
        "/Resources << /ExtGState << /Half << /ca 0.5 >> >> >>",
      data: "/Half gs 1 0 0 rg 90 690 200 40 re f",
    };
    const content = `${text("WORD")}\n${"/Fm Do\n".repeat(60_000)}`;
    const pdf = makePdf([{ content, resources: "/XObject << /Fm @fm >>" }, NEXT_PAGE], { fm: group });
    const started = performance.now();
    assert.equal(readText(pdf).pages[1].text, "NEXT PAGE");
    // The build before DK-134 needed 0.2 s.
    assert.ok(performance.now() - started < 3_000, `took ${Math.round(performance.now() - started)} ms`);
  });

  test("a long filter name is not copied for every place the picture stands", () => {
    // 256 KB and 200 places here; 5 MB and 1,000 places end the engine for
    // lack of memory.
    const im = {
      dict: `/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /${"A".repeat(256 * 1024)}`,
      data: "x",
    };
    const content = `${PICTURE}\n`.repeat(200);
    let names = 0;
    try {
      const { pages } = listPictures(makePdf([{ content, resources: PICTURE_RESOURCES }, NEXT_PAGE], { im }));
      names = pages.flatMap((page) => page.images.flatMap((image) => image.filters.join(""))).join("").length;
    } catch (error) {
      assert.match(String(error.message), /resource_limit/u);
    }
    assert.ok(names <= 4 * 1024 * 1024, `the answer holds ${Math.round(names / 1024 / 1024)} MB of filter names`);
  });

  const FORM = "/Type /XObject /Subtype /Form /BBox [0 0 612 792]";
  /** Reads both ways and returns the time in milliseconds; page 2 must be read. */
  const timeOf = (pdf) => {
    const started = performance.now();
    assert.equal(readText(pdf).pages[1].text, "NEXT PAGE");
    assert.equal(listPictures(pdf).pages[1].reason, null);
    return Math.round(performance.now() - started);
  };
  const drawForm = (times, objects) =>
    makePdf([{ content: "/Fm Do\n".repeat(times), resources: "/XObject << /Fm @fm >>" }, NEXT_PAGE], objects);

  test("a long filter name after the eighth is not copied for every mention", () => {
    // 1 MB and 1,000 mentions here; 5 MB end the engine for lack of memory.
    // A process of its own, because the memory of the engine never shrinks.
    const script = `
      const main = require(${JSON.stringify(require.resolve("../../pdf-core/wasm/pkg/pdf_core_wasm.js"))});
      const pages = main.page_images(new Uint8Array(require("node:fs").readFileSync(0)), "{}").pages;
      console.log(JSON.stringify([pages[1].reason, process.memoryUsage().rss]));`;
    const im = {
      dict: `/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter [${"/Fl ".repeat(8)}${"@name ".repeat(1000)}]`,
      data: "x",
    };
    const pdf = makePdf([{ content: PICTURE, resources: PICTURE_RESOURCES }, NEXT_PAGE], { im, name: `/${"A".repeat(1024 * 1024)}` });
    const [reason, memory] = JSON.parse(execFileSync(process.execPath, ["-e", script], { input: pdf, encoding: "utf8" }));
    assert.equal(reason, null);
    assert.ok(memory < 500 * 1024 * 1024, `took ${Math.round(memory / 1024 / 1024)} MB`);
  });

  test("a picture under 150 chains of 50 groups is judged or refused in time", () => {
    const DEPTH = 50;
    const objects = { im: grayPicture(1, 1) };
    for (let level = 0; level < DEPTH; level++) {
      const last = level === DEPTH - 1;
      objects[`form${level}`] = {
        dict:
          `${FORM} /Group << /S /Transparency /I true >> /Resources << ` +
          (last ? "/ExtGState << /Faint << /ca 0.0001 >> >> >>" : `/XObject << /Next @form${level + 1} >> >>`),
        data: last ? "/Faint gs 0 0 432 432 re f" : "/Next Do",
      };
    }
    const content = `q 432 0 0 432 0 0 cm /Im Do Q\n${"/Fm Do\n".repeat(150)}`;
    const page = { box: "0 0 432 432", content, resources: "/XObject << /Im @im /Fm @form0 >>" };
    // The build before DK-134 needed 0.1 s.
    const milliseconds = timeOf(makePdf([page, NEXT_PAGE], objects));
    assert.ok(milliseconds < 3_000, `took ${milliseconds} ms`);
  });

  test("a form as ReportLab writes it, drawn 20,000 times, is read or refused in time", () => {
    const data = " ".repeat(1024 * 1024) + ascii85(deflateSync(Buffer.from("q Q")));
    const fm = { dict: `${FORM} /Filter [/ASCII85Decode /FlateDecode]`, data };
    const milliseconds = timeOf(drawForm(20_000, { fm }));
    assert.ok(milliseconds < 3_000, `took ${milliseconds} ms`);
  });

  test("a form with 20,000 fonts, drawn 5,000 times, is read or refused in time", () => {
    const fonts = Array.from({ length: 20_000 }, (_, index) => `/Z${index} @F1`).join(" ");
    const fm = { dict: `${FORM} /Resources << /Font << ${fonts} >> >>`, data: "q Q" };
    const milliseconds = timeOf(drawForm(5_000, { fm }));
    assert.ok(milliseconds < 3_000, `took ${milliseconds} ms`);
  });
});

// --- Third fix round ------------------------------------------------------

const FORM_DICT = "/Type /XObject /Subtype /Form /BBox [0 0 612 792]";
const KEEP = text("Keep", 100, 100);
/** Text, reason and pictures of page 1, which both calls must agree about. */
const readPage = (pdf) => {
  const [page] = readText(pdf).pages;
  const [listed] = listPictures(pdf).pages;
  assert.equal(listed.reason, page.reason);
  const pictures = listed.images.map(({ imageIndex }) => readPicture(pdf, { imageIndex }));
  return { text: page.text, reason: page.reason, page, pictures: pictures.map(({ image, bytes }) => (bytes ? "ok" : image.reason)) };
};

describe("a picture too faint to see is not handed over (DK-134 round 3, A)", () => {
  const group = (content, objects) => ({
    dict: `${FORM_DICT} /Group << /S /Transparency >> /Resources << /XObject << /Im @im /In @inner >> /ExtGState << /G @state >> >>`,
    data: content,
    ...objects,
  });
  const withOpacity = (opacity, content, form, inner = PICTURE) =>
    makePdf([{ content: `${KEEP} ${content}`, resources: "/XObject << /Im @im /Fm @form >> /ExtGState << /G @state >>" }], {
      im: grayPicture(4, 4),
      state: `<< /ca ${opacity} >>`,
      form: group(form),
      inner: { dict: `${FORM_DICT} /Group << /S /Transparency >> /Resources << /XObject << /Im @im >> >>`, data: inner },
    });
  for (const [opacity, pictures] of [[0, []], [0.01, []], [0.03, []], [0.04, ["ok"]], [1, ["ok"]]]) {
    test(`opacity ${opacity}: ${pictures.length ? "handed over" : "left out"}`, () => {
      assert.deepEqual(readPage(withOpacity(opacity, `q /G gs ${PICTURE} Q`, "")).pictures, pictures, "its own");
      assert.deepEqual(readPage(withOpacity(opacity, "q /G gs /Fm Do Q", PICTURE)).pictures, pictures, "of its group");
    });
  }
  test("the opacities of nested groups count together", () => {
    assert.deepEqual(readPage(withOpacity(0.15, "q /G gs /Fm Do Q", "/G gs /In Do")).pictures, []);
    assert.deepEqual(readPage(withOpacity(0.5, "q /G gs /Fm Do Q", "/G gs /In Do")).pictures, ["ok"]);
  });
});

describe("layers (DK-134 round 3, B and C)", () => {
  const LAYERS = {
    on: "<< /Type /OCG /Name (On) >>",
    off: "<< /Type /OCG /Name (Off) >>",
    im: grayPicture(4, 4),
  };
  const CATALOG = "<< /Type /Catalog /Pages @pages /OCProperties << /OCGs [@on @off] /D << /Order [@on @off] /OFF [@off] >> >> >>";
  const inLayer = (layer, objects = {}) =>
    makePdf(
      [{ content: `${KEEP} /OC /L BDC ${text("LAYER")} ${PICTURE} EMC`, resources: "/Properties << /L @layer >> /XObject << /Im @im >>" }],
      { catalog: CATALOG, ...LAYERS, layer, ...objects },
    );
  const assertShows = (pdf, shows, label) => {
    const { text: words, reason, pictures } = readPage(pdf);
    assert.equal(reason, null, label);
    assert.equal(words.includes("LAYER"), shows, label);
    assert.deepEqual(pictures, shows ? ["ok"] : [], label);
  };

  test("a rule or a part of it may be stored as a reference", () => {
    const rule = "<< /Type /OCMD /VE @rule >>";
    assertShows(inLayer(rule, { rule: "[/Not @on]" }), false, "not on");
    assertShows(inLayer(rule, { rule: "[/Not @off]" }), true, "not off");
    assertShows(inLayer("<< /Type /OCMD /VE [/And @on @part] >>", { part: "[/Not @on]" }), false, "a part");
    assertShows(inLayer("<< /Type /OCMD /VE [/Or @off @part] >>", { part: "[/And @on @on]" }), true, "a part of /Or");
  });

  test("the four policies, with the list direct or as a reference", () => {
    for (const [policy, layers, shows] of [
      ["AnyOn", "@on @off", true], ["AllOn", "@on @off", false], ["AnyOff", "@on @off", true], ["AllOff", "@on @off", false],
      ["AllOff", "@off", true], ["AnyOff", "@on", false], ["AllOn", "@on null", true],
    ]) {
      assertShows(inLayer(`<< /Type /OCMD /OCGs [${layers}] /P /${policy} >>`), shows, `${policy} ${layers}`);
      assertShows(inLayer(`<< /Type /OCMD /OCGs @list /P /${policy} >>`, { list: `[${layers}]` }), shows, `${policy} @[${layers}]`);
    }
  });

  test("a rule that is too deep or unknown is unclear, never visible", () => {
    for (const rule of [`[/Not ${"[/And ".repeat(20)}@on${"]".repeat(20)}]`, "[/Not [/Xor @on @off]]"]) {
      const { text: words, reason, pictures } = readPage(inLayer(`<< /Type /OCMD /VE ${rule} >>`));
      assert.deepEqual([words, reason, pictures], ["", "visibility_unclear", ["visibility_unclear"]]);
    }
  });

  test("ordinary files with layers stay readable", () => {
    const watermark = (layer) => ({
      mark: { dict: `${FORM_DICT} /OC ${layer} /Resources << /Font << /F1 @F1 >> >>`, data: `0.5 g ${text("DRAFT", 200, 300, 40)}` },
    });
    const stamped = (objects) => makePdf([{ content: `${text("Agreement")} /Fm0 Do`, resources: "/XObject << /Fm0 @mark >>" }], { ...LAYERS, ...objects });
    const acrobat = watermark("<< /Type /OCMD /OCGs @on >>");
    assert.equal(readPage(stamped({ catalog: CATALOG, ...acrobat })).text, "Agreement\nDRAFT");
    assert.equal(readPage(stamped({ catalog: CATALOG, ...watermark("<< /Type /OCMD /OCGs @off >>") })).text, "Agreement");
    assert.equal(readPage(stamped(acrobat)).text, "Agreement\nDRAFT", "a page taken out of its file, without /OCProperties");

    const drawing =
      `${text("Plan", 100, 700)} /OC /A BDC ${text("Walls", 100, 600)} EMC /OC /B BDC ${text("Cables", 100, 500)} EMC ` +
      `/OC /C BDC ${text("Room 12", 100, 400)} EMC`;
    const resources = "/Properties << /A @on /B @off /C @on >>";
    assert.equal(readPage(makePdf([{ content: drawing, resources }], { catalog: CATALOG, ...LAYERS })).text, "Plan\nWalls\nRoom 12");
    assert.equal(readPage(makePdf([{ content: drawing, resources }], LAYERS)).text, "Plan\nWalls\nCables\nRoom 12");
  });
});

/** A white picture with a soft mask of `width` x `height`, over what is there. */
const maskedCover = (width, height, sample) => ({
  cover: grayPicture(1, 1, Buffer.from([255]), "/SMask @mask"),
  mask: grayPicture(width, height, Buffer.from(Array.from({ length: width * height }, (_, i) => sample(i % width, Math.floor(i / width))))),
});

describe("masks are read in full (DK-134 round 3, D)", () => {
  const under = (width, height, sample) =>
    readPage(
      makePdf([{ content: `${text("SECRET")} ${KEEP} q 300 0 0 60 90 685 cm /W Do Q`, resources: "/XObject << /W @cover >>" }], maskedCover(width, height, sample)),
    ).text;
  test("visible text under a fine pattern is read, covered text is not", () => {
    assert.equal(under(2000, 1, (x) => (x % 2 ? 0 : 255)), "SECRET\nKeep");
    assert.equal(under(2000, 1, (x) => (x % 2 ? 255 : 0)), "SECRET\nKeep");
    assert.equal(under(2000, 1, () => 0), "SECRET\nKeep");
    assert.equal(under(2000, 1, () => 255), "Keep");
  });

  test("a 1-bit checkerboard at 600 dpi hides nothing", () => {
    const [width, height] = [1600, 500];
    const row = width / 8;
    const bits = Buffer.alloc(row * height);
    for (let y = 0; y < height; y++) bits.fill(y % 2 ? 0x55 : 0xaa, y * row, (y + 1) * row);
    const objects = {
      cover: grayPicture(1, 1, Buffer.from([255]), "/SMask @mask"),
      mask: {
        dict: `/Type /XObject /Subtype /Image /Width ${width} /Height ${height} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode`,
        data: deflateSync(bits),
      },
    };
    const content = `${text("SECRET", 100, 700, 24)} q 192 0 0 60 90 685 cm /W Do Q`;
    assert.equal(readPage(makePdf([{ content, resources: "/XObject << /W @cover >>" }], objects)).text, "SECRET");
  });
});

describe("fonts and unknown letters (DK-134 round 3, E and F)", () => {
  const type0 = (more, descendant = "") => ({
    F2: `<< /Type /Font /Subtype /Type0 /BaseFont /Made /Encoding /Identity-H /DescendantFonts [@cid] ${more} >>`,
    cid:
      "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Made /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> " +
      `/DW 600 ${descendant} /FontDescriptor @about >>`,
    about: `<< /Type /FontDescriptor /FontName /Made /Flags 4 /FontBBox [0 -200 1000 800] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 ${descendant ? "/FontFile2 @program" : ""} >>`,
  });

  test("a font that unpacks to a very large size is not opened, and the page is read", () => {
    const map = "1 begincodespacerange <0000> <ffff> endcodespacerange 1 beginbfrange <0041> <0043> <0041> endbfrange";
    const packed = deflateSync(Buffer.alloc(200 * 1024 * 1024));
    const script = `
      const main = require(${JSON.stringify(require.resolve("../../pdf-core/wasm/pkg/pdf_core_wasm.js"))});
      const [page] = main.page_text(new Uint8Array(require("node:fs").readFileSync(0)), "{}").pages;
      console.log(JSON.stringify([page.text, page.reason, process.memoryUsage().rss]));`;
    for (const program of [
      { dict: "/Filter /FlateDecode", data: packed },
      { dict: "/Filter [/FlateDecode /FlateDecode]", data: deflateSync(packed) },
    ]) {
      const pdf = makePdf([{ content: "BT /F2 12 Tf 100 700 Td <004100420043> Tj ET", fonts: "/F2 @F2" }], {
        ...type0("/ToUnicode @map", "/CIDToGIDMap /Identity"),
        map: { dict: "", data: map },
        program,
      });
      const [words, reason, memory] = JSON.parse(execFileSync(process.execPath, ["-e", script], { input: pdf, encoding: "utf8" }));
      assert.deepEqual([words, reason], ["ABC", null]);
      assert.ok(memory < 300 * 1024 * 1024, `took ${Math.round(memory / 1024 / 1024)} MB`);
    }
  });

  test("unknown_letters from 20 unknown letters that are a fifth of the page, with the text kept", () => {
    for (const [known, unknown, reason] of [
      [10, 19, null], [10, 20, "unknown_letters"], [80, 20, "unknown_letters"], [81, 20, null], [80, 19, null], [500, 1, null],
    ]) {
      const content = `${text("A".repeat(known), 50, 700, 1)} BT /F2 1 Tf 50 600 Td <${"0041".repeat(unknown)}> Tj ET`;
      const result = readPage(makePdf([{ content, fonts: "/F2 @F2" }], type0("")));
      const label = `${known} known, ${unknown} unknown`;
      assert.deepEqual([result.text, result.reason], ["A".repeat(known), reason], label);
      assert.equal(result.page.failure, null, label);
      assert.equal(result.page.needsRecognition, reason !== null, label);
    }
  });
});

describe("small points of the third fix round (DK-134)", () => {
  test("a region beside a turned picture maps to no pixels", () => {
    const page = { box: { left: 0, bottom: 0, width: 612, height: 792 }, rotation: 0 };
    const image = { matrix: [100, 100, -100, 100, 100, 0], pixelWidth: 100, pixelHeight: 100 };
    const pixels = (region) => main.map_page_region(JSON.stringify({ page, image, from: "points", region })).pixels;
    assert.equal(pixels({ left: 210, bottom: 0, width: 10, height: 200 }), null);
    assert.notEqual(pixels({ left: 90, bottom: 90, width: 20, height: 20 }), null);
  });

  test("maxImageBytes also holds for the decoded samples", () => {
    const im = {
      dict: "/Type /XObject /Subtype /Image /Width 1000 /Height 1000 /ColorSpace /DeviceGray /BitsPerComponent 16 /Filter /FlateDecode",
      data: deflateSync(Buffer.alloc(2_000_000, 7)),
    };
    const pdf = makePdf([{ content: PICTURE, resources: PICTURE_RESOURCES }], { im });
    for (const [maxImageBytes, status] of [[1_500_000, "too_large"], [2_000_000, "ok"]]) {
      assert.equal(listPictures(pdf, { maxImageBytes }).pages[0].images[0].status, status);
      assert.equal(readPicture(pdf, { maxImageBytes }).image.status, status);
    }
  });
});

describe("a bar drawn tightly over the letters hides them (DK-134 item 1)", () => {
  // Height of the ink over the baseline and depth under it, in em.
  const WORDS = [
    ["TOTAL 4417", 0.73, 0.02],
    ["company", 0.55, 0.22],
    ["Kestrel", 0.75, 0.02],
  ];
  const FONTS = ["Helvetica", "Times-Roman", "Courier"];
  const page = (font, size, content, extra = "", objects = {}) =>
    readPage(
      makePdf([{ content: `${text("Above", 100, 700 + size * 1.2, size)} ${text("Below", 100, 700 - size * 1.2, size)} ${content}`, extra }], {
        F1: `<< /Type /Font /Subtype /Type1 /BaseFont /${font} /Encoding /WinAnsiEncoding >>`,
        ...objects,
      }),
    );

  for (const font of FONTS) {
    test(`${font}: a black bar, a white bar and a black comment with a margin of 1 pt at 12 pt and more`, () => {
      for (const size of [12, 18, 24]) {
        for (const [word, height, depth] of WORDS) {
          const bottom = 700 - depth * size - 1;
          const tall = (height + depth) * size + 2;
          const words = text(word, 100, 700, size);
          const label = `${word} at ${size} pt`;
          for (const colour of ["0 g", "1 g"]) {
            const { text: read } = page(font, size, `${words} ${colour} 90 ${bottom} 300 ${tall} re f`);
            assert.equal(read, "Above\nBelow", `${label}, bar ${colour}`);
          }
          const comment = `/Annots [<< /Type /Annot /Subtype /Square /F 4 /Rect [90 ${bottom} 390 ${bottom + tall}] /AP << /N @bar >> >>]`;
          const bar = { dict: `/Type /XObject /Subtype /Form /BBox [0 0 300 ${tall}]`, data: `0 g 0 0 300 ${tall} re f` };
          assert.equal(page(font, size, words, comment, { bar }).text, "Above\nBelow", `${label}, comment`);
        }
      }
    });

    test(`${font}: lines that a reader can still read stay`, () => {
      const word = text("Kestrel", 100, 700, 12);
      for (const [label, content] of [
        ["underlined", `${word} 0 g 100 698 40 0.6 re f`],
        ["struck through", `${word} 0 g 100 703.5 40 0.6 re f`],
        ["a box over the upper edge only", `${word} 0 g 90 707.5 60 6 re f`],
        ["a table line just above", `${word} 0 g 90 710 300 0.5 re f`],
      ]) {
        assert.match(page(font, 12, content).text, /Kestrel/u, label);
      }
    });
  }

  test("a phrase under the bar has no place", () => {
    const pdf = makePdf([{ content: `${text("Jane Doe")} 0 g 90 699 120 10.8 re f` }]);
    const [phrase] = readText(pdf, { phrases: [{ pageIndex: 0, text: "Jane Doe" }] }).phrases;
    assert.deepEqual(phrase.places, []);
  });
});

describe("what the third fix round changed by mistake (DK-134)", () => {
  test("a picture under a solid strip of 1.3 pt is partly hidden", () => {
    const content = `${PICTURE} q 200 0 0 100 100 600 cm /W Do Q`;
    const objects = { im: grayPicture(4, 4), ...maskedCover(600, 300, (x) => (x >= 300 && x <= 303 ? 255 : 0)) };
    const { pictures } = readPage(makePdf([{ content, resources: "/XObject << /Im @im /W @cover >>" }], objects));
    assert.equal(pictures[0], "partly_hidden");
  });

  test("white text on black stripes that are painted white again is hidden", () => {
    const stripes = { dict: "/Type /XObject /Subtype /Image /ImageMask true /Width 64 /Height 1 /BitsPerComponent 1", data: "UUUUUUUU" };
    const paint = (colour) => `q ${colour} 120 0 0 30 100 680 cm /M Do Q`;
    const content = `${paint("0 g")} ${paint("1 g")} 1 g ${text("SECRET")}`;
    assert.equal(readPage(makePdf([{ content, resources: "/XObject << /M @stripes >>" }], { stripes })).text, "");
  });

  test("a layer that only a viewer rule switches on cannot be told, also under /Not", () => {
    const read = (layer) => {
      const { text: words, reason } = readPage(
        makePdf([{ content: `/OC /L BDC ${text("LAYER")} EMC`, resources: "/Properties << /L @layer >>" }], {
          catalog:
            "<< /Type /Catalog /Pages @pages /OCProperties << /OCGs [@group] /D << /BaseState /OFF " +
            "/AS [<< /Event /View /Category [/View] /OCGs [@group] >>] >> >> >>",
          group: "<< /Type /OCG /Name (a) /Usage << /View << /ViewState /ON >> >> >>",
          layer,
        }),
      );
      return [words, reason];
    };
    assert.deepEqual(read("<< /Type /OCMD /VE [/Not @group] >>"), ["", "visibility_unclear"]);
    assert.deepEqual(read("<< /Type /OCMD /OCGs @group >>"), ["", "visibility_unclear"]);
  });

  test("white text over a box in a layer that cannot be told is not returned", () => {
    const layer = `<< /Type /OCMD /VE ${"[/Not ".repeat(17)}@group${"]".repeat(17)} >>`;
    const content = `/OC /L BDC 0 g 90 690 200 30 re f EMC 1 g ${text("SECRET")}`;
    const { text: words, reason } = readPage(
      makePdf([{ content, resources: "/Properties << /L @layer >>" }], { layer, group: "<< /Type /OCG /Name (a) >>" }),
    );
    assert.deepEqual([words, reason], ["", "visibility_unclear"]);
  });
});

describe("letters are judged where they have ink (DK-134 round 4)", () => {
  const turned = (degrees, content) => {
    const [cos, sin] = [Math.cos, Math.sin].map((of) => of((degrees * Math.PI) / 180).toFixed(5));
    return `${KEEP} q ${cos} ${sin} ${-sin} ${cos} 300 400 cm ${content} Q`;
  };

  test("a bar that is tight on all sides hides turned and mirrored words, an underline does not", () => {
    // "TOTAL 4417" in Helvetica 12 is 68.7 pt wide and 8.6 pt high.
    const word = text("TOTAL 4417", 0, 0);
    for (const degrees of [0, 30, 45, 90, 180, 270]) {
      assert.equal(readPage(makePdf([{ content: turned(degrees, `${word} 0 g -0.5 -0.5 69.7 9.8 re f`) }])).text, "Keep", `${degrees}`);
      assert.equal(readPage(makePdf([{ content: turned(degrees, `${word} 0 g 0 -2 68.7 0.7 re f`) }])).text, "Keep\nTOTAL 4417", `${degrees}`);
    }
    const mirrored = `${KEEP} q -1 0 0 1 300 400 cm ${word} 0 g -0.5 -0.5 69.7 9.8 re f Q`;
    assert.equal(readPage(makePdf([{ content: mirrored }])).text, "Keep");
  });

  test("thin letters and signs at the end of a word are hidden with it, and read without a bar", () => {
    for (const word of ["Bill", "Total.", "A1", "end,", "7%", "Il1", "-1.0"]) {
      const words = text(word, 100, 700, 24);
      assert.equal(readPage(makePdf([{ content: `${KEEP} ${words} 0 g 99.8 694.5 ${word.length * 15} 24 re f` }])).text, "Keep", word);
      assert.equal(readPage(makePdf([{ content: words }])).text, word);
    }
  });

  test("text that a table cell cuts off at the bottom keeps the page readable, also under its border", () => {
    const LINE = 700;
    for (let cut = 0; cut <= 7; cut += 0.25) {
      for (const border of [0, 0.5, 1]) {
        const edge = LINE + cut;
        const content =
          `${text("Customer name", 100, LINE + 12, 10)} q 95 ${edge} 200 40 re W n ${text("Total 4417", 100, LINE, 10)} Q ` +
          (border ? `${border} w 95 ${edge} m 295 ${edge} l S` : "");
        const { text: words, reason } = readPage(makePdf([{ content }]));
        const label = `cut ${cut} pt above the baseline, border ${border} pt`;
        assert.equal(reason, null, label);
        assert.ok(["Customer name\nTotal 4417", "Customer name"].includes(words), `${label}: ${words}`);
      }
    }
  });
});

describe("a line that a table cell cuts off at the bottom (DK-134 round 5)", () => {
  // Helvetica 10: small letters are 5.2 pt high, capitals 7.2 pt.
  const inCell = (words, cut, over = "") =>
    readPage(makePdf([{ content: `${text("First line", 100, 712, 10)} q 95 ${700 + cut} 200 40 re W n ${text(words, 100, 700, 10)} ${over} Q` }]));

  test("once nothing of its small letters shows, the whole line is left out, under every border", () => {
    for (const words of ["once more", "Total once 4417"]) {
      for (let cut = 5.25; cut <= 9; cut += 0.25) {
        for (const border of ["", "[3 2] 0 d 1 w", "[0.5 0.5] 0 d 0.5 w", "2.5 w", "6 w"]) {
          const over = border && `${border} 95 ${700 + cut} m 295 ${700 + cut} l S`;
          const { text: read, reason } = inCell(words, cut, over);
          assert.deepEqual([read, reason], ["First line", null], `${words}, cut ${cut}, ${border || "no border"}`);
        }
      }
    }
  });

  test("while most of its small letters shows, the line is read", () => {
    for (let cut = -4; cut <= 3; cut += 0.25) {
      assert.equal(inCell("Total once 4417", cut).text, "First line\nTotal once 4417", `cut ${cut}`);
    }
  });

  test("a tight bar in such a cell still hides the words", () => {
    for (let cut = -3; cut <= 3; cut += 0.25) {
      for (const words of ["once more", "TOTAL 4417"]) {
        const height = words === "once more" ? 5.6 : 7.4;
        assert.equal(inCell(words, cut, `0 g 99.5 699.6 60 ${height + 0.4} re f`).text, "First line", `${words}, cut ${cut}`);
      }
    }
  });
});

describe("a cut-off line in a font with known outlines, as browsers write it (DK-134)", () => {
  // Glyph and width of each letter in the embedded Carlito.
  const GLYPHS = {
    0: [394, 507], 1: [395, 507], 2: [396, 507], 5: [399, 507], T: [36, 487], o: [111, 527], t: [123, 335],
    a: [45, 479], l: [1104, 229], n: [109, 525], c: [49, 423], e: [59, 498], m: [108, 799], r: [117, 349], ".": [310, 252],
  };
  const hex = (glyph) => glyph.toString(16).padStart(4, "0");
  const program = readFileSync(join(FIXTURES, "../../../../office-core/fonts/carlito/Carlito-Regular.ttf"));
  const embedded = {
    F2: "<< /Type /Font /Subtype /Type0 /BaseFont /Carlito /Encoding /Identity-H /DescendantFonts [@cid] /ToUnicode @map >>",
    cid:
      "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Carlito /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> " +
      `/DW 500 /W [${Object.values(GLYPHS).map(([glyph, width]) => `${glyph} [${width}]`).join(" ")}] /CIDToGIDMap /Identity /FontDescriptor @about >>`,
    about:
      "<< /Type /FontDescriptor /FontName /Carlito /Flags 4 /FontBBox [0 -300 1000 1000] /ItalicAngle 0 /Ascent 952 /Descent -269 " +
      "/CapHeight 644 /StemV 80 /FontFile2 @program >>",
    map: {
      dict: "",
      data:
        "1 begincodespacerange <0000> <ffff> endcodespacerange 15 beginbfchar " +
        Object.entries(GLYPHS).map(([letter, [glyph]]) => `<${hex(glyph)}> <${hex(letter.charCodeAt(0))}>`).join(" ") +
        " endbfchar",
    },
    program: { dict: `/Filter /FlateDecode /Length1 ${program.length}`, data: deflateSync(program) },
  };
  const inCell = (word, cut, border) => {
    const show = `BT /F2 12 Tf 100 700 Td <${[...word].map((letter) => hex(GLYPHS[letter][0])).join("")}> Tj ET`;
    const line = border ? `${border} w 95 ${700 + cut} m 295 ${700 + cut} l S` : "";
    const content = `${text("First line", 100, 715, 10)} q 95 ${700 + cut} 200 40 re W n ${show} Q ${line}`;
    return readPage(makePdf([{ content, fonts: "/F2 @F2" }], embedded));
  };

  test("the line is read while its small letters show, and left out as a whole after that", () => {
    // At 12 pt the small letters of Carlito are 5.8 pt high, capitals 7.7 pt.
    for (const word of ["Total", "once", "12.50"]) {
      for (const border of [0, 0.5, 1.5]) {
        for (let cut = -3; cut <= 9; cut += 0.25) {
          const { text: read, reason } = inCell(word, cut, border);
          const label = `${word}, cut ${cut}, border ${border}`;
          assert.equal(reason, null, label);
          if (cut <= 3) assert.equal(read, `First line\n${word}`, label);
          else if (cut >= 5.75) assert.equal(read, "First line", label);
          else assert.ok(["First line", `First line\n${word}`].includes(read), `${label}: ${read}`);
        }
      }
    }
  });
});

describe("Arabic in a line that is cut off at the bottom (DK-134 round 6)", () => {
  // The codes a, b and c stand for the Arabic letters meem, hah and dal.
  const WORD = "\u0645\u062d\u062f";
  const arabic = {
    F2: "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode @map >>",
    map: { dict: "", data: "3 beginbfchar <61> <0645> <62> <062D> <63> <062F> endbfchar" },
  };
  const show = (font, words, x) => `BT /${font} 12 Tf ${x} 700 Td (${words}) Tj ET`;
  const read = (content) => readPage(makePdf([{ content, fonts: "/F2 @F2" }], arabic));
  const inCell = (content, cut, border) =>
    read(`q 95 ${700 + cut} 300 40 re W n ${content} Q ${border ? `${border} w 95 ${700 + cut} m 395 ${700 + cut} l S` : ""}`);

  test("it is left out above 0.25 font sizes, and numbers and Latin words in the line stay", () => {
    for (const border of [0, 0.5]) {
      for (let cut = -4; cut <= 4.5; cut += 0.25) {
        const { text: words, reason } = inCell(`${show("F2", "abc", 100)} ${show("F1", "Total 12.50", 150)}`, cut, border);
        const label = `cut ${cut}, border ${border}`;
        assert.equal(reason, null, label);
        assert.ok(words.includes("Total 12.50"), label);
        if (cut <= 2.5) assert.ok(words.includes(WORD), label);
        if (cut >= 3.5) assert.doesNotMatch(words, /[\u0600-\u06ff]/u, label);
      }
    }
  });

  test("in a line that is not cut off nothing changes", () => {
    const word = show("F2", "abc", 100);
    for (const [label, content, expected] of [
      ["plain", word, WORD],
      ["underlined", `${word} 0 g 100 698 40 0.6 re f`, WORD],
      ["struck through", `${word} 0 g 100 703 40 0.6 re f`, WORD],
      ["in a cell with room below", `q 95 690 300 40 re W n ${word} Q`, WORD],
      ["cut at the side", `q 90 690 60 40 re W n ${word} Q`, WORD],
      ["under a tight bar", `${word} 0 g 99 697 24 13 re f`, ""],
    ]) {
      const result = read(content);
      assert.deepEqual([result.text, result.reason === "visibility_unclear"], [expected, false], label);
    }
  });
});
