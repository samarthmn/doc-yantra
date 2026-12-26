import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { auditAdapterLockfile } from "../../scripts/package-audit.mjs";
import * as publisher from "../../scripts/publish-npm.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const NPM_REGISTRY = "https://registry.npmjs.org";
const PUBLIC_ON_NPM = Object.freeze({ access: "public", registry: "https://registry.npmjs.org/" });
const REPOSITORY_URL = "git+https://github.com/samarthmn/doc-yantra.git";
// Joined from parts so this file never contains the registry host it forbids.
const GITHUB_PACKAGES_HOST = ["npm", "pkg", "github", "com"].join(".");
// Release order: the font pack and both engines before the adapter that pins them.
const PACKAGES = Object.freeze([
  ["packages/doc-yantra-fonts", "@samarthmn/doc-yantra-fonts"],
  ["pdf-core/wasm/pkg", "@samarthmn/doc-yantra"],
  ["office-core/wasm/pkg", "@samarthmn/doc-yantra-office"],
  ["packages/dockosha-provider", "@samarthmn/dockosha-provider-docyantra"],
]);

function read(path) {
  return readFileSync(join(root, path), "utf8");
}

function readJson(path) {
  return JSON.parse(read(path));
}

const VERSION = readJson("pdf-core/wasm/pkg/package.json").version;

