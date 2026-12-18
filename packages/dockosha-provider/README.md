# DocKosha DocYantra provider

`@samarthmn/dockosha-provider-docyantra` is the AGPL-3.0-or-later adapter between
DocKosha's public `DocumentProcessingProvider` contract and the two
DocYantra WebAssembly engine packages. It owns the worker clients, typed failure
normalization, Office font provisioning, and the browser wasm-asset sync hook.

Office conversions use one isolated Office worker per document. Runtime font
registration inside `office-core` is cumulative and bounded; reusing a worker
across unrelated documents can otherwise exhaust that registry after loading
several large regional CJK faces and silently select an earlier coverage
fallback. The verified parent-side font cache remains shared, so subsequent
workers re-register cached bytes without repeating successful font downloads.

## Build and test

The checked-in manifest uses exact public engine pins and an optional exact
font-pack peer. The release script aligns the adapter, both engines, and font
package on one `0.0.x` version when it cuts a
lockstep release. To build and test against the two engine packages committed
in this checkout, run from the repository root:

```bash
scripts/build-adapter.sh
cd packages/dockosha-provider
node --test test/*.test.mjs
```

`scripts/build-adapter.sh` packs both engines from this checkout, installs
them as tarballs together with the adapter's other dependencies from
npmjs.com, builds `dist/`, and restamps `build-fingerprint.json`. The
TypeScript build emits CommonJS JavaScript and declarations under `dist/`.
The lockfile records the integrity of the engine packages committed in this
checkout, while `pnpm install` downloads the published ones from npmjs.com, so
it fails whenever the committed engines have changed since the last release.

To try the adapter in a consumer such as DocKosha, pack all four packages with
`scripts/pack-local.sh <out-dir>` and install the tarballs without saving them;
never add a `file:` or `link:` dependency. See
[Local development](https://github.com/samarthmn/doc-yantra/blob/HEAD/CONSUMING.md#local-development).

## Publishing in lockstep

The adapter releases with both engines and the optional font pack on the same
immutable `0.0.x` version. Maintainers run the repository preparation gate,
then push the reviewed version tag to start the release workflow:

```bash
scripts/release.sh
scripts/release.sh --publish
```

The gate audits the committed `dist/` against its source fingerprint and packs
all four candidates without changing Git or registry state. The owner-only tag
workflow checks every immutable version and tarball integrity on npmjs.com,
then stages the four packages there with trusted publishing and prints each
stage id. Nothing is live until the owner approves each one with
`npm stage approve <stage-id>`.

## Font delivery

`createProvider()` remains argument-free. For Office requests, it keeps the
existing CJK region and serif/sans rules but resolves only the selected exact
font. Resolution is memory → persistent cache (when configured by the host) →
installed `@samarthmn/doc-yantra-fonts` → immutable first-party HTTPS asset.
Every artifact is checked against the bundled manifest before registration;
failures remain fail-closed. Install the optional font peer at the same exact
version for network-free conversion.

## DocKosha integration

DocKosha declares this adapter and the two DocYantra engine packages as direct
dependencies at the same exact version. There is no provider-selection
environment variable or fallback provider. The adapter also exports
`syncBrowserAssets()`, used by DocKosha's generic predev/prebuild hook to copy
the wasm-pack browser glue and binary into `public/wasm/`.
