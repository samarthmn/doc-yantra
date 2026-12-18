// The Office failure list (DK-26): the comparison behind
// `node tests/failure-list/run-failure-list.mjs --check`, and the committed
// probe set in tests/fixtures/office-probes/ (provenance, hashes, verdicts in
// step with expected.json, and one conversion per probe with the built Office
// engine, where profile() must agree with convert()). The full list (442 files:
// 395 made by the Python generator and 47 real ones) runs with the runner's
// --check, not here.
import { describe, test } from "node:test";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import {
  PROBE_LICENCE,
  PROBE_ORIGIN,
  compareWithExpected,
  convertVerdict,
  describeDifference,
  fixedEntries,
  profileVerdict,
  validateExpected,
  verdicts,
} from "../failure-list/run-failure-list.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "..", "..");
const PKG = join(ROOT, "office-core", "wasm", "pkg");
const CONVERT_ONE = join(ROOT, "tests", "failure-list", "convert-one.cjs");
const expected = JSON.parse(readFileSync(join(ROOT, "tests", "failure-list", "expected.json"), "utf8"));
const probes = JSON.parse(readFileSync(join(ROOT, "tests", "fixtures", "office-probes", "manifest.json"), "utf8"));
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const execFileAsync = promisify(execFile);

// The ten files the owner re-saves in Microsoft Office for DK-31 (listed on DK-43).
const DK31_IDS = [
  "chart-docx-office-col",
  "chart-pptx-office-col",
  "chart-xlsx-office-col",
  "img-pptx-pic-gif",
  "img-pptx-pic-tif-lzw",
  "img-xlsx-pic-gif",
  "img-xlsx-pic-tif-lzw",
  "sa-docx-list-office-hostrel",
  "sa-pptx-list-office-hostrel",
  "shp-style-inserted-arrow",
];

const converted = {
  engine: "0.0.28",
  profile: { supported: true, reasons: [], warnings: [] },
  convert: { ok: true, pages: 1 },
};

function refusedProfile(code, detail) {
  return { supported: false, reasons: [{ code, detail }], warnings: [] };
}

function refused(code, detail) {
  const envelope = {
    code: "unsupported_feature",
    detail: { context: detail, reason: code },
    dy: 1,
    message: `unsupported:${code}: ${detail}`,
  };
  return {
    engine: "0.0.28",
    profile: refusedProfile(code, detail),
    convert: { ok: false, code, message: JSON.stringify(envelope) },
  };
}

const row = (id, result) => ({ id, area: "shapes", ...verdicts(result) });

describe("failure list: verdicts", () => {
  test("convert() and profile() verdicts use the exact expected.json strings", () => {
    assert.equal(convertVerdict(converted), "converts");
    assert.equal(profileVerdict(converted), "converts");
    const pie = refused("shape_geometry", "preset:pie");
    assert.equal(convertVerdict(pie), "refuses:shape_geometry");
    assert.equal(profileVerdict(pie), "refuses:shape_geometry");
    assert.equal(verdicts(pie).convertDetail, "preset:pie");
    assert.equal(verdicts(pie).profileDetail, "preset:pie");
  });

  test("profile() is judged by its first reason, and a crash is never a verdict", () => {
    const twoReasons = {
      ...converted,
      profile: { supported: false, reasons: [{ code: "chart" }, { code: "smart_art" }], warnings: [] },
    };
    assert.equal(profileVerdict(twoReasons), "refuses:chart");
    assert.equal(convertVerdict({ crash: "Error: boom" }), "crash");
    assert.equal(profileVerdict({ crash: "Error: boom" }), "crash");
    assert.equal(convertVerdict({ engine: "0.0.28" }), "crash");
  });
});

