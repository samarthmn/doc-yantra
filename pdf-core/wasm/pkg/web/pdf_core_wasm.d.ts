/* tslint:disable */
/* eslint-disable */

/**
 * Applies a DocYantra-payload watermark to a single PDF.
 */
export function apply_watermark(pdf: Uint8Array, watermark_json: string, watermark_image?: Uint8Array | null): Uint8Array;

/**
 * CSV bytes → paginated PDF table (replaces the csv→HTML→Chromium route,
 * which forced landscape:'true' — landscape Letter matches that output).
 */
export function csv_to_pdf(csv: Uint8Array): Uint8Array;

/**
 * A new PDF without `{"pages": [2]}`, rebuilt from the kept pages only.
 */
export function delete_pages(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * A new PDF with only `{"pages": [1, 3]}`, in that order, rebuilt from those
 * pages only.
 */
export function extract_pages(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Reads metadata (options `{}`): `{"title", "author", "subject",
 * "keywords", "creator", "producer", "hasXmp"}`, missing fields as `null`.
 * Files that open without a password are read.
 */
export function get_metadata(pdf: Uint8Array, options_json: string): any;

/**
 * One picture per page (PNG, JPEG, WebP, GIF, TIFF), taken the way
 * `merge_pdfs` takes PDFs. Options: `{"pageSize": "letter" |
 * "letterLandscape" | "a4", "marginPt": number}`, each optional. More than
 * 1,000 pictures, a picture over 50 megapixels, or a PDF over 200 MiB fail
 * with `resource_limit`.
 */
export function images_to_pdf(images: Uint8Array[], options_json: string): Uint8Array;

export function init(): void;

/**
 * Maps a region between displayed-page percent (`{left, top, width,
 * height}`, top-left origin), PDF points (`{left, bottom, width, height}`)
 * and image pixels (`{x, y, width, height}`, top-left origin). Options:
 * `{"page": {"box": {left, bottom, width, height}, "rotation": 0 | 90 | 180
 * | 270}, "image"?: {"matrix": [a, b, c, d, e, f], "pixelWidth",
 * "pixelHeight"}, "from": "percent" | "points" | "pixels", "region": {...}}`
 * (`page` and `image` as returned by `page_images`). Result: `{percent,
 * points, pixels}`; `pixels` is `null` without an image or when the region
 * misses it.
 */
export function map_page_region(options_json: string): any;

/**
 * Markdown → PDF (replaces the md→HTML→Chromium route).
 */
export function markdown_to_pdf(markdown: string): Uint8Array;

/**
 * Merges one or more PDFs and optionally applies a watermark — the local
 * equivalent of DocYantra's `POST /docyantra/pdf/merge`. `watermark_json`
 * is the same JSON string the app puts in the multipart `watermark` field;
 * `watermark_image` is the optional `watermarkImage` file's bytes.
 */
export function merge_pdfs(pdfs: Uint8Array[], watermark_json?: string | null, watermark_image?: Uint8Array | null): Uint8Array;

/**
 * Page count of a PDF (errors on invalid/encrypted documents).
 */
export function page_count(pdf: Uint8Array): number;

/**
 * Returns one image with its bytes. Options: `{"pageIndex", "imageIndex",
 * "maxPixels"?, "maxImageBytes"?}` (indexes as listed by `page_images`).
 * Result: `{pageIndex, page, image, bytes}`; `bytes` is a `Uint8Array` of
 * JPEG or PNG data when `image.status` is `ok`, otherwise `null`.
 */
export function page_image(pdf: Uint8Array, options_json: string): any;

/**
 * Lists the images each page draws, without bytes. Options (each optional):
 * `{"pageIndexes": [0], "maxPixels": 50000000, "maxImageBytes": 33554432}`
 * (zero-based pages, default all, at most 2,000 pages and 1,000 images per
 * call). Result: `{pageCount, pages: [{pageIndex, page, failure,
 * hasVisibleText, needsRecognition, reason, hasCommentText, imageAvailable,
 * empty, images: [...], leftOutImages}]}`; each image has `status` `ok` |
 * `unreadable` | `too_large` and, when not ok, a `reason`, and a
 * `drawRefusal` when a viewer cannot draw it completely.
 */
export function page_images(pdf: Uint8Array, options_json: string): any;

/**
 * Reads the visible text of each page. Options (each optional):
 * `{"pageIndexes": [0, 1], "regions": [{"pageIndex", "left", "top",
 * "width", "height"}], "phrases": [{"pageIndex", "text"}]}` — zero-based
 * pages (default all, at most 2,000 per call), up to 800 displayed-percent
 * regions on those pages whose text is also returned, and up to 200 phrases
 * to find on those pages. Result: `{pageCount, pages: [{pageIndex, page,
 * failure, text, hasVisibleText, imageOnly, needsRecognition, reason,
 * hasCommentText, empty, visibleImages, leftOut: {invisible, clipped,
 * covered, outsidePage, unmapped}}], regions: [{index, pageIndex, failure,
 * text, glyphCount, hiddenGlyphCount}], phrases: [{index, pageIndex, reason,
 * places: [{lines: [{area, redactArea}]}]}]}`.
 */
export function page_text(pdf: Uint8Array, options_json: string): any;

/**
 * Permanently redacts service-compatible percentage areas from a PDF.
 *
 * `areas_json` must be an array of
 * `{pageIndex,left,top,width,height}` objects measured on displayed pages.
 */
export function redact_pdf(pdf: Uint8Array, areas_json: string): Uint8Array;

/**
 * Permanently redacts service-compatible percentage areas and returns the
 * complete core report, including conservative whole-object removal notices.
 * This additive export preserves `redact_pdf` compatibility for callers that
 * only consume rewritten PDF bytes.
 */
export function redact_pdf_with_report(pdf: Uint8Array, areas_json: string): any;

/**
 * Adds an embeddable font to the process-global registry. The generated JS
 * glue applies the same limit before copying `bytes` into wasm linear memory;
 * this Rust check is defense in depth for direct wasm callers.
 */
export function register_font(bytes: Uint8Array): void;

/**
 * Reorders pages to `{"order": [3, 1, 2]}` (every page exactly once).
 */
export function reorder_pages(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Turns `{"pages": [2], "degrees": 90 | 180 | 270}` clockwise.
 */
export function rotate_pages(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Writes metadata `{"title", "author", "subject", "keywords", "creator",
 * "producer"}`: a string sets, `null` clears, a missing key keeps. An
 * existing XMP packet is kept in step with the Info dictionary.
 */
export function set_metadata(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Splits a PDF into one PDF per page (options `{}`); returns an array of
 * byte arrays. More than 1,000 pages, or parts adding up to more than
 * 200 MiB, fail with `resource_limit`.
 */
export function split_pdf(pdf: Uint8Array, options_json: string): any;

/**
 * Stamps Bates numbers `<prefix><number><suffix>`. Options: `{"prefix",
 * "suffix", "digits": 1..16, "startAt", "position", "fontSizePt"}`, each
 * optional (defaults "", "", 6, 1, bottom-right, 10).
 */
export function stamp_bates(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Stamps page numbers. Options: `{"template": "Page {page} of {total}",
 * "position": "bottom-right", "fontSizePt": 6..72, "startAt": 1}`, each
 * optional (defaults `{page}`, bottom-right, 10, 1).
 */
export function stamp_page_numbers(pdf: Uint8Array, options_json: string): Uint8Array;

/**
 * Plain text → PDF.
 */
export function text_to_pdf(text: string): Uint8Array;

/**
 * Structural validation; returns `{"pageCount":n,"version":"1.7","encrypted":false}`.
 */
export function validate_pdf(pdf: Uint8Array): string;

/**
 * Engine version, for logging/diagnostics on the JS side.
 */
export function version(): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly version: () => [number, number];
    readonly register_font: (a: number, b: number) => [number, number];
    readonly merge_pdfs: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly apply_watermark: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly redact_pdf: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly redact_pdf_with_report: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly csv_to_pdf: (a: number, b: number) => [number, number, number, number];
    readonly markdown_to_pdf: (a: number, b: number) => [number, number, number, number];
    readonly text_to_pdf: (a: number, b: number) => [number, number, number, number];
    readonly page_count: (a: number, b: number) => [number, number, number];
    readonly validate_pdf: (a: number, b: number) => [number, number, number, number];
    readonly stamp_page_numbers: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly stamp_bates: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly extract_pages: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly delete_pages: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly reorder_pages: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly rotate_pages: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly split_pdf: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly get_metadata: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly set_metadata: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly images_to_pdf: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly page_text: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly page_images: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly page_image: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly map_page_region: (a: number, b: number) => [number, number, number];
    readonly init: () => void;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
