// DK-23: page tools, stamps, metadata and images-to-PDF through the Node
// build and the worker. Every export is checked for success, bad input,
// oversized input and protected input.
import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { readFileSync } from "node:fs";
import { inflateSync } from "node:zlib";
import { buildPdf } from "./helpers/synthetic-documents.mjs";

const require = createRequire(import.meta.url);
const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PKG = join(ROOT, "pdf-core", "wasm", "pkg");
const direct = require(PKG);
const { createPdfEngineWorker, EngineWorkerError } = require(join(PKG, "worker.js"));
const offlineFonts = require(join(ROOT, "packages", "doc-yantra-fonts"));

const MAX_INPUT_BYTES = 100 * 1024 * 1024;
const USER_PASSWORD = readFileSync(join(ROOT, "tests/fixtures/pdf-core/user-password.pdf"));
const OWNER_LOCKED = readFileSync(join(ROOT, "tests/fixtures/samples/pdf/owner-locked-empty-user-pw.pdf"));
const PNG = readFileSync(join(ROOT, "tests/fixtures/samples/png/file1.png"));
const JPG = readFileSync(join(ROOT, "tests/fixtures/samples/jpg/file1.jpg"));
const GIF = readFileSync(join(ROOT, "tests/fixtures/office-probes/images/pictures/gif.gif"));

