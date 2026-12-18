'use strict';
// Converts one Office file with a built DocYantra Office engine package and
// prints one JSON line: font requests, the profile() verdict and reasons, and
// the convert() result. run-failure-list.mjs runs it once per file, in a fresh
// Node process, so no registered font carries over from one file to the next.
//
// Fonts are offline and fixed: every metric-compatible Latin face in
// office-core/fonts (Carlito, Caladea, Liberation) and the Liberation faces of
// packages/doc-yantra-fonts are registered up front, plus the four pan-CJK Noto
// Sans faces when the file asks for CJK (all eight CJK faces would exceed the
// engine's 128 MiB font budget). Nothing is fetched: any fetch() throws. The
// app resolves fonts through providers and a fallback set instead, so font
// results can differ in the app; feature checks do not.
//
// Usage (from the doc-yantra root):
//   node tests/failure-list/convert-one.cjs <office engine package> <file> [out.pdf]
// for example
//   node tests/failure-list/convert-one.cjs office-core/wasm/pkg tests/fixtures/office-probes/ctl-pptx-rect.pptx

const { readFileSync, readdirSync, writeFileSync } = require('node:fs');
const { extname, join, resolve } = require('node:path');

globalThis.fetch = async (url) => {
  throw new Error(`the failure list runs offline; refused to fetch ${url}`);
};

const ROOT = resolve(__dirname, '..', '..');
const FONTS = join(ROOT, 'packages/doc-yantra-fonts/fonts');
const CJK = ['NotoSansCJKsc-Regular.otf', 'NotoSansCJKtc-Regular.otf', 'NotoSansCJKjp-Regular.otf', 'NotoSansCJKkr-Regular.otf'];

// The engine's error message is a JSON envelope ({"dy":1,"code":…,"message":…,
// "detail":{"reason":…,"context":…}}); unsupported errors also start their
// message with `unsupported:<reason>:`. The reason slug matches profile() codes.
function reasonOf(message) {
  try {
    const envelope = JSON.parse(message);
    if (envelope.detail && envelope.detail.reason) return envelope.detail.reason;
    const match = /unsupported:([a-z_]+)/.exec(envelope.message || '');
    if (match) return match[1];
    if (envelope.code) return envelope.code;
  } catch {
    // Not an envelope: fall through to the message text.
  }
  const match = /unsupported:([a-z_]+)/.exec(message);
  return match ? match[1] : null;
}

const messageOf = (error) => String(error && error.message ? error.message : error);

const [, , pkgArg, file, pdfOut] = process.argv;
if (!pkgArg || !file) {
  process.stderr.write('usage: node tests/failure-list/convert-one.cjs <office engine package> <file> [out.pdf]\n');
  process.exit(2);
}

(async () => {
  const engine = require(resolve(pkgArg));
  const ext = extname(file).slice(1).toLowerCase();
  const bytes = new Uint8Array(readFileSync(file));
  const out = { file, ext, engine: engine.version() };
  const options = JSON.stringify({ mode: 'compatible' });
  try {
    const requests = JSON.parse(engine.office_font_requests(bytes, ext));
    if (requests.some((r) => (r.scripts || []).includes('cjk'))) {
      // The app serves the pan-CJK Noto faces from the fonts package; do the same.
      out.cjkFaces = true;
      for (const name of CJK) engine.office_register_font(new Uint8Array(readFileSync(join(FONTS, name))));
    }
    out.fontRequests = requests.map((r) => `${r.family}${r.weight >= 600 ? ' bold' : ''}${r.italic ? ' italic' : ''}`);
    for (const directory of ['carlito', 'caladea', 'liberation']) {
      const folder = join(ROOT, 'office-core/fonts', directory);
      for (const name of readdirSync(folder).filter((n) => n.endsWith('.ttf')).sort()) {
        engine.office_register_font(new Uint8Array(readFileSync(join(folder, name))));
      }
    }
    // Liberation Sans and Liberation Mono Regular live in the fonts package.
    for (const name of readdirSync(FONTS).filter((n) => /^Liberation.*\.ttf$/.test(n)).sort()) {
      engine.office_register_font(new Uint8Array(readFileSync(join(FONTS, name))));
    }
  } catch (error) {
    const message = messageOf(error);
    out.fontStage = { code: reasonOf(message), message: message.slice(0, 400) };
  }
  try {
    const profile = JSON.parse(engine.office_profile_with_options(bytes, ext, options));
    out.profile = {
      supported: profile.supported,
      reasons: (profile.reasons || []).map((r) => ({ code: r.code, detail: r.detail ?? r.message ?? null })),
      warnings: (profile.warnings || []).map((w) => (typeof w === 'string' ? w : w.code)),
    };
  } catch (error) {
    const message = messageOf(error);
    out.profileError = { code: reasonOf(message) || 'error', message: message.slice(0, 400) };
  }
  try {
    const started = Date.now();
    const pdf = engine.office_to_pdf_with_options(bytes, ext, options);
    const text = Buffer.from(pdf).toString('latin1');
    out.convert = { ok: true, ms: Date.now() - started, bytes: pdf.length, pages: (text.match(/\/Type\s*\/Page[^s]/g) || []).length };
    if (pdfOut) writeFileSync(pdfOut, pdf);
  } catch (error) {
    const message = messageOf(error);
    out.convert = { ok: false, code: reasonOf(message) || 'error', message: message.slice(0, 400) };
  }
  process.stdout.write(`${JSON.stringify(out)}\n`);
})().catch((error) => {
  process.stdout.write(`${JSON.stringify({ file, crash: String(error && error.stack ? error.stack : error).slice(0, 600) })}\n`);
  process.exitCode = 1;
});
