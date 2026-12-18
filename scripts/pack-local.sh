#!/usr/bin/env bash
#
# Builds the four DocYantra packages from this checkout's current source and
# packs them for a local consumer such as DocKosha.
#
# Usage: scripts/pack-local.sh <out-dir>
#
# <out-dir> must be empty or missing. On success it holds four tarballs (font
# pack, PDF engine, Office engine, adapter) and local-engine.json:
#
#   { "version", "commit", "dirty",
#     "packages": [{ "name", "file", "integrity" }] }
#
# The build runs in a scratch copy of the checkout, tmp/pack-local/work. Both
# wasm engines are rebuilt there with their build.sh, the adapter dist/ is
# regenerated from them with scripts/build-adapter.sh, and npm pack packs all
# four. The checkout's committed pkg/ and dist/ folders are never copied, read
# for the packs or changed. The script writes only inside this checkout's tmp/
# and <out-dir>, apart from the shared cargo, rustup and wasm-pack caches.
# tmp/pack-local keeps the Cargo target folders and an npm cache between runs,
# so later runs skip compiling the Rust dependencies; delete it to reclaim the
# space (about 1.2 GB).
#
# Install the tarballs in the consumer; never point a committed manifest at
# them with file: or link:. Local packs are for testing only: WebAssembly bytes
# depend on the build machine and the checkout path, so a local pack is never a
# release candidate.
#
set -euo pipefail

usage() {
  echo "usage: scripts/pack-local.sh <out-dir>" >&2
  exit 2
}

