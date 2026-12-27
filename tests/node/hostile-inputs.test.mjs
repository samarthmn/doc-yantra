import { test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";

const require = createRequire(import.meta.url);
const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const pdf = require(join(root, "pdf-core/wasm/pkg"));
const office = require(join(root, "office-core/wasm/pkg"));
const basePdf = readFileSync(join(root, "tests/fixtures/samples/pdf/file1.pdf"));

function assertLimit(fn) {
  assert.throws(fn, (error) => error instanceof Error && /limit/i.test(error.message));
}

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function storedZip(entries) {
  const local = [];
  const central = [];
  let offset = 0;
  for (const [name, content] of entries) {
    const filename = Buffer.from(name);
    const data = Buffer.from(content);
    const checksum = crc32(data);
    const header = Buffer.alloc(30);
    header.writeUInt32LE(0x04034b50, 0);
    header.writeUInt16LE(20, 4);
    header.writeUInt32LE(checksum, 14);
    header.writeUInt32LE(data.length, 18);
    header.writeUInt32LE(data.length, 22);
    header.writeUInt16LE(filename.length, 26);
    local.push(header, filename, data);
    const record = Buffer.alloc(46);
    record.writeUInt32LE(0x02014b50, 0);
    record.writeUInt16LE(20, 4);
    record.writeUInt16LE(20, 6);
    record.writeUInt32LE(checksum, 16);
    record.writeUInt32LE(data.length, 20);
    record.writeUInt32LE(data.length, 24);
    record.writeUInt16LE(filename.length, 28);
    record.writeUInt32LE(offset, 42);
    central.push(record, filename);
    offset += header.length + filename.length + data.length;
  }
  const centralBytes = Buffer.concat(central);
  const zip64 = entries.length > 0xffff;
  let zip64Tail = Buffer.alloc(0);
  if (zip64) {
    const record = Buffer.alloc(56);
    record.writeUInt32LE(0x06064b50, 0);
    record.writeBigUInt64LE(44n, 4);
    record.writeUInt16LE(45, 12);
    record.writeUInt16LE(45, 14);
    record.writeBigUInt64LE(BigInt(entries.length), 24);
    record.writeBigUInt64LE(BigInt(entries.length), 32);
    record.writeBigUInt64LE(BigInt(centralBytes.length), 40);
    record.writeBigUInt64LE(BigInt(offset), 48);
    const locator = Buffer.alloc(20);
    locator.writeUInt32LE(0x07064b50, 0);
    locator.writeBigUInt64LE(BigInt(offset + centralBytes.length), 8);
    locator.writeUInt32LE(1, 16);
    zip64Tail = Buffer.concat([record, locator]);
  }
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(zip64 ? 0xffff : entries.length, 8);
  end.writeUInt16LE(zip64 ? 0xffff : entries.length, 10);
  end.writeUInt32LE(centralBytes.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...local, centralBytes, zip64Tail, end]);
}

test("built pdf package rejects hostile structures without trapping", () => {
  assertLimit(() => pdf.csv_to_pdf(Buffer.from(`${"x,".repeat(100_000)}x`)));

  let markdown = "";
  for (let depth = 0; depth < 500; depth++) markdown += `${"  ".repeat(depth)}- item\n`;
  assertLimit(() => pdf.markdown_to_pdf(markdown));

  const watermark = JSON.stringify({ contentType: "text", lines: Array(10_000).fill("x") });
  assertLimit(() => pdf.apply_watermark(basePdf, watermark));

  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl2nKsAAAAASUVORK5CYII=",
    "base64",
  );
  png.writeUInt32BE(100_000, 16);
  png.writeUInt32BE(100_000, 20);
  png.writeUInt32BE(crc32(png.subarray(12, 29)), 29);
  assertLimit(() => pdf.apply_watermark(basePdf, JSON.stringify({ contentType: "image" }), png));

  assert.equal(pdf.page_count(basePdf), 1, "instance remains usable after typed failures");
});

const FIRST_LINE = JSON.stringify([{ pageIndex: 0, left: 9, top: 8, width: 20, height: 5 }]);
const LINE = "BT /F1 12 Tf 70 700 Td (Hello words here) Tj ET\n";

/** An object that is a stream, packed if `packed`. */
function streamObject(dict, data, packed = false) {
  const bytes = packed ? deflateSync(Buffer.from(data, "latin1")) : Buffer.from(data, "latin1");
  const filter = packed ? "/Filter /FlateDecode " : "";
  return Buffer.concat([
    Buffer.from(`<< ${dict} ${filter}/Length ${bytes.length} >>\nstream\n`),
    bytes,
    Buffer.from("\nendstream"),
  ]);
}

/** The objects of a file of one page. */
function onePage(content = LINE, resources = "") {
  return {
    1: "<< /Type /Catalog /Pages 2 0 R >>",
    2: "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    3: `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> ${resources} >> >>`,
    4: streamObject("", content, true),
    5: "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    6: "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
  };
}

