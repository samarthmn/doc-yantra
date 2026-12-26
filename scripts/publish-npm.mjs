#!/usr/bin/env node
// Publishes the four lockstep DocYantra packages to npmjs.com from the release
// workflow (.github/workflows/publish-npm.yml), which authenticates with
// trusted publishing (GitHub OIDC); no npm token is stored anywhere. Each
// package goes live as soon as it is published, so the script audits the exact
// tarballs and checks every registry slot before publishing the first one, and
// confirms afterwards that each live version has the audited integrity.
//
// Usage: node scripts/publish-npm.mjs [--dry-run]

import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REGISTRY = "https://registry.npmjs.org";
const NODE_FLOOR = "22.14.0";
// Trusted publishing (GitHub OIDC) needs npm 11.5.1 or later.
const NPM_FLOOR = "11.5.1";
// npmjs.com can take minutes to show a version it has accepted: the font pack
// of 0.0.30 took about four. Wait up to ten minutes for each package; the
// publish job's timeout covers all four.
const LIVE_CHECK_ATTEMPTS = 61;
const LIVE_CHECK_DELAY_MS = 10_000;
const PACKAGE_ORDER = [
  ["packages/doc-yantra-fonts", "@samarthmn/doc-yantra-fonts"],
  ["pdf-core/wasm/pkg", "@samarthmn/doc-yantra"],
  ["office-core/wasm/pkg", "@samarthmn/doc-yantra-office"],
  ["packages/dockosha-provider", "@samarthmn/dockosha-provider-docyantra"],
];

function versionAtLeast(actual, minimum) {
  const parse = (value) => String(value).trim().replace(/^v/u, "").split(".").map(Number);
  const [actualMajor = 0, actualMinor = 0, actualPatch = 0] = parse(actual);
  const [minimumMajor, minimumMinor, minimumPatch] = parse(minimum);
  return actualMajor > minimumMajor ||
    (actualMajor === minimumMajor && (actualMinor > minimumMinor ||
      (actualMinor === minimumMinor && actualPatch >= minimumPatch)));
}

export function assertRuntimeFloors({ nodeVersion = process.versions.node, npmVersion }) {
  if (!versionAtLeast(nodeVersion, NODE_FLOOR)) {
    throw new Error(`Node.js >= ${NODE_FLOOR} is required; found ${nodeVersion}`);
  }
  if (!npmVersion || !versionAtLeast(npmVersion, NPM_FLOOR)) {
    throw new Error(`npm >= ${NPM_FLOOR} is required for trusted publishing; found ${npmVersion ?? "unknown"}`);
  }
}