function sri(bytes) {
  return `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
}

function tarballName(name) {
  return `${name.slice(1).replace("/", "-")}-${VERSION}.tgz`;
}

function npmPackDryRun(relative) {
  const cache = join(root, "tmp", `npm-release-pack-${process.pid}`);
  mkdirSync(cache, { recursive: true });
  try {
    const result = JSON.parse(
      execFileSync("npm", ["pack", "--dry-run", "--json", "--ignore-scripts", "--cache", cache], {
        cwd: join(root, relative),
        encoding: "utf8",
        maxBuffer: 16 * 1024 * 1024,
        stdio: ["ignore", "pipe", "pipe"],
      }),
    );
    assert.equal(result.length, 1, `${relative}: npm pack returned ${result.length} manifests`);
    return result[0];
  } finally {
    rmSync(cache, { recursive: true, force: true });
  }
}

// Stands in for the npm CLI: packs one small tarball per package and answers
// registry lookups from `live` (package name -> "same" or another SRI).
function fakeNpm({ live = {} } = {}) {
  const commands = [];
  const integrities = new Map();
  const byDirectory = new Map(PACKAGES.map(([relative, name]) => [join(root, relative), name]));
  const published = new Set();
  function run(command, args, options = {}) {
    commands.push([command, ...args]);
    assert.equal(command, "npm", `unexpected command: ${command}`);
    if (args[0] === "--version") return { stdout: "11.15.0\n" };
    if (args[0] === "pack") {
      const name = byDirectory.get(options.cwd);
      assert.ok(name, `npm pack ran outside a package directory: ${options.cwd}`);
      const bytes = Buffer.from(`${name} tarball`);
      const filename = tarballName(name);
      writeFileSync(join(args[args.indexOf("--pack-destination") + 1], filename), bytes);
      integrities.set(name, sri(bytes));
      return { stdout: JSON.stringify([{ filename, integrity: sri(bytes) }]) };
    }
    if (args[0] === "view") {
      const name = args[1].slice(0, args[1].lastIndexOf("@"));
      const state = published.has(name) ? "same" : live[name];
      if (state === undefined) {
        return { status: 1, stderr: `npm error code E404\nnpm error 404 No match found for version ${VERSION}\n` };
      }
      return { stdout: `${JSON.stringify(state === "same" ? integrities.get(name) : state)}\n` };
    }
    if (args[0] === "publish") {
      const name = PACKAGES.find(([, candidate]) => tarballName(candidate) === basename(args[1]))?.[1];
      published.add(name);
      return { stdout: `+ ${name}@${VERSION}\n` };
    }
    throw new Error(`unexpected npm command: ${args.join(" ")}`);
  }
  return { run, commands, integrities };
}

function publishCommands(commands) {
  return commands
    .filter(([, subcommand]) => subcommand === "publish")
    .map(([command, subcommand, tarball, ...rest]) => {
      assert.ok(
        tarball.startsWith(`${join(root, "tmp")}${sep}`),
        `published tarballs must come from the repository tmp/: ${tarball}`,
      );
      return [command, subcommand, basename(tarball), ...rest];
    });
}

function expectedPublish(name) {
  return ["npm", "publish", tarballName(name), "--registry", NPM_REGISTRY, "--access", "public"];
}

// The release workflow's jobs: job id -> the job's lines, without comment lines.
function workflowJobs(workflow) {
  const jobs = new Map();
  let current;
  for (const line of workflow.slice(workflow.search(/^jobs:[ \t]*$/mu)).split("\n").slice(1)) {
    const id = /^ {2}([\w-]+):[ \t]*$/u.exec(line)?.[1];
    if (id) {
      current = id;
      jobs.set(id, "");
    } else if (/^\S/u.test(line)) {
      break;
    } else if (current && line.startsWith("    ") && !line.trim().startsWith("#")) {
      jobs.set(current, `${jobs.get(current)}${line}\n`);
    }
  }
  return jobs;
}

function jobPermissions(job) {
  return job
    .match(/^ {4}permissions:[ \t]*\n((?: {6}\S.*\n)+)/mu)?.[1]
    .split("\n")
    .map((line) => line.replace(/#.*/u, "").trim())
    .filter(Boolean)
    .sort();
}

const RELEASE_JOB_IF =
  "if: ${{ startsWith(github.ref, 'refs/tags/0.0.') && github.actor == github.repository_owner }}";

test("publish workflow uses trusted publishing", () => {
  const workflow = read(".github/workflows/publish-npm.yml");
  const jobs = workflowJobs(workflow);
  assert.deepEqual([...jobs.keys()], ["verify", "publish"]);
  // Nothing by default; each job asks for what it needs.
  assert.match(workflow, /^permissions: \{\}$/mu);
  assert.equal(workflow.match(/^\s*permissions:/gmu)?.length, 1 + jobs.size, "one permissions block per job");
  assert.deepEqual(jobPermissions(jobs.get("verify")), ["contents: read"]);
  assert.deepEqual(jobPermissions(jobs.get("publish")), ["contents: write", "id-token: write"]);
  assert.equal(workflow.match(/id-token:\s*write/gu)?.length, 1, "only the publish job can ask for the OIDC token");
  assert.doesNotMatch(workflow, /packages:\s*write/u);
  assert.doesNotMatch(workflow, /NODE_AUTH_TOKEN/u);
  assert.doesNotMatch(workflow, /secrets\./u);
  assert.deepEqual(
    [...jobs.get("publish").matchAll(/registry-url:\s*(\S+)/gu)].map((match) => match[1]),
    [NPM_REGISTRY],
  );
  assert.deepEqual(
    [...workflow.matchAll(/registry-url:\s*(\S+)/gu)].map((match) => match[1]),
    [NPM_REGISTRY],
    "the verify job needs no publishing registry",
  );
});

test("the job that can publish installs and builds nothing but the pinned npm", () => {
  const jobs = workflowJobs(read(".github/workflows/publish-npm.yml"));
  assert.deepEqual([...jobs.keys()], ["verify", "publish"]);
  const verify = jobs.get("verify");
  const publish = jobs.get("publish");
  // Both jobs run only for an owner-pushed 0.0.x tag, and publishing only after verify passed.
  assert.ok(verify.includes(`    ${RELEASE_JOB_IF}\n`), "verify job: owner and tag check");
  assert.ok(publish.includes(`    ${RELEASE_JOB_IF}\n`), "publish job: owner and tag check");
  assert.match(publish, /^ {4}needs: verify$/mu);
  for (const [name, job] of jobs) {
    assert.match(job, /git merge-base --is-ancestor "\$GITHUB_SHA" origin\/main/u, `${name}: commit-on-main check`);
    assert.match(job, /manifest\.version !== version/u, `${name}: tag and lockstep version check`);
  }

  // Third-party code that is installed or built fresh runs only in the verify job.
  for (const step of [
    "rustup toolchain install 1.89.0",
    "cargo install --locked --features cli cargo-about@0.9.2",
    "scripts/generate-rust-license-notices.sh --check",
    "node scripts/source-fingerprint.mjs pdf --verify pdf-core/wasm/pkg/build-fingerprint.json",
    "node scripts/source-fingerprint.mjs office --verify office-core/wasm/pkg/build-fingerprint.json",
    "node scripts/source-fingerprint.mjs adapter --verify packages/dockosha-provider/build-fingerprint.json",
    "node scripts/wasm-version.mjs verify pdf-core/wasm/Cargo.toml pdf-core/wasm/pkg",
    "node scripts/wasm-version.mjs verify office-core/wasm/Cargo.toml office-core/wasm/pkg",
    "node scripts/package-audit.mjs",
    "node scripts/verify-font-cdn.mjs",
    "node scripts/create-release-assets.mjs",
    "node scripts/verify-release-assets.mjs",
  ]) {
    assert.ok(verify.includes(step), `verify job is missing: ${step}`);
  }
  assert.match(
    verify,
    /run: \|\n\s+scripts\/build-adapter\.sh\n\s+git diff --exit-code -- packages\/dockosha-provider\/dist packages\/dockosha-provider\/build-fingerprint\.json\n/u,
  );
  // The pinned npm is the publish job's only install, and no install script
  // runs during it.
  const npmInstall = "run: npm install --global --ignore-scripts npm@11.15.0";
  assert.deepEqual(
    publish
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => /\bnpm (?:install|i)\b/u.test(line)),
    [npmInstall],
  );
  const publishRuns = publish.replace(npmInstall, "");
  assert.doesNotMatch(
    publishRuns,
    /build-adapter|\bcargo\b|\brustup\b|verify-release-assets|\bnpm (?:install|i|ci|exec|run|update)\b|\bnpx\b|\bpnpm\b|\byarn\b|\bpip\b|\bcurl\b|\bwget\b|\btsc\b/u,
    "the publish job runs only the pinned npm, git, gh, zip and the repository's own scripts",
  );
  assert.deepEqual(
    [...publish.matchAll(/uses:\s*(\S+)/gu)].map((match) => match[1]),
    [
      "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
      "actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38",
    ],
  );

  // The publish job rebuilds the release downloads with first-party code and
  // uploads them only if they match the ones the verify job installed and ran.
  assert.match(verify, /^ {6}assets: \$\{\{ steps\.assets\.outputs\.digest \}\}$/mu);
  assert.match(verify, /^ {8}id: assets$/mu);
  assert.match(verify, /echo "digest=\$DIGEST" >> "\$GITHUB_OUTPUT"/u);
  assert.match(publish, /VERIFIED_ASSETS: \$\{\{ needs\.verify\.outputs\.assets \}\}/u);
  assert.match(publish, /"\$DIGEST" != "\$VERIFIED_ASSETS"/u);
  const digest = /DIGEST="\$\(.*\)"$/mu;
  assert.equal(verify.match(digest)?.[0], publish.match(digest)?.[0], "both jobs compute the digest the same way");
  assert.ok(
    publish.indexOf("node scripts/create-release-assets.mjs") < publish.indexOf("run: node scripts/publish-npm.mjs"),
    "the downloads are checked before anything is published",
  );
});

test("the publisher requires the lowest npm that has trusted publishing", () => {
  const workflow = read(".github/workflows/publish-npm.yml");
  assert.match(workflow, /node-version:\s*22\.14\.0/u);
  assert.match(workflow, /npm install --global npm@11\.15\.0/u);
  assert.doesNotThrow(() => publisher.assertRuntimeFloors({ nodeVersion: "22.14.0", npmVersion: "11.5.1" }));
  assert.throws(
    () => publisher.assertRuntimeFloors({ nodeVersion: "22.14.0", npmVersion: "11.5.0" }),
    /npm >= 11\.5\.1 is required/u,
  );
  assert.throws(
    () => publisher.assertRuntimeFloors({ nodeVersion: "22.13.1", npmVersion: "11.15.0" }),
    /Node\.js >= 22\.14\.0 is required/u,
  );
});

test("publish script publishes the four packages to npmjs.com and confirms them live", async () => {
  // Font pack first, adapter last; each goes live straight away.
  const fresh = fakeNpm();
  const result = await publisher.publishPackages({ root, audit() {}, run: fresh.run, wait: async () => {} });
  assert.deepEqual(publishCommands(fresh.commands), PACKAGES.map(([, name]) => expectedPublish(name)));
  assert.equal(fresh.commands.some(([, subcommand]) => subcommand === "stage"), false, "never npm stage");
  for (const [, ...args] of fresh.commands.filter(([, subcommand]) => subcommand === "view")) {
    assert.deepEqual(args.slice(-2), ["--registry", NPM_REGISTRY]);
  }
  // Every package is looked up before the first publish and again after its own.
  const firstPublish = fresh.commands.findIndex(([, subcommand]) => subcommand === "publish");
  assert.equal(
    fresh.commands.slice(0, firstPublish).filter(([, subcommand]) => subcommand === "view").length,
    PACKAGES.length,
  );
  assert.equal(fresh.commands.filter(([, subcommand]) => subcommand === "view").length, PACKAGES.length * 2);
  assert.deepEqual(
    result.published.map(({ name, version, integrity }) => [name, version, integrity]),
    PACKAGES.map(([, name]) => [name, VERSION, fresh.integrities.get(name)]),
  );
  const report = publisher.formatReport(result).join("\n");
  for (const { name, integrity } of result.published) {
    const shasum = createHash("sha1").update(Buffer.from(`${name} tarball`)).digest("hex");
    assert.match(report, new RegExp(`^published: ${name}@${VERSION} \\(shasum ${shasum}, integrity `, "mu"));
    assert.ok(report.includes(integrity), `report must name the integrity of ${name}`);
  }

  // A version already live with the same integrity is skipped, not published again.
  const partly = fakeNpm({ live: { "@samarthmn/doc-yantra-fonts": "same" } });
  const resumed = await publisher.publishPackages({ root, audit() {}, run: partly.run, wait: async () => {} });
  assert.deepEqual(resumed.skipped.map(({ name }) => name), ["@samarthmn/doc-yantra-fonts"]);
  assert.deepEqual(publishCommands(partly.commands), PACKAGES.slice(1).map(([, name]) => expectedPublish(name)));

  // A live version with another integrity is immutable: fail before publishing anything.
  const conflicting = fakeNpm({ live: { "@samarthmn/doc-yantra-office": `sha512-${"A".repeat(86)}==` } });
  await assert.rejects(
    publisher.publishPackages({ root, audit() {}, run: conflicting.run, wait: async () => {} }),
    /immutable integrity mismatch for @samarthmn\/doc-yantra-office@/u,
  );
  assert.deepEqual(publishCommands(conflicting.commands), []);
});

test("the publisher waits minutes, not seconds, for npmjs.com to show a new version", async () => {
  // npmjs.com took about four minutes to show the font pack of 0.0.30.
  const SHOWN_AFTER_MS = 5 * 60_000;
  const npm = fakeNpm();
  let now = 0;
  const publishedAt = new Map();
  const run = (command, args, options) => {
    const [subcommand, target] = args;
    if (subcommand === "view") {
      const name = target.slice(0, target.lastIndexOf("@"));
      const since = publishedAt.get(name);
      if (since !== undefined && now - since < SHOWN_AFTER_MS) {
        return { status: 1, stdout: "", stderr: "npm error code E404" };
      }
    }
    const result = npm.run(command, args, options);
    if (subcommand === "publish") {
      const name = PACKAGES.map(([, candidate]) => candidate).find((candidate) => !publishedAt.has(candidate));
      publishedAt.set(name, now);
    }
    return result;
  };
  const wait = async (ms) => {
    now += ms;
  };
  const result = await publisher.publishPackages({ root, audit() {}, run, wait });
  assert.deepEqual(result.published.map(({ name }) => name), PACKAGES.map(([, name]) => name));

  // A version that never shows ends in an error, within the job's time limit.
  now = 0;
  const lost = fakeNpm();
  const neverShown = (command, args, options) =>
    args[0] === "view" ? { status: 1, stdout: "", stderr: "npm error code E404" } : lost.run(command, args, options);
  await assert.rejects(
    publisher.publishPackages({ root, audit() {}, run: neverShown, wait }),
    /the registry does not serve it yet.*re-run the failed job/u,
  );
  const jobs = workflowJobs(read(".github/workflows/publish-npm.yml"));
  const limit = Number(jobs.get("publish")?.match(/timeout-minutes:\s*(\d+)/u)?.[1]) * 60_000;
  assert.ok(limit > now * PACKAGES.length, "the publish job must outlast the wait for every package");
});

test("every package is public on npmjs.com", () => {
  for (const [path, name] of PACKAGES) {
    const manifest = readJson(`${path}/package.json`);
    assert.equal(manifest.name, name, path);
    assert.deepEqual(manifest.publishConfig, PUBLIC_ON_NPM, `${path}: publishConfig`);
    assert.equal(manifest.repository?.url, REPOSITORY_URL, `${path}: repository.url`);
    const packed = npmPackDryRun(path);
    assert.ok(
      packed.files.some((file) => file.path === "README.md"),
      `${path}: npm pack must include README.md`,
    );
  }
  // build.sh writes both engine manifests, so it must stamp the same settings.
  for (const script of ["pdf-core/wasm/build.sh", "office-core/wasm/build.sh"]) {
    const source = read(script);
    assert.match(
      source,
      /j\.publishConfig = \{ access: "public", registry: "https:\/\/registry\.npmjs\.org\/" \};/u,
      script,
    );
    assert.match(source, /REPO_URL="git\+https:\/\/github\.com\/\$\{OWNER\}\/\$\{REPO\}\.git"/u, script);
  }
});

test("no GitHub Packages registry is left", () => {
  const result = spawnSync(
    "git",
    ["grep", "-I", "-i", "-l", "-F", "-e", GITHUB_PACKAGES_HOST, "--", ".", ":(exclude,glob,icase)**/changelog*"],
    { cwd: root, encoding: "utf8" },
  );
  assert.equal(
    result.status,
    1,
    `tracked files still name the GitHub Packages registry:\n${result.stdout}${result.stderr}`,
  );
});

test("the adapter lock resolves engines from npmjs.com only", () => {
  const lock = read("packages/dockosha-provider/pnpm-lock.yaml");
  const entry = `'@samarthmn/doc-yantra@${VERSION}':\n    resolution: {integrity:`;
  assert.ok(lock.includes(entry), "the adapter lock must resolve the PDF engine by integrity");
  const withTarball = (host) => lock.replace(
    entry,
    `'@samarthmn/doc-yantra@${VERSION}':\n    resolution: {tarball: https://${host}/@samarthmn/doc-yantra/-/doc-yantra-${VERSION}.tgz, integrity:`,
  );
  const scratch = join(root, "tmp", `npm-release-lock-${process.pid}`);
  mkdirSync(scratch, { recursive: true });
  try {
    const npmLock = join(scratch, "npmjs.yaml");
    writeFileSync(npmLock, withTarball("registry.npmjs.org"));
    assert.doesNotThrow(() => auditAdapterLockfile(VERSION, npmLock));
    const githubLock = join(scratch, "github-packages.yaml");
    writeFileSync(githubLock, withTarball(GITHUB_PACKAGES_HOST));
    assert.throws(() => auditAdapterLockfile(VERSION, githubLock), /unapproved registry URL/u);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});

test("a 0.0.x tag publishes the lockstep release to npmjs.com and creates a GitHub release", () => {
  const workflow = read(".github/workflows/publish-npm.yml");
  const jobs = workflowJobs(workflow);
  const timeoutMinutes = Number(jobs.get("verify")?.match(/timeout-minutes:\s*(\d+)/u)?.[1]);
  assert.ok(timeoutMinutes >= 60, `verify job timeout must cover cold Rust builds, found ${timeoutMinutes} minutes`);
  assert.ok(Number(jobs.get("publish")?.match(/timeout-minutes:\s*(\d+)/u)?.[1]) > 0, "publish job timeout");
  assert.match(workflow, /push:\s*\n\s+tags:\s*\n\s+- ["']0\.0\.\*["']/u);
  assert.match(jobs.get("publish"), /run: node scripts\/publish-npm\.mjs$/mu);
  assert.doesNotMatch(workflow, /node --test|cargo test/u, "test suites run outside publishing");
  assert.match(jobs.get("publish"), /gh release (?:create|upload)/u);
  assert.match(jobs.get("publish"), /GH_TOKEN:\s*\$\{\{ github\.token \}\}/u);
  assert.match(jobs.get("verify"), /run: \|\n\s+scripts\/build-adapter\.sh\n/u);
  assert.match(
    jobs.get("verify"),
    /git diff --exit-code -- packages\/dockosha-provider\/dist packages\/dockosha-provider\/build-fingerprint\.json/u,
  );
  assert.doesNotMatch(
    workflow,
    /(?:pdf|office)-core\/wasm\/build\.sh/u,
    "the tag job must publish the reviewed artifacts instead of replacing them with runner-specific WASM",
  );
  // Only the audited script publishes; the workflow never runs npm publish itself.
  assert.doesNotMatch(workflow, /\bnpm (?:stage )?publish\b|npm-production|NPM_TOKEN/u);
});

test("the adapter build installs its dependencies from npmjs.com", () => {
  const script = read("scripts/build-adapter.sh");
  assert.match(script, /npm install --ignore-scripts --no-save --package-lock=false --registry=https:\/\/registry\.npmjs\.org/u);
  assert.match(script, /--@samarthmn:registry=https:\/\/registry\.npmjs\.org/u);
  assert.match(script, /npm run build/u);
  assert.match(script, /source-fingerprint\.mjs adapter --out packages\/dockosha-provider\/build-fingerprint\.json/u);
  assert.doesNotMatch(script, /(?:pdf|office)-core\/wasm\/build\.sh/u, "the adapter build never rebuilds the engines");
});

test("the local pack checks its arguments before building anything", () => {
  const script = read("scripts/pack-local.sh");
  for (const step of [
    "pdf-core/wasm/build.sh",
    "office-core/wasm/build.sh",
    "scripts/build-adapter.sh",
    "local-engine.json",
  ]) {
    assert.ok(script.includes(step), `scripts/pack-local.sh must run ${step}`);
  }
  assert.doesNotMatch(script, /\/home\/|\/Users\/|\/tmp\/|[A-Za-z]:\\/u, "paths come from the script's location");

  const usage = spawnSync("bash", [join(root, "scripts/pack-local.sh")], { cwd: root, encoding: "utf8" });
  assert.equal(usage.status, 2);
  assert.match(usage.stderr, /usage: scripts\/pack-local\.sh <out-dir>/u);

  const outDir = join(root, "tmp", `pack-local-guard-${process.pid}`);
  mkdirSync(outDir, { recursive: true });
  try {
    writeFileSync(join(outDir, "keep.txt"), "not a pack\n");
    const refused = spawnSync("bash", [join(root, "scripts/pack-local.sh"), outDir], {
      cwd: dirname(root),
      encoding: "utf8",
    });
    assert.equal(refused.status, 2, refused.stderr);
    assert.match(refused.stderr, /<out-dir> must be empty/u);
    assert.deepEqual(readdirSync(outDir), ["keep.txt"]);
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
});

test("continuous readiness checks validate committed WASM without cross-runner byte comparisons", () => {
  const workflow = read(".github/workflows/publish-wasm.yml");
  assert.match(workflow, /source-fingerprint\.mjs pdf --verify/u);
  assert.match(workflow, /source-fingerprint\.mjs office --verify/u);
  assert.doesNotMatch(workflow, /\.\/(?:pdf|office)-core\/wasm\/build\.sh/u);
});

test("the release script can safely push the prepared version tag", () => {
  const release = read("scripts/release.sh");
  assert.match(release, /--publish/u);
  assert.match(release, /git tag "\$VERSION"/u);
  assert.match(release, /git push --atomic origin main "\$VERSION"/u);
  assert.match(release, /npmjs\.com/u);
  assert.doesNotMatch(release, /npm stage/u);
});