function markedPdf(pages = 3) {
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  const kids = [];
  for (let n = 1; n <= pages; n++) {
    const pageNumber = objects.length + 1;
    const content = `BT /F1 24 Tf 72 720 Td (PAGE-${n}-SECRET) Tj ET`;
    kids.push(`${pageNumber} 0 R`);
    objects.push(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] ` +
        `/Resources << /Font << /F1 3 0 R >> >> /Contents ${pageNumber + 1} 0 R >>`,
    );
    objects.push(`<< /Length ${content.length} >>\nstream\n${content}\nendstream`);
  }
  objects[1] = `<< /Type /Pages /Kids [${kids.join(" ")}] /Count ${pages} >>`;
  return buildPdf(objects);
}

/** The file plus every stream body, inflated where it is Flate data. */
function recoverableText(bytes) {
  const pdf = Buffer.from(bytes);
  let text = pdf.toString("latin1");
  let cursor = 0;
  for (;;) {
    const start = pdf.indexOf("stream", cursor);
    if (start === -1) break;
    let bodyStart = start + "stream".length;
    if (pdf[bodyStart] === 0x0d) bodyStart++;
    if (pdf[bodyStart] === 0x0a) bodyStart++;
    const end = pdf.indexOf("endstream", bodyStart);
    if (end === -1) break;
    try {
      text += inflateSync(pdf.subarray(bodyStart, end)).toString("latin1");
    } catch {
      // not Flate data; the raw bytes are already part of `text`
    }
    cursor = end + "endstream".length;
  }
  return text;
}

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** A PNG that declares `width` x `height` but carries no pixel data. */
function pngHeader(width, height) {
  const ihdr = Buffer.alloc(25);
  ihdr.writeUInt32BE(13, 0);
  ihdr.write("IHDR", 4, "latin1");
  ihdr.writeUInt32BE(width, 8);
  ihdr.writeUInt32BE(height, 12);
  ihdr[16] = 8; // bit depth
  ihdr[17] = 2; // RGB
  ihdr.writeUInt32BE(crc32(ihdr.subarray(4, 21)), 21);
  const data = Buffer.from([0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
  const idat = Buffer.alloc(12 + data.length);
  idat.writeUInt32BE(data.length, 0);
  idat.write("IDAT", 4, "latin1");
  data.copy(idat, 8);
  idat.writeUInt32BE(crc32(idat.subarray(4, 8 + data.length)), 8 + data.length);
  return new Uint8Array(Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    ihdr,
    idat,
    Buffer.from([0, 0, 0, 0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82]),
  ]));
}

function directCode(run) {
  try {
    run();
  } catch (error) {
    return JSON.parse(error.message).code;
  }
  assert.fail("expected the export to throw");
}

const json = (value) => JSON.stringify(value);
const STAMP = { template: "Page {page} of {total}", position: "bottom-center", fontSizePt: 10, startAt: 1 };
const BATES = { prefix: "DK-", suffix: "", digits: 6, startAt: 7, position: "bottom-right", fontSizePt: 9 };

// Each PDF export with options that succeed on a three-page document.
const PDF_EXPORTS = [
  ["stamp_page_numbers", "stampPageNumbers", STAMP],
  ["stamp_bates", "stampBates", BATES],
  ["extract_pages", "extractPages", { pages: [3, 1] }],
  ["delete_pages", "deletePages", { pages: [2] }],
  ["reorder_pages", "reorderPages", { order: [3, 1, 2] }],
  ["rotate_pages", "rotatePages", { pages: [2], degrees: 90 }],
  ["split_pdf", "splitPdf", {}],
  ["get_metadata", "getMetadata", {}],
  ["set_metadata", "setMetadata", { title: "Board pack", author: "Asha", keywords: null }],
];
const WRITE_EXPORTS = PDF_EXPORTS.filter(([name]) => name !== "get_metadata");

const BAD_OPTIONS = [
  ["stamp_page_numbers", { ...STAMP, position: "middle" }],
  ["stamp_page_numbers", { ...STAMP, fontSizePt: 100 }],
  ["stamp_page_numbers", { ...STAMP, template: "" }],
  ["stamp_bates", { ...BATES, digits: 0 }],
  ["stamp_bates", { ...BATES, digits: 17 }],
  ["stamp_bates", { ...BATES, prefix: "{total}" }],
  ["extract_pages", { pages: [] }],
  ["extract_pages", { pages: [0] }],
  ["extract_pages", { pages: [4] }],
  ["delete_pages", { pages: [1, 2, 3] }],
  ["delete_pages", { pages: [9] }],
  ["reorder_pages", { order: [1, 1, 2] }],
  ["reorder_pages", { order: [1, 2] }],
  ["rotate_pages", { pages: [1], degrees: 45 }],
  ["rotate_pages", { pages: [], degrees: 90 }],
  ["rotate_pages", { pages: [0], degrees: 90 }],
  ["set_metadata", { title: 7 }],
  ["set_metadata", { colour: "red" }],
  ["split_pdf", { pages: [1] }],
];

describe("PDF exports through the Node build", () => {
  const pdf = markedPdf();

  test("each export succeeds", () => {
    const stamped = recoverableText(direct.stamp_page_numbers(pdf, json(STAMP)));
    assert.match(stamped, /\(Page 2 of 3\) Tj/u);
    assert.match(recoverableText(direct.stamp_bates(pdf, json(BATES))), /\(DK-000009\) Tj/u);

    const extracted = direct.extract_pages(pdf, json({ pages: [3, 1] }));
    assert.equal(direct.page_count(extracted), 2);
    const extractedText = recoverableText(extracted);
    assert.match(extractedText, /PAGE-3-SECRET/u);
    assert.doesNotMatch(extractedText, /PAGE-2-SECRET/u);

    const deleted = direct.delete_pages(pdf, json({ pages: [2] }));
    assert.equal(direct.page_count(deleted), 2);
    assert.doesNotMatch(recoverableText(deleted), /PAGE-2-SECRET/u);

    const reordered = direct.reorder_pages(pdf, json({ order: [3, 1, 2] }));
    const first = recoverableText(direct.extract_pages(reordered, json({ pages: [1] })));
    assert.match(first, /PAGE-3-SECRET/u);
    assert.doesNotMatch(first, /PAGE-1-SECRET/u);

    const rotated = direct.rotate_pages(pdf, json({ pages: [2], degrees: 90 }));
    assert.match(recoverableText(rotated), /\/Rotate 90/u);

    const parts = direct.split_pdf(pdf, "{}");
    assert.ok(Array.isArray(parts));
    assert.equal(parts.length, 3);
    parts.forEach((part, index) => {
      assert.ok(part instanceof Uint8Array);
      assert.equal(direct.page_count(part), 1);
      const text = recoverableText(part);
      for (let n = 1; n <= 3; n++) {
        assert.equal(text.includes(`PAGE-${n}-SECRET`), n === index + 1, `part ${index + 1}, page ${n}`);
      }
    });

    const updated = direct.set_metadata(pdf, json({ title: "Board pack", author: "Asha", keywords: null }));
    assert.deepEqual(direct.get_metadata(updated, "{}"), {
      title: "Board pack",
      author: "Asha",
      subject: null,
      keywords: null,
      creator: null,
      producer: null,
      hasXmp: false,
    });

    const pictures = direct.images_to_pdf([PNG, JPG, GIF], json({ pageSize: "a4", marginPt: 36 }));
    assert.equal(direct.page_count(pictures), 3);
  });

  test("images_to_pdf clamps a margin too wide for the page", () => {
    // Letter is 612 x 792 pt; like the other generators, a margin clamps to a
    // third of the short edge, so the picture is never mirrored or empty.
    const clamped = 612 / 3;
    for (const marginPt of [306, 400]) {
      const text = recoverableText(direct.images_to_pdf([PNG], json({ marginPt })));
      const match = /(-?[\d.]+) 0 0 (-?[\d.]+) (-?[\d.]+) (-?[\d.]+) cm\s*\/Im0 Do/u.exec(text);
      assert.ok(match, `marginPt ${marginPt}: the picture is drawn`);
      const [width, height, x, y] = match.slice(1).map(Number);
      assert.ok(width > 0 && height > 0, `marginPt ${marginPt}: ${match[0]}`);
      assert.ok(x >= clamped - 0.5 && y >= clamped - 0.5, `marginPt ${marginPt}: ${match[0]}`);
      assert.ok(x + width <= 612 - clamped + 0.5 && y + height <= 792 - clamped + 0.5, `marginPt ${marginPt}: ${match[0]}`);
      assert.ok(
        Math.abs(width - (612 - 2 * clamped)) < 0.5 || Math.abs(height - (792 - 2 * clamped)) < 0.5,
        `marginPt ${marginPt}: the picture fills the clamped box: ${match[0]}`,
      );
    }
  });

  test("bad input gives invalid_input", () => {
    const notPdf = new TextEncoder().encode("plain text, not a PDF");
    for (const [name, , options] of PDF_EXPORTS) {
      assert.equal(directCode(() => direct[name](notPdf, json(options))), "invalid_input", `${name}: not a PDF`);
      assert.equal(directCode(() => direct[name](pdf, "{not json")), "invalid_input", `${name}: bad JSON`);
    }
    for (const [name, options] of BAD_OPTIONS) {
      assert.equal(directCode(() => direct[name](pdf, json(options))), "invalid_input", `${name} ${json(options)}`);
    }
    assert.equal(directCode(() => direct.images_to_pdf([], "{}")), "invalid_input");
    assert.equal(directCode(() => direct.images_to_pdf([new TextEncoder().encode("not an image")], "{}")), "invalid_input");
    assert.equal(directCode(() => direct.images_to_pdf([PNG], json({ pageSize: "tabloid" }))), "invalid_input");
  });

  test("oversized input gives resource_limit", () => {
    const huge = new Uint8Array(MAX_INPUT_BYTES + 1);
    for (const [name, , options] of PDF_EXPORTS) {
      assert.equal(directCode(() => direct[name](huge, json(options))), "resource_limit", name);
    }
    assert.equal(directCode(() => direct.images_to_pdf([huge], "{}")), "resource_limit");

    const tooManyPages = markedPdf(1001);
    assert.equal(directCode(() => direct.split_pdf(tooManyPages, "{}")), "resource_limit");
    assert.equal(directCode(() => direct.images_to_pdf(new Array(1001).fill(PNG), "{}")), "resource_limit");
    const seventyMiB = new Uint8Array(70 * 1024 * 1024);
    assert.equal(directCode(() => direct.images_to_pdf([seventyMiB, seventyMiB, seventyMiB], "{}")), "resource_limit");
    const big = pngHeader(7000, 7000);
    assert.equal(directCode(() => direct.images_to_pdf([big, big, big, big], "{}")), "resource_limit");
  });

  test("oversized input is refused before it is copied into wasm, in both generated targets", () => {
    const oversized = {
      byteLength: MAX_INPUT_BYTES + 1,
      get length() {
        throw new Error("wasm input copy was attempted");
      },
    };
    for (const [name, , options] of PDF_EXPORTS) {
      assert.throws(
        () => direct[name](oversized, json(options)),
        /PDF is 104857601 bytes, over the 100 MiB in-process limit/u,
        name,
      );
    }
    assert.throws(
      () => direct.images_to_pdf([oversized], "{}"),
      /picture is 104857601 bytes, over the 100 MiB in-process limit/u,
    );

    const guarded = [
      ...PDF_EXPORTS.map(([name]) => [
        `function ${name}(pdf, options_json)`,
        "guardPdfOptionsInput(pdf, options_json);",
        "passArray8ToWasm0(pdf",
      ]),
      ["function images_to_pdf(images, options_json)", "guardImagesInput(images, options_json);", "passArrayJsValueToWasm0(images"],
    ];
    for (const relative of ["pdf_core_wasm.js", "web/pdf_core_wasm.js"]) {
      const source = readFileSync(join(PKG, relative), "utf8");
      for (const [signature, guard, copy] of guarded) {
        const functionAt = source.indexOf(signature);
        const guardAt = source.indexOf(guard, functionAt);
        const copyAt = source.indexOf(copy, functionAt);
        assert.notEqual(functionAt, -1, `${relative}: ${signature} missing`);
        assert.ok(guardAt > functionAt, `${relative}: ${signature} has no pre-copy guard`);
        assert.ok(copyAt > guardAt, `${relative}: ${signature} copies its input before the guard`);
      }
    }
  });

  test("protected files are refused on writes and read when they open without a password", () => {
    for (const [name, , options] of WRITE_EXPORTS) {
      for (const [label, bytes] of [["user password", USER_PASSWORD], ["owner password only", OWNER_LOCKED]]) {
        assert.equal(directCode(() => direct[name](bytes, json(options))), "password_protected", `${name}: ${label}`);
      }
    }
    assert.equal(directCode(() => direct.get_metadata(USER_PASSWORD, "{}")), "password_protected");
    const metadata = direct.get_metadata(OWNER_LOCKED, "{}");
    assert.equal(typeof metadata.hasXmp, "boolean");
  });
});

describe("PDF exports through the worker", () => {
  const pdf = markedPdf();
  const fontProvider = {
    async resolve(file) {
      return { bytes: offlineFonts.readFont(file) };
    },
  };

  async function withWorker(run) {
    const worker = createPdfEngineWorker({ fontProvider });
    try {
      return await run(worker);
    } finally {
      await worker.close();
    }
  }

  async function workerCode(promise) {
    try {
      await promise;
    } catch (error) {
      assert.ok(error instanceof EngineWorkerError, `expected EngineWorkerError, got ${error}`);
      return error.code;
    }
    assert.fail("expected the worker call to reject");
  }

  test("each operation succeeds", async () => {
    await withWorker(async (worker) => {
      assert.match(recoverableText(await worker.stampPageNumbers({ pdf, optionsJson: json(STAMP) })), /\(Page 3 of 3\) Tj/u);
      assert.match(recoverableText(await worker.stampBates({ pdf, optionsJson: json(BATES) })), /\(DK-000007\) Tj/u);
      const devanagari = await worker.stampPageNumbers({ pdf, optionsJson: json({ ...STAMP, template: "पृष्ठ {page}" }) });
      assert.equal(direct.page_count(devanagari), 3);
      assert.equal(direct.page_count(await worker.extractPages({ pdf, optionsJson: json({ pages: [2] }) })), 1);
      assert.equal(direct.page_count(await worker.deletePages({ pdf, optionsJson: json({ pages: [1] }) })), 2);
      assert.equal(direct.page_count(await worker.reorderPages({ pdf, optionsJson: json({ order: [2, 3, 1] }) })), 3);
      assert.match(recoverableText(await worker.rotatePages({ pdf, optionsJson: json({ pages: [1], degrees: 180 }) })), /\/Rotate 180/u);
      const parts = await worker.splitPdf({ pdf });
      assert.equal(parts.length, 3);
      assert.ok(parts.every((part) => part instanceof Uint8Array));
      const updated = await worker.setMetadata({ pdf, optionsJson: json({ subject: "Minutes" }) });
      const metadata = await worker.getMetadata({ pdf: updated });
      assert.equal(metadata.subject, "Minutes");
      assert.equal(metadata.hasXmp, false);
      const pictures = await worker.imagesToPdf({ images: [PNG, GIF], optionsJson: json({ pageSize: "letter" }) });
      assert.equal(direct.page_count(pictures), 2);
    });
  });

  test("bad, oversized and protected input give typed errors", async () => {
    await withWorker(async (worker) => {
      const notPdf = new TextEncoder().encode("plain text, not a PDF");
      const huge = new Uint8Array(MAX_INPUT_BYTES + 1);
      for (const [, method, options] of PDF_EXPORTS) {
        assert.equal(await workerCode(worker[method]({ pdf: notPdf, optionsJson: json(options) })), "invalid_input", method);
        assert.equal(await workerCode(worker[method]({ pdf, optionsJson: "[1]" })), "invalid_input", `${method}: options must be an object`);
        assert.equal(await workerCode(worker[method]({ pdf: huge, optionsJson: json(options) })), "resource_limit", method);
      }
      for (const [, method, options] of WRITE_EXPORTS) {
        assert.equal(await workerCode(worker[method]({ pdf: USER_PASSWORD, optionsJson: json(options) })), "password_protected", method);
        assert.equal(await workerCode(worker[method]({ pdf: OWNER_LOCKED, optionsJson: json(options) })), "password_protected", method);
      }
      assert.equal(await workerCode(worker.getMetadata({ pdf: USER_PASSWORD })), "password_protected");
      assert.equal(typeof (await worker.getMetadata({ pdf: OWNER_LOCKED })).hasXmp, "boolean");
      assert.equal(await workerCode(worker.rotatePages({ pdf, optionsJson: json({ pages: [1], degrees: 45 }) })), "invalid_input");
      assert.equal(await workerCode(worker.splitPdf({ pdf: markedPdf(1001) })), "resource_limit");
      assert.equal(await workerCode(worker.imagesToPdf({ images: [] })), "invalid_input");
      assert.equal(await workerCode(worker.imagesToPdf({ images: new Array(1001).fill(PNG) })), "resource_limit");
      assert.equal(await workerCode(worker.imagesToPdf({ images: [huge] })), "resource_limit");
      const big = pngHeader(7000, 7000);
      assert.equal(await workerCode(worker.imagesToPdf({ images: [big, big, big, big] })), "resource_limit");
    });
  });
});
