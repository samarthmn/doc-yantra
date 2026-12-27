import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { readFileSync } from "node:fs";
import zlib from "node:zlib";

const require = createRequire(import.meta.url);
const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "..", "..");
const main = require(join(ROOT, "pdf-core", "wasm", "pkg"));

function isPdf(bytes) {
  return Buffer.from(bytes.subarray(0, 5)).toString("latin1") === "%PDF-";
}

// Direct (non-worker) glue callers receive the machine envelope the wasm
// boundary serializes into the error message: {"dy":1,"code":…,"message":…}.
// Identity is asserted on the code; the legacy prose lives in envelope.message.

function drawnText(bytes) {
  const pdf = Buffer.from(bytes);
  const streamMarker = Buffer.from("stream");
  const endMarker = Buffer.from("endstream");
  let cursor = 0;
  let text = "";

  for (;;) {
    const streamAt = pdf.indexOf(streamMarker, cursor);
    if (streamAt === -1) break;
    let dataAt = streamAt + streamMarker.length;
    if (pdf[dataAt] === 0x0d) dataAt++;
    if (pdf[dataAt] === 0x0a) dataAt++;
    const endAt = pdf.indexOf(endMarker, dataAt);
    if (endAt === -1) break;
    const data = pdf.subarray(dataAt, endAt);
    try {
      text += zlib.inflateSync(data).toString("latin1");
    } catch {
      text += data.toString("latin1");
    }
    cursor = endAt + endMarker.length;
  }
  return text;
}

function buildPdf(objects, trailerExtra = "") {
  let body = "%PDF-1.7\n";
  const offsets = [0];
  for (let index = 0; index < objects.length; index++) {
    offsets.push(Buffer.byteLength(body, "latin1"));
    body += `${index + 1} 0 obj\n${objects[index]}\nendobj\n`;
  }
  const xrefAt = Buffer.byteLength(body, "latin1");
  body += `xref\n0 ${objects.length + 1}\n`;
  body += "0000000000 65535 f \n";
  for (const offset of offsets.slice(1)) {
    body += `${String(offset).padStart(10, "0")} 00000 n \n`;
  }
  body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R ${trailerExtra}>>\n`;
  body += `startxref\n${xrefAt}\n%%EOF\n`;
  return new Uint8Array(Buffer.from(body, "latin1"));
}

function type3Pdf() {
  const content = "BT /F3 24 Tf 72 720 Td (aaa) Tj ET";
  const charProc = "750 0 0 0 750 750 d1 0 0 750 750 re f";
  return buildPdf([
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F3 5 0 R >> >> >>",
    `<< /Length ${Buffer.byteLength(content)} >>\nstream\n${content}\nendstream`,
    "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 750 750] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /square 6 0 R >> /Encoding << /Type /Encoding /Differences [97 /square] >> /FirstChar 97 /LastChar 97 /Widths [750] >>",
    `<< /Length ${Buffer.byteLength(charProc)} >>\nstream\n${charProc}\nendstream`,
  ]);
}

function partialRedactionPdf(secret, survivor) {
  const content = [
    `BT /F1 24 Tf 72 720 Td (${secret}) Tj ET`,
    `BT /F1 24 Tf 72 100 Td (${survivor}) Tj ET`,
  ].join("\n");
  return buildPdf([
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${Buffer.byteLength(content)} >>\nstream\n${content}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  ]);
}

const fullPage = JSON.stringify([
  { pageIndex: 0, left: 0, top: 0, width: 100, height: 100 },
]);

const topBand = JSON.stringify([
  { pageIndex: 0, left: 0, top: 0, width: 100, height: 15 },
]);

const DOCUMENT_WARNING_CODES = [
  "attachments_removed",
  "bookmarks_removed",
  "document_info_removed",
  "named_destinations_removed",
  "page_labels_removed",
  "piece_info_removed",
  "thumbnails_removed",
  "xmp_metadata_removed",
];

function stream(data, dict = "") {
  return `<< ${dict} /Length ${Buffer.byteLength(data, "latin1")} >>\nstream\n${data}\nendstream`;
}

// The secret is drawn under the top band and copied into every kind of
// hidden document data redaction removes (DK-24).
function hiddenCopiesPdf(secret) {
  const content = [
    `BT /F1 24 Tf 72 720 Td (${secret}) Tj ET`,
    "BT /F1 12 Tf 72 100 Td (Kept line outside the redaction) Tj ET",
  ].join("\n");
  const xmp = `<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><dc:title>${secret}</dc:title></x:xmpmeta><?xpacket end="w"?>`;
  return buildPdf(
    [
      `<< /Type /Catalog /Pages 2 0 R /Metadata 6 0 R /Outlines 7 0 R /AF [9 0 R] /PageLabels << /Nums [0 << /S /D /P (${secret}-) >>] >> /Names << /EmbeddedFiles << /Names [(${secret}.txt) 9 0 R] >> /Dests << /Names [(${secret}) [3 0 R /Fit]] >> >> >>`,
      "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Thumb 11 0 R /PieceInfo << /DocYantraTest << /LastModified (D:20260101000000Z) /Private (${secret}) >> >> /LastModified (D:20260101000000Z) /Annots [12 0 R 14 0 R] >>`,
      stream(content),
      "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
      stream(xmp, "/Type /Metadata /Subtype /XML"),
      "<< /Type /Outlines /First 8 0 R /Last 8 0 R /Count 1 >>",
      `<< /Title (${secret}) /Parent 7 0 R /Dest [3 0 R /Fit] >>`,
      `<< /Type /Filespec /F (${secret}.txt) /EF << /F 10 0 R >> >>`,
      stream(`attachment: ${secret}`, "/Type /EmbeddedFile"),
      stream(secret, `/Width ${secret.length} /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8`),
      `<< /Type /Annot /Subtype /FileAttachment /Rect [400 40 420 60] /FS 9 0 R /Contents (${secret}) >>`,
      `<< /Title (${secret}) /Author (${secret}) >>`,
      `<< /Type /Annot /Subtype /Link /Rect [72 95 300 115] /Border [0 0 0] /Dest (${secret}) >>`,
    ],
    "/Info 13 0 R ",
  );
}