function defaultRun(command, args, options = {}) {
  const result = spawnSync(command, args, { ...options, encoding: "utf8" });
  if (result.error) throw result.error;
  return { status: result.status ?? 1, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

function defaultAudit({ root, packDir, run }) {
  const result = invoke(run, process.execPath, ["scripts/package-audit.mjs", "--packed-dir", packDir], { cwd: root });
  if (result.status !== 0) throw new Error(`exact-tarball package audit failed: ${result.stderr || result.stdout}`);
}

function defaultWait(ms) {
  return new Promise((done) => setTimeout(done, ms));
}

function invoke(run, command, args, options) {
  const result = run(command, args, options) ?? {};
  return {
    status: result.status ?? 0,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

function parseJson(stdout, action) {
  try {
    return JSON.parse(stdout);
  } catch (error) {
    throw new Error(`${action} returned invalid JSON: ${error.message}`);
  }
}

function packageSpecs(root) {
  return PACKAGE_ORDER.map(([relative, name]) => {
    const directory = join(root, relative);
    const manifest = JSON.parse(readFileSync(join(directory, "package.json"), "utf8"));
    if (manifest.name !== name || !manifest.version) throw new Error(`invalid package manifest: ${relative}`);
    return { directory, relative, name, version: manifest.version };
  });
}

function missingVersion(result) {
  return result.status !== 0 && /\b(?:E404|404)\b/u.test(`${result.stdout}\n${result.stderr}`);
}

function readIntegrity(run, spec) {
  const result = invoke(run, "npm", ["view", `${spec.name}@${spec.version}`, "dist.integrity", "--json", "--registry", REGISTRY]);
  if (result.status === 0) {
    const value = parseJson(result.stdout, `npm view ${spec.name}@${spec.version}`);
    if (typeof value !== "string" || !value) throw new Error(`registry returned no dist.integrity for ${spec.name}@${spec.version}`);
    return value;
  }
  if (missingVersion(result)) return undefined;
  throw new Error(`registry lookup failed for ${spec.name}@${spec.version}: ${result.stderr || result.stdout}`);
}

function pack(run, spec, packDir) {
  const result = invoke(run, "npm", ["pack", "--json", "--ignore-scripts", "--pack-destination", packDir], { cwd: spec.directory });
  if (result.status !== 0) throw new Error(`npm pack failed for ${spec.name}: ${result.stderr || result.stdout}`);
  const packed = parseJson(result.stdout, `npm pack ${spec.name}`);
  if (!Array.isArray(packed) || packed.length !== 1 || !packed[0]?.filename || !packed[0]?.integrity) {
    throw new Error(`npm pack did not return one integrity-addressed tarball for ${spec.name}`);
  }
  const tarball = join(packDir, packed[0].filename);
  const bytes = readFileSync(tarball);
  const integrity = `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  if (packed[0].integrity !== integrity) {
    throw new Error(`pack integrity mismatch for ${spec.name}: npm=${packed[0].integrity}, bytes=${integrity}`);
  }
  const shasum = createHash("sha1").update(bytes).digest("hex");
  return { ...spec, filename: packed[0].filename, integrity, shasum, tarball };
}

function assertPackDestination(root, packDir) {
  const tmp = join(root, "tmp");
  if (!packDir.startsWith(`${tmp}/`)) throw new Error("publisher pack directory must remain under repository tmp/");
}

// Waits until the registry serves the just-published version, then checks
// that it is the audited tarball.
async function confirmLive(run, wait, tarball, publishedSoFar) {
  for (let attempt = 1; attempt <= LIVE_CHECK_ATTEMPTS; attempt += 1) {
    const live = readIntegrity(run, tarball);
    if (live === tarball.integrity) return;
    if (live !== undefined) {
      throw new Error(`immutable integrity mismatch for ${tarball.name}@${tarball.version}: registry=${live}, local=${tarball.integrity}${publishedSoFar}`);
    }
    if (attempt < LIVE_CHECK_ATTEMPTS) await wait(LIVE_CHECK_DELAY_MS);
  }
  throw new Error(`npm publish succeeded for ${tarball.name}@${tarball.version}, but the registry does not serve it yet; wait until npm view shows it, then re-run the failed job to publish the rest${publishedSoFar}`);
}

export async function publishPackages({
  root = ROOT,
  dryRun = false,
  run = defaultRun,
  audit = defaultAudit,
  wait = defaultWait,
} = {}) {
  const npmVersionResult = invoke(run, "npm", ["--version"]);
  if (npmVersionResult.status !== 0) throw new Error(`could not determine npm version: ${npmVersionResult.stderr || npmVersionResult.stdout}`);
  assertRuntimeFloors({ npmVersion: npmVersionResult.stdout.trim() });

  const packDir = join(root, "tmp", `publish-npm-${process.pid}`);
  assertPackDestination(root, packDir);
  if (existsSync(packDir)) throw new Error(`refusing to reuse publisher temporary directory: ${packDir}`);
  mkdirSync(packDir, { recursive: true });
  try {
    const tarballs = packageSpecs(root).map((spec) => pack(run, spec, packDir));
    audit({ root, packDir, tarballs, run });
    // Validate every immutable registry slot before publishing the first
    // package, so a later conflict cannot leave a partial lockstep release.
    const registryState = tarballs.map((tarball) => ({
      tarball,
      existing: readIntegrity(run, tarball),
    }));
    for (const { tarball, existing } of registryState) {
      if (existing !== undefined && existing !== tarball.integrity) {
        throw new Error(`immutable integrity mismatch for ${tarball.name}@${tarball.version}: registry=${existing}, local=${tarball.integrity}`);
      }
    }
    const published = [];
    const skipped = [];
    const wouldPublish = [];
    for (const { tarball, existing } of registryState) {
      if (existing !== undefined) {
        skipped.push(tarball);
        continue;
      }
      if (dryRun) {
        wouldPublish.push(tarball);
        continue;
      }
      // Say which packages are already live, so a failed run is easy to resume.
      const publishedSoFar = published.length === 0
        ? ""
        : `; already published: ${published.map((item) => `${item.name}@${item.version}`).join(", ")}`;
      const result = invoke(run, "npm", [
        "publish", tarball.tarball, "--registry", REGISTRY, "--access", "public",
      ]);
      if (result.status !== 0) {
        if (!/\b(?:E403|403|E409|409)\b/u.test(`${result.stdout}\n${result.stderr}`)) {
          throw new Error(`npm publish failed for ${tarball.name}@${tarball.version}: ${result.stderr || result.stdout}${publishedSoFar}`);
        }
        // npm refuses to publish over an existing version; another run may
        // have published it meanwhile. Accept it only with the same bytes.
        const raced = readIntegrity(run, tarball);
        if (raced === undefined) {
          throw new Error(`npm publish was refused for ${tarball.name}@${tarball.version}, which is not live: ${result.stderr || result.stdout}${publishedSoFar}`);
        }
        if (raced !== tarball.integrity) {
          throw new Error(`immutable integrity mismatch for ${tarball.name}@${tarball.version}: registry=${raced}, local=${tarball.integrity}${publishedSoFar}`);
        }
        skipped.push(tarball);
        continue;
      }
      await confirmLive(run, wait, tarball, publishedSoFar);
      published.push(tarball);
    }
    return Object.freeze({ published, skipped, wouldPublish });
  } finally {
    rmSync(packDir, { recursive: true, force: true });
  }
}

export function formatReport({ published = [], skipped = [], wouldPublish = [] }) {
  const id = (tarball) => `${tarball.name}@${tarball.version}`;
  return [
    ...skipped.map((tarball) => `already live with this integrity: ${id(tarball)} (${tarball.integrity})`),
    ...wouldPublish.map((tarball) => `would publish: ${id(tarball)} (${tarball.integrity})`),
    ...published.map((tarball) => `published: ${id(tarball)} (shasum ${tarball.shasum}, integrity ${tarball.integrity})`),
  ];
}

function cli(argv) {
  if (argv.length > 1 || (argv.length === 1 && argv[0] !== "--dry-run")) {
    throw new Error("usage: node scripts/publish-npm.mjs [--dry-run]");
  }
  return { dryRun: argv.includes("--dry-run") };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  try {
    const result = await publishPackages(cli(process.argv.slice(2)));
    for (const line of formatReport(result)) process.stdout.write(`${line}\n`);
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  }
}
