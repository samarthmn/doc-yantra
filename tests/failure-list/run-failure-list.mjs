#!/usr/bin/env node
// The Office failure list (DK-26). Converts every real Office file in the
// public fixtures and every squad-made probe file with a built DocYantra Office
// engine, one fresh Node process per file (convert-one.cjs), prints the counts
// by area and by reason, and writes results.json and failure-list.csv to --out.
//
// With --check it also compares every file with tests/failure-list/expected.json
// and exits 1 on any difference: a verdict that is not the expected one, a file
// where profile() and convert() disagree (verdict or first reason code), a file
// missing from the run or from expected.json, a squad-made file whose SHA-256
// differs from the generator's manifest, or a committed probe out of step with
// the generator or expected.json. --accept-fixed runs the check and first writes
// "converts" for every entry that was expected to be refused and now converts
// with profile() agreeing; nothing else is ever rewritten.
//
// Usage (from the doc-yantra root):
//   node tests/failure-list/run-failure-list.mjs [--pkg office-core/wasm/pkg]
//     [--files tmp/failure-list/made] [--out tmp/failure-list] [--check] [--accept-fixed]
// The defaults are relative to the doc-yantra root; folders you pass are
// relative to the current directory. The default --files folder is made (and
// remade whenever make-probe-files.py changes) with the committed generator,
// which needs Python 3 and Pillow. See tests/failure-list/README.md.

import { execFile, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, realpathSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
export const ROOT = resolve(HERE, "..", "..");
export const EXPECTED_PATH = join(HERE, "expected.json");
export const PROBES_PATH = join(ROOT, "tests", "fixtures", "office-probes", "manifest.json");
export const PROBE_ORIGIN = "squad-made by tests/failure-list/make-probe-files.py";
export const PROBE_LICENCE = "AGPL-3.0-or-later";
export const VERDICT = /^(converts|refuses:[a-z0-9_]+)$/;
const GENERATOR = join(HERE, "make-probe-files.py");
const GENERATOR_STAMP = "generator.sha256";
const CONVERT_ONE = join(HERE, "convert-one.cjs");
const REAL_ROOTS = ["tests/fixtures/corpus", "tests/fixtures/samples"];
const OFFICE = /\.(docx|pptx|xlsx|xlsm)$/i;
const DEFAULTS = { pkg: "office-core/wasm/pkg", files: "tmp/failure-list/made", out: "tmp/failure-list" };
const PROBE_FIELDS = ["id", "path", "sha256", "origin", "licence", "probes"];
const WORKERS = Math.max(1, Math.min(6, os.availableParallelism?.() ?? os.cpus().length));
const USAGE = `usage: node tests/failure-list/run-failure-list.mjs [--pkg ${DEFAULTS.pkg}] [--files ${DEFAULTS.files}] [--out ${DEFAULTS.out}] [--check] [--accept-fixed]`;

class UsageError extends Error {}
class SetupError extends Error {}

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const rel = (path) => relative(ROOT, path) || ".";
const clip = (text, length = 160) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);

// ------------------------------------------------------------------ verdicts

function detailOf(convert) {
  try {
    return JSON.parse(convert.message).detail.context;
  } catch {
    return String(convert.message ?? "").slice(0, 200);
  }
}

/** convert()'s verdict: "converts", "refuses:<reason code>", or "crash" when convert-one gave no result. */
export function convertVerdict(result) {
  if (!result || result.crash || !result.convert) return "crash";
  return result.convert.ok ? "converts" : `refuses:${result.convert.code}`;
}

/** profile()'s verdict: "converts" when supported, otherwise "refuses:<first reason code>". */
export function profileVerdict(result) {
  if (!result || result.crash) return "crash";
  if (result.profileError) return `refuses:${result.profileError.code}`;
  if (!result.profile) return "crash";
  if (result.profile.supported) return "converts";
  const first = (result.profile.reasons ?? [])[0];
  return `refuses:${first ? first.code : "no_reason"}`;
}