describe("failure list: --check comparison", () => {
  test("no difference when every verdict matches and profile() agrees", () => {
    const rows = [row("a", converted), row("b", refused("chart", "trendline on series 2"))];
    assert.deepEqual(compareWithExpected({ a: "converts", b: "refuses:chart" }, rows), []);
  });

  test("a changed verdict names the id, the expected and the actual verdict", () => {
    const rows = [row("a", converted), row("b", refused("chart", "trendline on series 2"))];
    const differences = compareWithExpected({ a: "refuses:chart", b: "converts" }, rows);
    assert.deepEqual(differences.map(describeDifference), [
      "a: expected refuses:chart, actual converts",
      "b: expected converts, actual refuses:chart (trendline on series 2)",
    ]);
  });

  test("profile() and convert() disagreeing fails even when convert() gives the expected verdict", () => {
    const result = { ...converted, profile: refusedProfile("chart", "chart/plot/axis formatting is unsupported") };
    const differences = compareWithExpected({ a: "converts" }, [row("a", result)]);
    assert.deepEqual(differences.map(describeDifference), [
      "a: convert() gives the expected converts, but profile() says refuses:chart (chart/plot/axis formatting is unsupported)",
    ]);
  });

  test("a changed verdict names the disagreement that causes it", () => {
    const result = { ...refused("chart", "x"), profile: converted.profile };
    const differences = compareWithExpected({ a: "converts" }, [row("a", result)]);
    assert.deepEqual(differences.map(describeDifference), [
      "a: expected converts, actual refuses:chart (x); profile() says converts",
    ]);
  });

  test("a different first reason code is a disagreement", () => {
    const result = { ...refused("chart", "x"), profile: refusedProfile("unknown_element", "a:effectLst") };
    const [difference] = compareWithExpected({ a: "refuses:chart" }, [row("a", result)]);
    assert.equal(
      describeDifference(difference),
      "a: convert() gives the expected refuses:chart, but profile() says refuses:unknown_element (a:effectLst)",
    );
  });

  test("ids missing from the run and files missing from expected.json are differences", () => {
    const differences = compareWithExpected({ a: "converts", gone: "refuses:chart" }, [
      row("a", converted),
      row("new", converted),
    ]);
    assert.deepEqual(differences.map(describeDifference), [
      "gone: in expected.json (refuses:chart) but no such file was run",
      "new: not in expected.json; actual converts (add it to tests/failure-list/expected.json)",
    ]);
  });
});

describe("failure list: expected.json", () => {
  test("every verdict is \"converts\" or \"refuses:<code>\" and the ids are sorted", () => {
    assert.deepEqual(validateExpected(expected), []);
  });

  test("malformed verdicts and unsorted ids are reported", () => {
    const problems = validateExpected({ b: "converts", a: "refused:chart" });
    assert.equal(problems.length, 2);
    assert.match(problems.join("\n"), /a: "refused:chart" is not "converts" or "refuses:<code>"/);
    assert.match(problems.join("\n"), /not sorted/);
  });
});

describe("failure list: --accept-fixed", () => {
  test("only refusals that now convert, with profile() agreeing, are accepted", () => {
    const differences = compareWithExpected(
      { fixed: "refuses:chart", half: "refuses:chart", moved: "refuses:chart", regressed: "converts" },
      [
        row("fixed", converted),
        row("half", { ...converted, profile: refusedProfile("chart", "x") }),
        row("moved", refused("smart_art", "y")),
        row("regressed", refused("chart", "z")),
      ],
    );
    assert.deepEqual(
      fixedEntries(differences).map(({ id }) => id),
      ["fixed"],
    );
  });
});

describe("failure list: committed probe set", () => {
  // Office files in the set are failure-list files; anything else added later
  // (for example raw pictures) is held to its provenance and hash only.
  const officeProbes = probes.filter((probe) => ["docx", "pptx", "xlsx"].includes(probe.format));

  test("every probe is squad-made, licensed and hash-pinned, and Office probes match expected.json", () => {
    assert.ok(officeProbes.length >= 20, `only ${officeProbes.length} Office probes`);
    const ids = new Set();
    for (const probe of probes) {
      assert.equal(ids.has(probe.id), false, `${probe.id} is listed twice`);
      ids.add(probe.id);
      assert.equal(probe.origin, PROBE_ORIGIN, `${probe.id}: origin`);
      assert.equal(probe.licence, PROBE_LICENCE, `${probe.id}: licence`);
      assert.equal(typeof probe.probes, "string", `${probe.id}: probes`);
      assert.match(probe.path, /^tests\/fixtures\/office-probes\//, `${probe.id}: path`);
      assert.equal(sha256(readFileSync(join(ROOT, probe.path))), probe.sha256, `${probe.path}: SHA-256`);
    }
    for (const probe of officeProbes) {
      assert.equal(probe.path, `tests/fixtures/office-probes/${probe.area}/${probe.id}.${probe.format}`, `${probe.id}: path`);
      assert.equal(probe.expected, expected[probe.id], `${probe.id}: expected.json says ${expected[probe.id]}`);
    }
    for (const id of DK31_IDS) assert.ok(ids.has(id), `${id} (a DK-31 file) is not in the probe set`);
  });

  test("every Office probe gets its expected verdict from the built Office engine, and profile() agrees", async () => {
    const queue = [...officeProbes];
    const failures = [];
    async function worker() {
      while (queue.length > 0) {
        const probe = queue.shift();
        const { stdout } = await execFileAsync(process.execPath, [CONVERT_ONE, PKG, join(ROOT, probe.path)], {
          maxBuffer: 16 << 20,
          timeout: 120_000,
        });
        const result = JSON.parse(stdout.trim().split("\n").pop());
        const { convert, profile } = verdicts(result);
        if (convert !== probe.expected || profile !== convert) {
          failures.push(`${probe.id}: expected ${probe.expected}, convert() ${convert}, profile() ${profile}`);
        }
      }
    }
    await Promise.all(Array.from({ length: 4 }, worker));
    assert.deepEqual(failures, []);
  });
});
