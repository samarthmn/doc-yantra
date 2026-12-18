#!/usr/bin/env bash
#
# Rebuilds the adapter's dist/ and build-fingerprint.json from the two engine
# packages in this checkout (pdf-core/wasm/pkg and office-core/wasm/pkg). The
# engines are packed into tmp/local-packages and installed as tarballs, so the
# adapter compiles against exactly what consumers install; every other
# dependency comes from npmjs.com. The tag workflow runs this and then checks
# that the committed dist/ and fingerprint did not change. scripts/pack-local.sh
# runs it on a scratch copy of the checkout.
#
# Usage: scripts/build-adapter.sh
#
set -euo pipefail

if [[ $# -ne 0 ]]; then
  echo "usage: scripts/build-adapter.sh" >&2
  exit 2
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

VERSION="$(node -p 'require("./pdf-core/wasm/pkg/package.json").version')"

rm -rf tmp/local-packages
mkdir -p tmp/local-packages
(cd pdf-core/wasm/pkg && npm pack --ignore-scripts --pack-destination ../../../tmp/local-packages)
(cd office-core/wasm/pkg && npm pack --ignore-scripts --pack-destination ../../../tmp/local-packages)

cd packages/dockosha-provider
npm install --ignore-scripts --no-save --package-lock=false --registry=https://registry.npmjs.org \
  --@samarthmn:registry=https://registry.npmjs.org \
  "../../tmp/local-packages/samarthmn-doc-yantra-${VERSION}.tgz" \
  "../../tmp/local-packages/samarthmn-doc-yantra-office-${VERSION}.tgz"
npm run build
cd ../..
node scripts/source-fingerprint.mjs adapter --out packages/dockosha-provider/build-fingerprint.json