function writeObjects(objects) {
  const parts = [Buffer.from("%PDF-1.7\n")];
  const places = {};
  let length = parts[0].length;
  for (const [id, object] of Object.entries(objects)) {
    places[id] = length;
    const bytes = Buffer.concat([Buffer.from(`${id} 0 obj\n`), Buffer.from(object), Buffer.from("\nendobj\n")]);
    parts.push(bytes);
    length += bytes.length;
  }
  return { body: Buffer.concat(parts), places };
}

const end = (place) => Buffer.from(`startxref\n${place}\n%%EOF\n`);

/** A file with a cross-reference table. `generations`: those that are not 0. */
function withTable(objects, generations = {}) {
  const { body, places } = writeObjects(objects);
  const size = Math.max(...Object.keys(places).map(Number)) + 1;
  let table = `xref\n0 ${size}\n0000000000 65535 f \n`;
  for (let id = 1; id < size; id++) {
    const place = String(places[id] ?? 0).padStart(10, "0");
    const generation = String(generations[id] ?? 0).padStart(5, "0");
    table += `${place} ${generation} ${id in places ? "n" : "f"} \n`;
  }
  table += `trailer\n<< /Size ${size} /Root 1 0 R >>\n`;
  return Buffer.concat([body, Buffer.from(table), end(body.length)]);
}

/** A file with a cross-reference stream. `stored`: objects by their object stream. */
function withStream(objects, { stored = {}, widths = "1 4 2", more = "" } = {}) {
  const { body, places } = writeObjects(objects);
  const rows = Buffer.alloc(61 * 7);
  for (const [id, place] of Object.entries({ ...places, 60: body.length })) {
    rows.writeUInt8(1, id * 7);
    rows.writeUInt32BE(place, id * 7 + 1);
  }
  for (const [id, container] of Object.entries(stored)) {
    rows.writeUInt8(2, id * 7);
    rows.writeUInt32BE(container, id * 7 + 1);
  }
  const dict = `/Type /XRef /W [${widths}] /Size 61 /Root 1 0 R ${more}`;
  const section = streamObject(dict, rows.toString("latin1"), true);
  return Buffer.concat([body, Buffer.from("60 0 obj\n"), section, Buffer.from("\nendobj\n"), end(body.length)]);
}

/** `pdf` with one more section, a table that has `before` in front of its trailer. */
function withLastTable(pdf, before, behind) {
  const previous = pdf.toString("latin1").match(/startxref\n(\d+)\n%%EOF\n$/u)[1];
  const table =
    `xref\n0 1\n0000000000 65535 f \n${before}` +
    `trailer\n<< /Size 61 /Root 1 0 R /Prev ${previous} >>\n${behind}`;
  return Buffer.concat([pdf, Buffer.from(table), end(pdf.length)]);
}

/**
 * Reads and redacts `file`. Each call gives a result or an error with one of
 * `codes`, in the time given, and the package can be used afterwards.
 */
function assertHandled(name, file, codes, seconds = 10) {
  const calls = {
    page_text: () => pdf.page_text(file, "{}"),
    redact_pdf: () => pdf.redact_pdf(file, FIRST_LINE),
  };
  for (const [call, run] of Object.entries(calls)) {
    const started = performance.now();
    let code = "ok";
    try {
      run();
    } catch (error) {
      assert.ok(!(error instanceof WebAssembly.RuntimeError), `${name}: ${call} trapped: ${error.message}`);
      code = JSON.parse(error.message).code;
    }
    assert.ok(codes.includes(code), `${name}: ${call} gave ${code}`);
    const elapsed = performance.now() - started;
    assert.ok(elapsed < seconds * 1000, `${name}: ${call} took ${Math.round(elapsed)} ms`);
  }
  assert.equal(pdf.page_count(basePdf), 1, `${name}: instance remains usable`);
}

test("built pdf package refuses files whose structure leads in a circle", () => {
  // Object 9 is the length of the object stream that holds it.
  const ring = (dict) => {
    const container = `<< ${dict} /Type /ObjStm /N 1 /First 4 >>\nstream\n9 0 6 \nendstream`;
    return withStream({ ...onePage(), 7: container, 8: "6" }, { stored: { 9: 7 } });
  };
  const own = "/Length 9 0 R";
  const files = {
    "a length of its own": ring(own),
    "a second length": ring(`${own} /P << /Length 8 0 R >>`),
    "a broken reference": ring(`/Q [8 0 R5] ${own}`),
    "a last section with a stream behind it": withLastTable(ring(own), "", "stream\n"),
    "a last section with a very high number": withLastTable(ring(own), "4294967295 1\n0000000000 65535 f \n", ""),
    "an object stream in itself": withStream(
      { ...onePage(), 4: `<< /Length 9 0 R >>\nstream\n${LINE}\nendstream` },
      { stored: { 9: 9 } },
    ),
  };
  for (const [name, file] of Object.entries(files)) assertHandled(name, file, ["malformed_container"]);
});