/** Both verdicts of one convert-one result, with the detail that explains each refusal. */
export function verdicts(result) {
  const convert = convertVerdict(result);
  const profile = profileVerdict(result);
  let convertDetail = "";
  if (convert === "crash") convertDetail = String(result?.crash ?? "no result").split("\n")[0];
  else if (convert !== "converts") convertDetail = detailOf(result.convert);
  let profileDetail = "";
  if (result?.profileError) profileDetail = detailOf(result.profileError);
  else if (profile.startsWith("refuses:")) profileDetail = String(result.profile.reasons?.[0]?.detail ?? "");
  return { convert, profile, convertDetail, profileDetail };
}

// ------------------------------------------------------------------ comparison

/**
 * Compares rows ({ id, convert, profile, convertDetail, profileDetail }) with
 * expected.json ({ id: verdict }). Returns the differences sorted by id:
 * kind "verdict" (convert() differs, or profile() disagrees with convert()),
 * "missing" (expected but not run) or "unexpected" (run but not expected).
 */
export function compareWithExpected(expected, rows) {
  const differences = [];
  const seen = new Set();
  for (const row of rows) {
    seen.add(row.id);
    const want = Object.hasOwn(expected, row.id) ? expected[row.id] : undefined;
    if (want === undefined) {
      differences.push({ kind: "unexpected", id: row.id, convert: row.convert, convertDetail: row.convertDetail });
    } else if (row.convert !== want || row.profile !== row.convert) {
      differences.push({ kind: "verdict", ...row, expected: want });
    }
  }
  for (const id of Object.keys(expected)) {
    if (!seen.has(id)) differences.push({ kind: "missing", id, expected: expected[id] });
  }
  return differences.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

const withDetail = (verdict, detail) => (detail ? `${verdict} (${clip(detail)})` : verdict);

/** One readable line per difference. */
export function describeDifference(difference) {
  const { id } = difference;
  if (difference.kind === "missing") return `${id}: in expected.json (${difference.expected}) but no such file was run`;
  if (difference.kind === "unexpected") {
    return `${id}: not in expected.json; actual ${withDetail(difference.convert, difference.convertDetail)} (add it to tests/failure-list/expected.json)`;
  }
  const profile = withDetail(difference.profile, difference.profileDetail);
  if (difference.convert === difference.expected) {
    return `${id}: convert() gives the expected ${difference.expected}, but profile() says ${profile}`;
  }
  const line = `${id}: expected ${difference.expected}, actual ${withDetail(difference.convert, difference.convertDetail)}`;
  return difference.profile === difference.convert ? line : `${line}; profile() says ${profile}`;
}

/** The differences --accept-fixed may write: expected refused, now converts, and profile() agrees. */
export function fixedEntries(differences) {
  return differences.filter(
    (d) => d.kind === "verdict" && d.expected.startsWith("refuses:") && d.convert === "converts" && d.profile === "converts",
  );
}

/** Problems with expected.json itself: verdict strings and sorted ids. */
export function validateExpected(expected) {
  if (!expected || typeof expected !== "object" || Array.isArray(expected)) {
    return ["expected.json must be one object mapping ids to verdicts"];
  }
  const problems = [];
  const ids = Object.keys(expected);
  for (const id of ids) {
    if (typeof expected[id] !== "string" || !VERDICT.test(expected[id])) {
      problems.push(`expected.json: ${id}: ${JSON.stringify(expected[id])} is not "converts" or "refuses:<code>"`);
    }
  }
  const outOfOrder = ids.findIndex((id, index) => index > 0 && ids[index - 1] >= id);
  if (outOfOrder > 0) problems.push(`expected.json: ids are not sorted (first out of order: ${ids[outOfOrder]})`);
  return problems;
}

/** expected.json's text: ids sorted, one per line. */
export function expectedText(expected) {
  const sorted = Object.fromEntries(Object.keys(expected).sort().map((id) => [id, expected[id]]));
  return `${JSON.stringify(sorted, null, 2)}\n`;
}

// ------------------------------------------------------------------ counts

export function countRows(rows) {
  const areas = new Map();
  const reasons = new Map();
  for (const row of rows) {
    const area = areas.get(row.area) ?? { files: 0, convert: 0, refused: 0 };
    area.files += 1;
    if (row.convert === "converts") area.convert += 1;
    else {
      area.refused += 1;
      const reason = row.convert.replace(/^refuses:/, "");
      reasons.set(reason, (reasons.get(reason) ?? 0) + 1);
    }
    areas.set(row.area, area);
  }
  const convert = rows.filter((row) => row.convert === "converts").length;
  const byReason = [...reasons].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  return { files: rows.length, convert, refused: rows.length - convert, areas: [...areas], reasons: byReason };
}

function table(header, rows) {
  const widths = header.map((_, column) => Math.max(...[header, ...rows].map((row) => String(row[column]).length)));
  const line = (row) =>
    row.map((cell, column) => (column === 0 ? String(cell).padEnd(widths[0]) : String(cell).padStart(widths[column]))).join("  ");
  return [header, ...rows].map(line).join("\n");
}

export function formatCounts(counts) {
  const areas = table(
    ["area", "files", "convert", "refused"],
    counts.areas.map(([name, area]) => [name, area.files, area.convert, area.refused]),
  );
  const reasons = counts.reasons.length
    ? table(["reason", "refused"], counts.reasons)
    : "reason  refused\n(none)";
  return `${areas}\n\n${reasons}`;
}

// ------------------------------------------------------------------ files

function walk(folder) {
  const out = [];
  for (const name of readdirSync(folder)) {
    const path = join(folder, name);
    if (statSync(path).isDirectory()) out.push(...walk(path));
    else if (OFFICE.test(name)) out.push(path);
  }
  return out;
}

/** The distinct real Office files under the public fixture roots, one entry per SHA-256. */
export function realFiles() {
  const byHash = new Map();
  for (const root of REAL_ROOTS) {
    for (const path of walk(join(ROOT, root)).sort()) {
      const hash = sha256(readFileSync(path));
      const entry = byHash.get(hash) ?? { sha256: hash, paths: [] };
      entry.paths.push(rel(path));
      byHash.set(hash, entry);
    }
  }
  return [...byHash.values()].map(({ sha256: hash, paths }) => {
    const first = paths[0];
    return {
      id: `real-${first.replace(/^tests\/fixtures\//, "").replace(/\/source\.[a-z]+$/, "").replace(/[/.]/g, "-")}`,
      area: "real",
      format: first.split(".").pop(),
      path: first,
      paths,
      sha256: hash,
      probes: "Real Office file from the public fixtures",
    };
  });
}

function readApp(path) {
  // The producer name from docProps/app.xml, read with unzip to keep this script dependency-free.
  return new Promise((done) => {
    execFile("unzip", ["-p", path, "docProps/app.xml"], { maxBuffer: 1 << 20 }, (error, stdout) => {
      if (error) return done(null);
      const app = /<Application>([^<]*)<\/Application>/.exec(stdout)?.[1] ?? null;
      const version = /<AppVersion>([^<]*)<\/AppVersion>/.exec(stdout)?.[1] ?? "";
      done(app ? `${app} ${version}`.trim() : null);
    });
  });
}

/** Makes the default --files folder with the committed generator when it is missing or was made by another version. */
function ensureMadeFiles(options) {
  const manifest = join(options.files, "manifest.json");
  const make = `python3 tests/failure-list/make-probe-files.py ${rel(options.files)}`;
  if (!options.filesIsDefault) {
    if (!existsSync(manifest)) throw new SetupError(`${rel(manifest)} is missing; make the files with: ${make}`);
    return null;
  }
  const stamp = join(options.files, GENERATOR_STAMP);
  const generator = sha256(readFileSync(GENERATOR));
  if (existsSync(manifest) && existsSync(stamp) && readFileSync(stamp, "utf8").trim() === generator) return null;
  const made = spawnSync("python3", [GENERATOR, options.files], { encoding: "utf8" });
  if (made.error || made.status !== 0) {
    const why = made.error ? made.error.message : `${made.stderr}${made.stdout}`.trim().split("\n").pop();
    throw new SetupError(`could not make ${rel(options.files)} (${why}); it needs Python 3 with Pillow: ${make}`);
  }
  writeFileSync(stamp, `${generator}\n`);
  return made.stdout.trim();
}

// The generator writes paths relative to its output folder; the spec-stage set wrote "made/<area>/…".
const madePath = (filesDir, entry) => join(filesDir, entry.path.replace(/^made\//, ""));

/** Squad-made files whose bytes are missing or differ from the generator's manifest. */
export function checkMadeFiles(filesDir, generated) {
  const problems = [];
  for (const entry of generated) {
    const file = madePath(filesDir, entry);
    if (!existsSync(file)) {
      problems.push(`${rel(file)}: missing (listed in the generator's manifest)`);
      continue;
    }
    const actual = sha256(readFileSync(file));
    if (actual !== entry.sha256) {
      problems.push(`${rel(file)}: SHA-256 ${actual} differs from the generator's manifest (${entry.sha256})`);
    }
  }
  return problems;
}

/** Committed probes out of step with their files, the generator or expected.json. */
export function checkProbeSet(probes, generated, expected) {
  if (!Array.isArray(probes)) return ["tests/fixtures/office-probes/manifest.json must be a list"];
  const problems = [];
  const madeById = new Map(generated.map((entry) => [entry.id, entry]));
  const seen = new Set();
  for (const probe of probes) {
    const name = `office-probes ${probe.id ?? "(no id)"}`;
    // A failure-list file also carries its verdict; anything else committed
    // here (raw pictures, for example) is held to provenance and hash only.
    const made = madeById.get(probe.id);
    const fields = made ? [...PROBE_FIELDS, "expected"] : PROBE_FIELDS;
    const absent = fields.filter((field) => !Object.hasOwn(probe, field));
    if (absent.length) problems.push(`${name}: the manifest entry has no ${absent.join(", ")}`);
    if (seen.has(probe.id)) problems.push(`${name}: listed twice in the manifest`);
    seen.add(probe.id);
    if (probe.origin !== PROBE_ORIGIN) problems.push(`${name}: origin must be "${PROBE_ORIGIN}"`);
    if (probe.licence !== PROBE_LICENCE) problems.push(`${name}: licence must be "${PROBE_LICENCE}"`);
    if (typeof probe.path !== "string") continue;
    const file = join(ROOT, probe.path);
    if (!existsSync(file)) {
      problems.push(`${probe.path}: missing (listed in tests/fixtures/office-probes/manifest.json)`);
      continue;
    }
    const actual = sha256(readFileSync(file));
    if (actual !== probe.sha256) problems.push(`${probe.path}: SHA-256 ${actual} differs from its manifest (${probe.sha256})`);
    if (!made) continue;
    if (made.sha256 !== probe.sha256) {
      problems.push(`${probe.path}: the generator now makes ${probe.id} with SHA-256 ${made.sha256}; copy the new file and its hash`);
    }
    if (expected && probe.expected !== expected[probe.id]) {
      problems.push(`${name}: the manifest expects ${probe.expected} but expected.json says ${expected[probe.id]}`);
    }
  }
  return problems;
}

// ------------------------------------------------------------------ running

function convertOne(pkg, file) {
  return new Promise((done) => {
    execFile(process.execPath, [CONVERT_ONE, pkg, file], { timeout: 120_000, maxBuffer: 16 << 20 }, (error, stdout) => {
      const line = stdout.trim().split("\n").pop();
      try {
        done(JSON.parse(line));
      } catch {
        done({ crash: error ? String(error.message).slice(0, 300) : "no output" });
      }
    });
  });
}

async function pool(items, limit, work) {
  const results = new Array(items.length);
  let next = 0;
  async function run() {
    while (next < items.length) {
      const index = next++;
      results[index] = await work(items[index], index);
    }
  }
  await Promise.all(Array.from({ length: limit }, run));
  return results;
}

const csvCell = (value) => {
  const text = String(value ?? "");
  return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
};

function writeOutputs(out, engine, results) {
  mkdirSync(out, { recursive: true });
  const report = { engine, ran: new Date().toISOString(), files: results };
  writeFileSync(join(out, "results.json"), `${JSON.stringify(report, null, 1)}\n`);
  // One row per file, for people who want the list in a spreadsheet.
  const header = ["id", "area", "format", "converts", "reason_code", "detail", "pages", "what_it_tests", "path", "producer"];
  const rows = results.map((r) => {
    const c = r.result.convert ?? {};
    return [r.id, r.area, r.format, c.ok ? "yes" : "no", c.ok ? "" : c.code ?? (r.result.crash ? "crash" : ""),
      c.ok ? "" : detailOf(c), c.ok ? c.pages : "", r.probes, r.path, r.producer ?? (r.area === "real" ? "" : "squad-made")];
  });
  writeFileSync(join(out, "failure-list.csv"), `${[header, ...rows].map((row) => row.map(csvCell).join(",")).join("\n")}\n`);
}

export function parseArgs(argv, cwd = process.cwd()) {
  const options = {
    pkg: join(ROOT, DEFAULTS.pkg),
    files: join(ROOT, DEFAULTS.files),
    out: join(ROOT, DEFAULTS.out),
    filesIsDefault: true,
    check: false,
    acceptFixed: false,
    help: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const equals = arg.startsWith("--") ? arg.indexOf("=") : -1;
    const name = equals > 0 ? arg.slice(0, equals) : arg;
    const inline = equals > 0 ? arg.slice(equals + 1) : undefined;
    if (["--pkg", "--files", "--out"].includes(name)) {
      const value = inline ?? argv[(index += 1)];
      if (!value || value.startsWith("--")) throw new UsageError(`${name} needs a folder`);
      options[name.slice(2)] = resolve(cwd, value);
    } else if (inline !== undefined) {
      throw new UsageError(`${name} takes no value`);
    } else if (name === "--check") options.check = true;
    else if (name === "--accept-fixed") {
      options.check = true;
      options.acceptFixed = true;
    } else if (name === "--help" || name === "-h") options.help = true;
    else throw new UsageError(`unknown argument ${arg}`);
  }
  options.filesIsDefault = options.files === join(ROOT, DEFAULTS.files);
  return options;
}

async function main(argv) {
  const options = parseArgs(argv);
  if (options.help) {
    console.log(USAGE);
    return 0;
  }
  if (!existsSync(join(options.pkg, "package.json"))) {
    throw new SetupError(`${rel(options.pkg)} is not a built Office engine package; build it with office-core/wasm/build.sh`);
  }
  for (const path of [PROBES_PATH, ...(options.check ? [EXPECTED_PATH] : [])]) {
    if (!existsSync(path)) throw new SetupError(`${rel(path)} is missing`);
  }
  const madeNote = ensureMadeFiles(options);
  if (madeNote) console.log(`${madeNote} with tests/failure-list/make-probe-files.py`);
  const generated = JSON.parse(readFileSync(join(options.files, "manifest.json"), "utf8"));
  const probes = JSON.parse(readFileSync(PROBES_PATH, "utf8"));
  const expected = options.check ? JSON.parse(readFileSync(EXPECTED_PATH, "utf8")) : null;
  const problems = [
    ...(options.check ? validateExpected(expected) : []),
    ...checkMadeFiles(options.files, generated),
    ...checkProbeSet(probes, generated, expected),
  ];

  // Real files first, then the squad-made files in the generator's order. A
  // probe that is committed is read from tests/fixtures/office-probes/ (the same
  // bytes, checked above), so every path below is one a reader can open.
  const listed = Array.isArray(probes) ? probes.filter((probe) => typeof probe.path === "string") : [];
  const committed = new Map(listed.map((probe) => [probe.id, join(ROOT, probe.path)]));
  const real = realFiles();
  const producers = await Promise.all(real.map((entry) => readApp(join(ROOT, entry.path))));
  real.forEach((entry, index) => (entry.producer = producers[index]));
  const files = [
    ...real.map((entry) => ({ entry, file: join(ROOT, entry.path) })),
    ...generated.map((entry) => {
      const file = committed.get(entry.id) ?? madePath(options.files, entry);
      return { entry: { ...entry, path: rel(file) }, file };
    }),
  ];
  const ids = new Set();
  for (const { entry } of files) {
    if (ids.has(entry.id)) problems.push(`${entry.id}: two files have this id`);
    ids.add(entry.id);
  }

  const started = Date.now();
  const results = await pool(files, WORKERS, async ({ entry, file }) => {
    const result = await convertOne(options.pkg, file);
    delete result.file;
    return { ...entry, result };
  });
  const seconds = ((Date.now() - started) / 1000).toFixed(1);
  const engine = results.find((r) => r.result.engine)?.result.engine ?? "unknown";
  writeOutputs(options.out, engine, results);

  const rows = results.map((r) => ({ id: r.id, area: r.area, ...verdicts(r.result) }));
  const counts = countRows(rows);
  console.log(`Office failure list: engine ${engine} (${rel(options.pkg)}), ${counts.files} files, ${counts.convert} convert, ${counts.refused} refused`);
  console.log(`ran in ${seconds} s, ${WORKERS} at a time; wrote ${rel(join(options.out, "results.json"))} and failure-list.csv\n`);
  console.log(formatCounts(counts));

  if (!options.check) {
    if (problems.length) console.log(`\n${problems.length} problem(s) with the files:\n${problems.map((p) => `  ${p}`).join("\n")}`);
    return 0;
  }

  let differences = compareWithExpected(expected, rows);
  if (options.acceptFixed && problems.length === 0) {
    const fixed = fixedEntries(differences);
    if (fixed.length) {
      for (const { id } of fixed) expected[id] = "converts";
      writeFileSync(EXPECTED_PATH, expectedText(expected));
      const flipped = new Set(fixed.map(({ id }) => id));
      const stepped = probes.filter((probe) => flipped.has(probe.id));
      for (const probe of stepped) probe.expected = "converts";
      if (stepped.length) writeFileSync(PROBES_PATH, `${JSON.stringify(probes, null, 2)}\n`);
      differences = differences.filter(({ id }) => !flipped.has(id));
      console.log(`\n--accept-fixed: ${fixed.length} entr${fixed.length === 1 ? "y" : "ies"} now "converts" in tests/failure-list/expected.json${stepped.length ? ` (and ${stepped.length} in tests/fixtures/office-probes/manifest.json)` : ""}:`);
      console.log(fixed.map(({ id, expected: was }) => `  ${id} (was ${was})`).join("\n"));
    }
  } else if (options.acceptFixed) {
    console.log("\n--accept-fixed: nothing written while the files have problems");
  }

  const expectedCounts = countRows(Object.entries(expected).map(([id, verdict]) => ({ id, area: "all", convert: String(verdict) })));
  console.log(`\nexpected.json: ${expectedCounts.files} files, ${expectedCounts.convert} convert, ${expectedCounts.refused} refused`);
  if (problems.length === 0 && differences.length === 0) {
    console.log(`--check passed: every verdict matches expected.json, profile() and convert() agree on all ${rows.length} files, and the ${generated.length} squad-made files and ${committed.size} committed probes match their manifests`);
    return 0;
  }
  if (problems.length) console.log(`\n${problems.length} problem(s) with the files:\n${problems.map((p) => `  ${p}`).join("\n")}`);
  if (differences.length) console.log(`\n${differences.length} difference(s) from expected.json:\n${differences.map((d) => `  ${describeDifference(d)}`).join("\n")}`);
  console.log(`\n--check failed. Fix the cause, or update tests/failure-list/expected.json for entries the change meant to alter (see tests/failure-list/README.md).`);
  return 1;
}

const invokedDirectly = process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;
if (invokedDirectly) {
  main(process.argv.slice(2)).then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      if (error instanceof UsageError) console.error(`run-failure-list: ${error.message}\n${USAGE}`);
      else if (error instanceof SetupError) console.error(`run-failure-list: ${error.message}`);
      else console.error(error);
      process.exitCode = 2;
    },
  );
}