[[ $# -eq 1 && -n "$1" ]] || usage

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
mkdir -p "$ROOT/tmp"
SCRATCH="$(cd "$ROOT/tmp" && pwd -P)/pack-local"
WORK="$SCRATCH/work"

OUT_ARG="$1"
if [[ -e "$OUT_ARG" && ! -d "$OUT_ARG" ]]; then
  echo "error: <out-dir> is not a directory: $OUT_ARG" >&2
  exit 2
fi
mkdir -p -- "$OUT_ARG"
OUT_DIR="$(cd -- "$OUT_ARG" && pwd -P)"
case "$OUT_DIR/" in
  "$SCRATCH"/*)
    echo "error: <out-dir> must be outside tmp/pack-local: $OUT_DIR" >&2
    exit 2
    ;;
esac
case "$SCRATCH/" in
  "$OUT_DIR"/*)
    echo "error: <out-dir> must not contain tmp/pack-local: $OUT_DIR" >&2
    exit 2
    ;;
esac
if [[ -n "$(ls -A "$OUT_DIR")" ]]; then
  echo "error: <out-dir> must be empty: $OUT_DIR" >&2
  exit 2
fi

mkdir -p "$SCRATCH"
if ! mkdir "$SCRATCH/lock" 2>/dev/null; then
  echo "error: another pack-local run is using $SCRATCH; if none is running, remove $SCRATCH/lock" >&2
  exit 1
fi
trap 'rm -rf "$SCRATCH/lock" "$SCRATCH/out" "$SCRATCH/packs"' EXIT
trap 'exit 130' INT TERM

COMMIT="$(git -C "$ROOT" rev-parse HEAD)"
if [[ -n "$(git --no-optional-locks -C "$ROOT" status --porcelain=v1 --untracked-files=normal)" ]]; then
  DIRTY=true
else
  DIRTY=false
fi

echo "pack-local: copying ${COMMIT}$([[ "$DIRTY" == true ]] && echo ' with local changes') into $WORK"
mkdir -p "$WORK"
node - "$ROOT" "$WORK" <<'NODE'
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const [root, work] = process.argv.slice(2);
// Build outputs are regenerated in the copy, never copied from the checkout.
const SKIP_PREFIXES = ["pdf-core/wasm/pkg/", "office-core/wasm/pkg/", "packages/dockosha-provider/dist/"];
const SKIP_FILES = new Set(["packages/dockosha-provider/build-fingerprint.json"]);
// Cargo build caches survive between runs; everything else mirrors the checkout.
const KEEP = new Set(["pdf-core/wasm/target", "office-core/wasm/target"]);

// Tracked files plus untracked files that are not ignored: the source as it is
// now, including uncommitted changes.
const listed = execFileSync(
  "git",
  ["-C", root, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
  { maxBuffer: 256 * 1024 * 1024 },
).toString("utf8");
const files = new Map();
for (const rel of listed.split("\0")) {
  if (!rel || SKIP_FILES.has(rel) || SKIP_PREFIXES.some((prefix) => rel.startsWith(prefix))) continue;
  let stat;
  try {
    stat = fs.lstatSync(path.join(root, rel));
  } catch {
    continue; // deleted in the working tree
  }
  if (stat.isFile() || stat.isSymbolicLink()) files.set(rel, stat);
}

function prune(dirAbs, dirRel) {
  for (const entry of fs.readdirSync(dirAbs, { withFileTypes: true })) {
    const rel = dirRel ? `${dirRel}/${entry.name}` : entry.name;
    const abs = path.join(dirAbs, entry.name);
    if (KEEP.has(rel)) continue;
    if (entry.isDirectory()) {
      if (files.has(rel)) {
        fs.rmSync(abs, { recursive: true, force: true });
        continue;
      }
      prune(abs, rel);
      if (fs.readdirSync(abs).length === 0) fs.rmdirSync(abs);
    } else if (!files.has(rel)) {
      fs.rmSync(abs, { force: true });
    }
  }
}
prune(work, "");

let copied = 0;
for (const [rel, stat] of [...files].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))) {
  const source = path.join(root, rel);
  const target = path.join(work, rel);
  fs.mkdirSync(path.dirname(target), { recursive: true });
  let existing;
  try {
    existing = fs.lstatSync(target);
  } catch {
    existing = undefined;
  }
  if (stat.isSymbolicLink()) {
    const link = fs.readlinkSync(source);
    if (existing?.isSymbolicLink() && fs.readlinkSync(target) === link) continue;
    fs.rmSync(target, { recursive: true, force: true });
    fs.symlinkSync(link, target);
    copied += 1;
    continue;
  }
  const bytes = fs.readFileSync(source);
  const mode = stat.mode & 0o777;
  // Rewrite only changed files, so Cargo's timestamp checks stay meaningful.
  if (
    existing?.isFile() && existing.size === bytes.length && (existing.mode & 0o777) === mode &&
    fs.readFileSync(target).equals(bytes)
  ) continue;
  fs.rmSync(target, { recursive: true, force: true });
  fs.writeFileSync(target, bytes);
  fs.chmodSync(target, mode);
  copied += 1;
}
console.log(`pack-local: ${files.size} source files, ${copied} copied or updated`);
NODE

# Keep npm's cache inside tmp/ as well; Cargo and wasm-pack use their usual caches.
export npm_config_cache="$SCRATCH/npm-cache"

echo "pack-local: building the PDF engine"
CARGO_TARGET_DIR="$WORK/pdf-core/wasm/target" bash "$WORK/pdf-core/wasm/build.sh"
echo "pack-local: building the Office engine"
CARGO_TARGET_DIR="$WORK/office-core/wasm/target" bash "$WORK/office-core/wasm/build.sh"
echo "pack-local: building the adapter"
bash "$WORK/scripts/build-adapter.sh"

echo "pack-local: packing"
rm -rf "$SCRATCH/out" "$SCRATCH/packs"
mkdir -p "$SCRATCH/out" "$SCRATCH/packs"
index=0
for package in packages/doc-yantra-fonts pdf-core/wasm/pkg office-core/wasm/pkg packages/dockosha-provider; do
  index=$((index + 1))
  (cd "$WORK/$package" && npm pack --json --ignore-scripts --pack-destination "$SCRATCH/out") \
    > "$SCRATCH/packs/$index.json"
done

node - "$SCRATCH/out" "$SCRATCH/packs" "$COMMIT" "$DIRTY" <<'NODE'
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");

const [outDir, packsDir, commit, dirty] = process.argv.slice(2);
const EXPECTED = [
  "@samarthmn/doc-yantra-fonts",
  "@samarthmn/doc-yantra",
  "@samarthmn/doc-yantra-office",
  "@samarthmn/dockosha-provider-docyantra",
];
const packages = EXPECTED.map((expected, index) => {
  const result = JSON.parse(fs.readFileSync(path.join(packsDir, `${index + 1}.json`), "utf8"));
  if (!Array.isArray(result) || result.length !== 1) throw new Error(`npm pack returned ${result.length} results for ${expected}`);
  const { name, version, filename, integrity } = result[0];
  if (name !== expected) throw new Error(`expected ${expected}, packed ${name}`);
  const bytes = fs.readFileSync(path.join(outDir, filename));
  const actual = `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  if (actual !== integrity) throw new Error(`${name}: npm pack integrity does not match the tarball bytes`);
  return { name, version, file: filename, integrity };
});
const versions = [...new Set(packages.map(({ version }) => version))];
if (versions.length !== 1) throw new Error(`package versions differ: ${versions.join(", ")}`);
const manifest = {
  version: versions[0],
  commit,
  dirty: dirty === "true",
  packages: packages.map(({ name, file, integrity }) => ({ name, file, integrity })),
};
fs.writeFileSync(path.join(outDir, "local-engine.json"), `${JSON.stringify(manifest, null, 2)}\n`);
for (const { name, file } of manifest.packages) console.log(`pack-local: ${name} -> ${file}`);
NODE

mv "$SCRATCH/out"/* "$OUT_DIR"/
echo "pack-local: wrote 4 tarballs and local-engine.json to $OUT_DIR in ${SECONDS}s"