test("built pdf package survives numbers that are larger than any file", () => {
  const wideFields = withStream(onePage(), { widths: "1 4294967295 2" });
  assertHandled("wide fields", wideFields, ["malformed_container"]);
  const wideRows = withStream(onePage(), { more: "/DecodeParms << /Predictor 12 /Columns 2000000000 >>" });
  assertHandled("wide rows", wideRows, ["malformed_container"]);
  // The table gives object 9 another number, so its value is found at the end.
  for (const length of [4294967290, 4294967295, -1]) {
    const content = `<< /Length 9 0 R >>\nstream\n${LINE}\nendstream`;
    const file = withTable({ ...onePage(), 4: content, 9: String(length) }, { 9: 1 });
    assertHandled(`a length of ${length}`, file, ["ok", "malformed_container", "unsupported_feature"]);
  }
});

test("built pdf package takes little time for small files that repeat a lot", () => {
  // Arrays that each name the next one ten times.
  const arrays = {};
  for (let id = 20; id < 35; id++) arrays[id] = `[${`${id + 1} 0 R `.repeat(10)}]`;
  const nested = withTable({
    ...onePage(`${LINE}BT /F2 9 Tf 70 600 Td (abc) Tj ET`),
    6: "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 20 0 R >>",
    ...arrays,
    35: "500",
  });
  assertHandled("nested arrays", nested, ["ok", "resource_limit", "unsupported_feature"]);

  const mask = "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency /CS /DeviceGray >> /Resources << >>";
  const places = Array.from(
    { length: 15_000 },
    (_, index) => `q 1 0 0 1 ${(index % 600) + 1} ${Math.floor(index / 600) + 1} cm /G gs 0 0 9 9 re f Q\n`,
  );
  const masks = withTable({
    ...onePage(LINE + places.join(""), "/ExtGState << /G << /SMask << /S /Luminosity /G 20 0 R >> >> >>"),
    20: streamObject(mask, "0 0 600 700 re f"),
  });
  assertHandled("many masks", masks, ["ok", "resource_limit", "unsupported_feature"]);

  const lines = "xref\n0 1\n0000000000 65535 f \n";
  const file = withTable(onePage());
  const parts = [file];
  let length = file.length;
  let previous = file.toString("latin1").match(/startxref\n(\d+)/u)[1];
  for (let count = 0; count < 20_000; count++) {
    const section = Buffer.from(`${lines}trailer\n<< /Size 7 /Root 1 0 R /Prev ${previous} >>\n`);
    previous = length;
    length += section.length;
    parts.push(section);
  }
  const sections = Buffer.concat([...parts, end(previous)]);
  assertHandled("many sections", sections, ["ok", "resource_limit"]);
});

test("built office package rejects 100 nested DrawingML groups", () => {
  const groups = "<p:grpSp><p:grpSpPr/>".repeat(100);
  const closes = "</p:grpSp>".repeat(100);
  const archive = storedZip([
    ["[Content_Types].xml", `<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/></Types>`],
    ["_rels/.rels", `<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>`],
    ["ppt/presentation.xml", `<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId r:id="rId1"/></p:sldIdLst></p:presentation>`],
    ["ppt/_rels/presentation.xml.rels", `<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>`],
    ["ppt/slides/slide1.xml", `<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>${groups}${closes}</p:spTree></p:cSld></p:sld>`],
  ]);
  const profile = JSON.parse(office.office_profile(archive, "pptx"));
  assert.ok(
    profile.reasons.some((reason) => reason.code === "decompression_limit"),
    JSON.stringify(profile),
  );
});

test("built office package rejects 100k ZIP entries within five seconds", () => {
  const started = performance.now();
  const entries = Array.from({ length: 100_000 }, (_, index) => [`p${index}`, "x"]);
  const profile = JSON.parse(office.office_profile(storedZip(entries), "docx"));
  assert.ok(profile.reasons.some((reason) => reason.code === "decompression_limit"));
  assert.ok(performance.now() - started < 5_000);
});

test("built office package rejects 5000-deep XML with decompression_limit", () => {
  const document = Buffer.from(
    `<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${"<w:sdt>".repeat(5_000)}x${"</w:sdt>".repeat(5_000)}</w:body></w:document>`,
  );
  const archive = storedZip([
    ["[Content_Types].xml", `<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`],
    ["_rels/.rels", `<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>`],
    ["word/document.xml", document],
  ]);
  const profile = JSON.parse(office.office_profile(archive, "docx"));
  assert.equal(profile.supported, false);
  assert.ok(profile.reasons.some((reason) => reason.code === "decompression_limit"));
});
