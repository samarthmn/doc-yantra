import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import test from "node:test";

const adapter = await import("../dist/index.js");
const require = createRequire(import.meta.url);

const PDF_RESULT = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d]);

// A picture from the engine's own sample set.
const SAMPLE_PNG = new Uint8Array(
  readFileSync(fileURLToPath(new URL("../../../tests/fixtures/samples/png/file1.png", import.meta.url))),
);

// Each adapter function, its worker method, the options it is given and what
// a successful worker call returns.
const CASES = [
  ["stampPageNumbers", "stampPageNumbers", { template: "{page}", position: "bottom-right" }, PDF_RESULT, "watermark"],
  ["stampBates", "stampBates", { prefix: "DK-", digits: 6 }, PDF_RESULT, "watermark"],
  ["extractPages", "extractPages", { pages: [1, 3] }, PDF_RESULT, "merge"],
  ["deletePages", "deletePages", { pages: [2] }, PDF_RESULT, "merge"],
  ["reorderPages", "reorderPages", { order: [2, 1] }, PDF_RESULT, "merge"],
  ["rotatePages", "rotatePages", { pages: [1], degrees: 90 }, PDF_RESULT, "merge"],
  ["splitPdf", "splitPdf", {}, [PDF_RESULT, PDF_RESULT], "merge"],
  [
    "getMetadata",
    "getMetadata",
    {},
    { title: "T", author: null, subject: null, keywords: null, creator: null, producer: "P", hasXmp: true },
    "merge",
  ],
  ["setMetadata", "setMetadata", { title: "T", author: null }, PDF_RESULT, "merge"],
  ["imagesToPdf", "imagesToPdf", { pageSize: "a4" }, PDF_RESULT, "conversion"],
];

function fakeEngine(behaviour) {
  const calls = [];
  const engine = {};
  for (const [, method, , result] of CASES) {
    engine[method] = async (input) => {
      calls.push([method, input]);
      return behaviour(method, result);
    };
  }
  return { engine, calls };
}

test("createPdfTools exposes every PDF tool", () => {
  const tools = adapter.createPdfTools(fakeEngine(() => null).engine);
  assert.deepEqual(Object.keys(tools).sort(), CASES.map(([name]) => name).sort());
});

test("each tool calls its engine export with the options as JSON", async () => {
  const { engine, calls } = fakeEngine((_method, result) => result);
  const tools = adapter.createPdfTools(engine);
  for (const [name, method, options, result] of CASES) {
    const input = name === "imagesToPdf" ? [PDF_RESULT, PDF_RESULT] : PDF_RESULT;
    const outcome = await tools[name](input, { ...options, timeoutMs: 5_000 });
    assert.equal(outcome.ok, true, name);
    const [calledMethod, payload] = calls.at(-1);
    assert.equal(calledMethod, method);
    assert.equal(payload.optionsJson, JSON.stringify(options), `${name} options`);
    assert.equal(payload.timeoutMs, 5_000, `${name} timeout`);
    if (name === "imagesToPdf") {
      assert.equal(payload.images.length, 2);
      assert.ok(outcome.pdf instanceof ArrayBuffer);
    } else if (name === "splitPdf") {
      assert.ok(payload.pdf instanceof Uint8Array);
      assert.equal(outcome.pdfs.length, 2);
      assert.ok(outcome.pdfs.every((part) => part instanceof ArrayBuffer));
    } else if (name === "getMetadata") {
      assert.deepEqual(outcome.metadata, result);
    } else {
      assert.ok(payload.pdf instanceof Uint8Array);
      assert.ok(outcome.pdf instanceof ArrayBuffer);
      assert.equal(outcome.pdf.byteLength, PDF_RESULT.byteLength);
    }
  }
});

test("engine errors pass through in the engine-error shape", async () => {
  const { engine } = fakeEngine(() => {
    throw Object.assign(new Error("encrypted PDF; decrypt before processing"), {
      code: "password_protected",
      detail: { reason: "encrypted" },
    });
  });
  const tools = adapter.createPdfTools(engine);
  for (const [name, , options, , operation] of CASES) {
    const input = name === "imagesToPdf" ? [PDF_RESULT] : PDF_RESULT;
    const outcome = await tools[name](input, options);
    assert.equal(outcome.ok, false, name);
    assert.equal(outcome.code, "password_protected", name);
    assert.equal(outcome.message, "encrypted PDF; decrypt before processing");
    assert.equal(outcome.operation, operation, name);
    assert.equal(outcome.format, "pdf");
    assert.equal(outcome.retryable, false);
  }
});

test("an unexpected engine reply is invalid_output", async () => {
  const { engine } = fakeEngine(() => "not bytes");
  const tools = adapter.createPdfTools(engine);
  for (const [name, , options] of CASES) {
    const input = name === "imagesToPdf" ? [PDF_RESULT] : PDF_RESULT;
    const outcome = await tools[name](input, options);
    assert.equal(outcome.ok, false, name);
    assert.equal(outcome.code, "invalid_output", name);
  }
});

test("createPdfTools works against the real worker", async () => {
  const { createPdfEngineWorker } = require("@samarthmn/doc-yantra/worker");
  const worker = createPdfEngineWorker({ fontProvider: false });
  try {
    const tools = adapter.createPdfTools(worker);
    const pictures = await tools.imagesToPdf([SAMPLE_PNG, SAMPLE_PNG], { pageSize: "letter" });
    assert.equal(pictures.ok, true, JSON.stringify(pictures));
    const parts = await tools.splitPdf(new Uint8Array(pictures.pdf), {});
    assert.equal(parts.ok, true, JSON.stringify(parts));
    assert.equal(parts.pdfs.length, 2);
    const refused = await tools.rotatePages(new Uint8Array(pictures.pdf), { pages: [1], degrees: 45 });
    assert.equal(refused.ok, false);
    assert.equal(refused.code, "invalid_input");
    assert.equal(refused.operation, "merge");
  } finally {
    await worker.close();
  }
});