function secretForms(secret) {
  const utf16be = Buffer.from(secret, "utf16le").swap16();
  return [Buffer.from(secret, "latin1"), utf16be, Buffer.from(secret, "utf16le")];
}

function containsSecret(bytes, secret) {
  const raw = Buffer.from(bytes);
  const decoded = Buffer.from(drawnText(bytes), "latin1");
  return secretForms(secret).some((form) => raw.includes(form) || decoded.includes(form));
}

function engineError(fn) {
  try {
    fn();
  } catch (error) {
    return JSON.parse(error.message);
  }
  assert.fail("expected the engine to refuse");
}

describe("redact_pdf", () => {
  test("removes target text and returns a valid, sane-sized PDF", () => {
    const secret = "WASM-REDACT-SECRET-91f";
    const input = main.text_to_pdf(secret);
    assert.ok(drawnText(input).includes(secret), "fixture contains drawn secret");

    const output = main.redact_pdf(input, fullPage);
    const info = JSON.parse(main.validate_pdf(output));

    assert.ok(isPdf(output), "has %PDF magic");
    assert.equal(info.pageCount, main.page_count(input));
    assert.ok(output.byteLength > 100, "output is not truncated");
    assert.ok(output.byteLength < input.byteLength * 10 + 50_000, "output size is bounded");
    assert.ok(!drawnText(output).includes(secret), "drawn secret was removed");
  });

  test("removes a targeted top-band object and preserves outside text", () => {
    const secret = "WASM-TOP-SECRET-42";
    const survivor = "WASM-BOTTOM-SURVIVOR-73";
    const input = partialRedactionPdf(secret, survivor);
    const topBand = JSON.stringify([
      { pageIndex: 0, left: 0, top: 0, width: 60, height: 20 },
    ]);
    const before = drawnText(input);
    assert.ok(before.includes(secret), "fixture contains targeted text");
    assert.ok(before.includes(survivor), "fixture contains outside text");

    const output = main.redact_pdf(input, topBand);
    const after = drawnText(output);

    assert.ok(isPdf(output), "has %PDF magic");
    assert.equal(JSON.parse(main.validate_pdf(output)).pageCount, 1);
    assert.ok(!after.includes(secret), "targeted text was removed");
    assert.ok(after.includes(survivor), "outside text was preserved");
  });

  test("rejects malformed areas JSON", () => {
    const input = main.text_to_pdf("bad JSON fixture");
    assert.throws(() => main.redact_pdf(input, "{not-json"));
  });

  test("redacts a Type3 font page (legacy compatibility restored)", () => {
    // Type3 metrics are modeled since the round-3 compatibility work; the
    // page must redact successfully instead of failing typed.
    const output = main.redact_pdf(type3Pdf(), fullPage);
    assert.ok(output.length > 0, "redacted PDF bytes returned");
    assert.equal(main.page_count(output), 1);
    assert.ok(
      !Buffer.from(output).includes("(aaa)"),
      "redacted Type3 show operation must not survive",
    );
  });

  test("rejects an oversized PDF before reading or copying its bytes", () => {
    const oversized = {
      byteLength: 100 * 1024 * 1024 + 1,
      get length() {
        throw new Error("wasm input copy was attempted");
      },
    };

    assert.throws(
      () => main.redact_pdf(oversized, fullPage),
      /PDF is 104857601 bytes, over the 100 MiB in-process limit/,
    );
  });

  test("guards both generated targets before copying PDF bytes into wasm", () => {
    for (const relative of ["pdf_core_wasm.js", "web/pdf_core_wasm.js"]) {
      const source = readFileSync(join(ROOT, "pdf-core", "wasm", "pkg", relative), "utf8");
      const functionAt = source.indexOf("function redact_pdf(pdf, areas_json)");
      const guardAt = source.indexOf("guardRedactPdfInput(pdf, areas_json);", functionAt);
      const copyAt = source.indexOf("passArray8ToWasm0(pdf", functionAt);

      assert.notEqual(functionAt, -1, `${relative}: redact_pdf missing`);
      assert.ok(guardAt > functionAt, `${relative}: pre-copy guard missing`);
      assert.ok(copyAt > guardAt, `${relative}: PDF copied before size guard`);
    }
  });
});

describe("redaction removes hidden document data (DK-24)", () => {
  const secret = "WASM-HIDDEN-SECRET-5150";

  test("removes every hidden copy and reports each kind once", () => {
    const input = hiddenCopiesPdf(secret);
    assert.ok(containsSecret(input, secret), "fixture hides the secret");

    const report = main.redact_pdf_with_report(input, topBand);

    assert.equal(report.pageCount, 1);
    assert.ok(report.pdf instanceof Uint8Array);
    assert.ok(!containsSecret(report.pdf, secret), "a hidden copy survived");
    assert.ok(
      drawnText(report.pdf).includes("Kept line outside the redaction"),
      "outside text was preserved",
    );
    assert.deepEqual(
      report.warnings.map((warning) => warning.code).sort(),
      DOCUMENT_WARNING_CODES,
    );
    for (const warning of report.warnings) {
      assert.deepEqual(Object.keys(warning).sort(), ["code", "kind", "message", "page"]);
      assert.equal(warning.kind, "document");
      assert.equal(warning.page, 0);
      assert.ok(warning.code.length >= 1 && warning.code.length <= 64);
      assert.equal(typeof warning.message, "string");
      assert.ok(warning.message.length <= 512);
      assert.ok(!warning.message.includes(secret));
    }
    assert.ok(report.warnings.length <= 1024);
  });

  test("redact_pdf returns the same cleaned bytes", () => {
    const input = hiddenCopiesPdf(secret);
    const output = main.redact_pdf(input, topBand);
    assert.ok(isPdf(output));
    assert.ok(!containsSecret(output, secret));
  });

  test("refuses a PDF portfolio", () => {
    const input = buildPdf([
      "<< /Type /Catalog /Pages 2 0 R /Collection << /Type /Collection /View /D >> >>",
      "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
      stream(`BT /F1 24 Tf 72 720 Td (${secret}) Tj ET`),
      "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]);
    const envelope = engineError(() => main.redact_pdf_with_report(input, topBand));
    assert.equal(envelope.code, "unsupported_feature");
    assert.match(envelope.message, /portfolio/);
  });

  const pageWith = (catalog, page, ...objects) =>
    buildPdf([
      `<< /Type /Catalog /Pages 2 0 R ${catalog} >>`,
      "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> ${page} >>`,
      stream(`BT /F1 24 Tf 72 720 Td (${secret}) Tj 0 -400 Td (Kept line) Tj ET`),
      "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
      ...objects,
    ]);

  test("leaves out entries that are not known", () => {
    const input = pageWith(`/DocYantraHidden (${secret})`, `/DocYantraHidden (${secret})`);
    const report = main.redact_pdf_with_report(input, topBand);
    assert.ok(!containsSecret(report.pdf, secret));
    assert.ok(!Buffer.from(report.pdf).includes("DocYantraHidden"));
    assert.ok(drawnText(report.pdf).includes("Kept line"));
    assert.deepEqual(report.warnings, []);
  });

  test("removes tags, scripts, form data and hidden pages and reports each once", () => {
    const input = pageWith(
      `/MarkInfo << /Marked true >> /StructTreeRoot << /Type /StructTreeRoot /K << /S /P /ActualText (${secret}) >> >> ` +
        `/OpenAction << /S /JavaScript /JS (${secret}) >> /AcroForm << /Fields [] /XFA (${secret}) >> ` +
        `/Names << /Templates << /Names [(One) 6 0 R] >> >>`,
      "",
      `<< /Type /Template /MediaBox [0 0 612 792] /Contents 7 0 R /Resources << /Font << /F1 5 0 R >> >> >>`,
      stream(`BT /F1 24 Tf 72 720 Td (${secret}) Tj ET`),
    );
    const report = main.redact_pdf_with_report(input, topBand);
    assert.ok(!containsSecret(report.pdf, secret));
    assert.deepEqual(
      report.warnings.map(({ code, kind, page }) => [code, kind, page]).sort(),
      ["form_data_removed", "hidden_pages_removed", "scripts_removed", "tags_removed"].map((code) => [
        code,
        "document",
        0,
      ]),
    );
  });

  test("reports hidden text, and a link that resembles the redacted text", () => {
    const input = buildPdf([
      "<< /Type /Catalog /Pages 2 0 R >>",
      "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>",
      stream("BT /F1 24 Tf 72 720 Td (Harbour Tea) Tj 0 -400 Td (Kept line) Tj ET BT /F1 24 Tf 700 500 Td (Beside the page) Tj ET"),
      "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
      "<< /Type /Annot /Subtype /Link /Rect [72 310 200 350] /A << /S /URI /URI (https://example.com/harbour-tea) >> >>",
    ]);
    const report = main.redact_pdf_with_report(input, topBand);
    assert.deepEqual(
      report.warnings.map(({ code, kind, page }) => [code, kind, page]).sort(),
      [
        ["hidden_text_removed", "text", 0],
        ["possible_copy_kept", "annotation", 0],
      ],
    );
    for (const { message } of report.warnings) assert.doesNotMatch(message, /harbour/iu);
  });

  test("fails closed when the redacted text hides outside the page content", () => {
    const input = pageWith(
      "",
      `/Annots [<< /Type /Annot /Subtype /Link /Rect [72 310 200 350] /A << /S /URI /URI (https://example.com/${secret}) >> >>]`,
    );
    const envelope = engineError(() => main.redact_pdf(input, topBand));
    assert.equal(envelope.code, "unsupported_feature");
    assert.match(envelope.message, /redacted text/);
    assert.ok(!envelope.message.includes(secret), "the refusal must not repeat the text");
  });
});
