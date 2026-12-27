export type WorkerBinary = ArrayBuffer | ArrayBufferView;

export type EngineWorkerErrorCode =
  | "invalid_input"
  | "unsupported_format"
  | "unsupported_feature"
  | "missing_glyph"
  | "missing_asset"
  | "password_protected"
  | "malformed_container"
  | "resource_limit"
  | "invalid_output"
  | "internal_error"
  | "deadline_exceeded"
  | "queue_busy"
  | "worker_boot_failed"
  | "engine_unavailable"
  | "protocol_error"
  | "trap";

/** Machine detail carried by the engine error envelope: a stable slug
 * string, or a structured object whose `reason` is the stable slug. Never
 * classify from `message` prose. Strings and `reason` are capped at 128 UTF-8
 * bytes; `context` is capped at 1,024 UTF-8 bytes. Oversized detail is dropped. */
export type EngineErrorDetail =
  | string
  | { reason: string; context?: string };

export interface EngineErrorEnvelope {
  code: EngineWorkerErrorCode;
  /** Capped at 4,096 UTF-8 bytes at both worker boundaries. */
  message: string;
  detail?: EngineErrorDetail;
}

export interface PdfEngineWorkerOptions {
  /** Finite per-call deadline. Defaults to 120,000 ms. */
  defaultTimeoutMs?: number;
  resourceLimits?: Record<string, number>;
  maxQueueLength?: number;
  maxQueuedBytes?: number;
  maxInputBytes?: number;
  maxOutputBytes?: number;
  maxInputDepth?: number;
  maxInputItems?: number;
  maxOverlayCount?: number;
  maxPageCount?: number;
  maxRangeCount?: number;
  /** Exact-font resolver. Omit to prefer the installed offline pack and then
   * the immutable first-party CDN. Set false to keep Unicode generation
   * strictly offline/fail-closed when no faces were registered directly. */
  fontProvider?: { resolve(file: string, signal?: AbortSignal): Promise<{ bytes: Uint8Array }> } | false;
  fontMemoryCache?: import("./font-provider").FontCache;
  fontPersistentCache?: import("./font-provider").FontCache;
  offlineFontPackage?: import("./font-provider").OfflineFontPackage | false;
  fontFetch?: typeof globalThis.fetch;
  fontCdnBaseUrl?: string;
  fontProviderTimeoutMs?: number;
  fontMaxRedirects?: number;
  fontTelemetry?: (event: import("./font-provider").FontTelemetryEvent) => void;
}

export interface TimedWorkerInput {
  /** Absolute operation budget, including validation, boot, queueing, execution, and transfer.
   * Invocation payload graphs may contain only own enumerable data properties.
   * Accessor properties and detectable Proxies are rejected as `invalid_input`
   * without executing their getters, setters, or traps. */
  timeoutMs?: number;
}

export interface MergePdfsInput extends TimedWorkerInput {
  pdfs: WorkerBinary[];
  watermarkJson?: string;
  watermarkImage?: WorkerBinary;
}

export interface ApplyWatermarkInput extends TimedWorkerInput {
  pdf: WorkerBinary;
  watermarkJson: string;
  watermarkImage?: WorkerBinary;
}

export interface CsvToPdfInput extends TimedWorkerInput {
  csv: WorkerBinary;
}

export interface MarkdownToPdfInput extends TimedWorkerInput {
  markdown: string;
}

export interface TextToPdfInput extends TimedWorkerInput {
  text: string;
}

export interface PdfInput extends TimedWorkerInput {
  pdf: WorkerBinary;
}

export interface RedactPdfInput extends PdfInput {
  areasJson: string;
}

export interface RedactionWarning {
  /**
   * What a person should look at:
   * - `over_redaction`: more was removed than the areas cover.
   * - `covered_text_kept`: a black area covers text that was not removed.
   * - `possible_copy_kept`: a link or note (kind `annotation`), a form field
   *   (`widget`) or another place of a removed picture (`image_xobject`) may
   *   show what was removed; with kind `document` and page 0, some removed text
   *   could not be read and was not compared with links, fields and notes.
   *
   * For information:
   * - `hidden_text_removed`: text that nobody could see was removed from a page
   *   with an area.
   * - the other `*_removed` codes: one kind of hidden document data that
   *   redaction always removes. Each appears at most once, with kind `document`
   *   and page 0.
   */
  code: 'over_redaction'
    | 'document_info_removed'
    | 'xmp_metadata_removed'
    | 'attachments_removed'
    | 'bookmarks_removed'
    | 'named_destinations_removed'
    | 'page_labels_removed'
    | 'thumbnails_removed'
    | 'piece_info_removed'
    | 'tags_removed'
    | 'scripts_removed'
    | 'form_data_removed'
    | 'hidden_pages_removed'
    | 'hidden_text_removed'
    | 'covered_text_kept'
    | 'possible_copy_kept';
  kind: 'text' | 'inline_image' | 'image_xobject' | 'form_xobject' | 'vector_path' | 'shading' | 'annotation' | 'widget' | 'document';
  /** Zero-based page index; runtime guarantees a bounded integer >= 0. */
  page: number;
  message?: string;
}

export interface RedactionResult {
  pdf: Uint8Array;
  pageCount: number;
  /** At most 1,024 warnings, in a stable order by page. */
  warnings: RedactionWarning[];
}

/** Options are a JSON object string; page numbers are 1-based. */
export interface PdfOptionsInput extends PdfInput {
  optionsJson: string;
}

/** Operations whose options are all optional accept a missing `optionsJson`. */
export interface OptionalPdfOptionsInput extends PdfInput {
  optionsJson?: string;
}

export type StampPosition =
  | "bottom-right"
  | "bottom-center"
  | "bottom-left"
  | "top-right"
  | "top-center"
  | "top-left";

/** `stampPageNumbers` options (as JSON). */
export interface StampPageNumbersOptions {
  /** `{page}`, `{total}` and `{page:0N}` placeholders; default `{page}`. */
  template?: string;
  position?: StampPosition;
  /** 6 to 72; default 10. */
  fontSizePt?: number;
  /** Number printed on the first page; default 1. */
  startAt?: number;
}

/** `stampBates` options (as JSON). */
export interface StampBatesOptions {
  prefix?: string;
  suffix?: string;
  /** 1 to 16; default 6. Wider numbers print in full. */
  digits?: number;
  startAt?: number;
  position?: StampPosition;
  fontSizePt?: number;
}

/** `extractPages` and `deletePages` options (as JSON). */
export interface PageListOptions {
  pages: number[];
}

/** `reorderPages` options (as JSON): every page exactly once. */
export interface ReorderPagesOptions {
  order: number[];
}

/** `rotatePages` options (as JSON). */
export interface RotatePagesOptions {
  pages: number[];
  degrees: 90 | 180 | 270;
}

/** `setMetadata` options (as JSON): a string sets, `null` clears, a missing
 * key keeps the field. */
export interface SetMetadataOptions {
  title?: string | null;
  author?: string | null;
  subject?: string | null;
  keywords?: string | null;
  creator?: string | null;
  producer?: string | null;
}

export interface PdfMetadataResult {
  title: string | null;
  author: string | null;
  subject: string | null;
  keywords: string | null;
  creator: string | null;
  producer: string | null;
  hasXmp: boolean;
}

/** `imagesToPdf` options (as JSON). */
export interface ImagesToPdfOptions {
  pageSize?: "letter" | "letterLandscape" | "a4";
  marginPt?: number;
}

export interface ImagesToPdfInput extends TimedWorkerInput {
  /** PNG, JPEG, WebP, GIF or TIFF bytes; one page each, at most 1,000. */
  images: WorkerBinary[];
  optionsJson?: string;
}

/** Page box in PDF points (CropBox, else MediaBox) and its rotation. */
export interface PageGeometry {
  box: { left: number; bottom: number; width: number; height: number };
  /** Clockwise display rotation. */
  rotation: 0 | 90 | 180 | 270;
  /** Page size as displayed, after rotation. */
  displayedWidth: number;
  displayedHeight: number;
}

/** Why a page (or region) gave no result. Branch on `kind`/`code`, never on
 * `message`. */
export interface PageFailure {
  kind: "unsupported" | "too_large" | "unreadable";
  code: EngineWorkerErrorCode;
  message: string;
}

/** Why a page has no text, or not all of it. The first one that applies:
 * - `damaged`: the page's data is broken or cut off
 * - `too_complex`: past a limit on size, memory or time
 * - `unsupported`: uses something the engine does not know
 * - `visibility_unclear`: the engine cannot tell what a reader sees
 * - `scan`: pictures cover at least a quarter of the page
 * - `unknown_letters`: the font does not say which letters it shows, for all
 *   of the text or for a good part of it (at least 20 letters and a fifth of
 *   them); `text` then has the rest
 * - `no_text`: shapes, small pictures or comments only
 *
 * The first four also set the page's `failure`. */
export type PageReadReason =
  | "damaged" | "too_complex" | "unsupported" | "visibility_unclear"
  | "scan" | "unknown_letters" | "no_text";

/** Displayed-page percent, top-left origin. */
export interface PercentRegion {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** PDF user-space points, bottom-left origin. */
export interface PointRegion {
  left: number;
  bottom: number;
  width: number;
  height: number;
}

/** Image pixels, top-left origin. */
export interface PixelRegion {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** `pageText` options (as JSON). Pages are zero-based. */
export interface PageTextOptions {
  /** Default every page; at most 2,000 per call. */
  pageIndexes?: number[];
  /** Up to 800 regions on the requested pages whose visible text is returned. */
  regions?: Array<PercentRegion & { pageIndex: number }>;
  /** Up to 200 phrases to find in the visible text of the requested pages. */
  phrases?: PhraseQuery[];
}

export interface PhraseQuery {
  pageIndex: number;
  /** 1 to 500 characters. Found as whole words in the same case. */
  text: string;
}

export interface PageTextPage {
  pageIndex: number;
  /** `null` only when the page box itself cannot be read. */
  page: PageGeometry | null;
  /** Set when the page could not be read (the first four values of `reason`);
   * its text is then empty. */
  failure: PageFailure | null;
  /** Visible text in content order, lines separated by `\n`. */
  text: string;
  hasVisibleText: boolean;
  /** No visible text, but at least one visible image. */
  imageOnly: boolean;
  /** `text` is not all there is to read: no visible text although the page
   * draws something, pictures over at least a quarter of the page (a scan with
   * a typed header), a good part of the letters unknown, or a page that could
   * not be read. */
  needsRecognition: boolean;
  /** Why the page needs recognition; set exactly when `needsRecognition` is. */
  reason: PageReadReason | null;
  /** A comment or form field that a reader can see has text. It is not in
   * `text`. False on a page that is `damaged`, `too_complex` or `unsupported`. */
  hasCommentText: boolean;
  /** Draws nothing visible at all. */
  empty: boolean;
  visibleImages: number;
  /** Glyphs left out of `text` because a reader does not see them. A glyph
   * the engine cannot judge is not counted: it makes the whole page
   * `visibility_unclear`. */
  leftOut: {
    /** Invisible render mode, transparent paint, under 1 pt in size, on a
     * layer that is switched off, or in the colour of what is behind it. */
    invisible: number;
    /** Too little of its ink lies inside all clipping paths at once. */
    clipped: number;
    /** Too little of its ink can be seen under everything painted later
     * (fills, lines, pictures, forms and comments), judged together. */
    covered: number;
    outsidePage: number;
    /** Shown but with no Unicode mapping. */
    unmapped: number;
  };
}

export interface PageTextRegion {
  /** Position in the request's `regions`. */
  index: number;
  pageIndex: number;
  /** The page's failure, but `null` on a `visibility_unclear` page. */
  failure: PageFailure | null;
  /** Visible text inside the region; empty on a `visibility_unclear` page. */
  text: string;
  /** Glyphs inside the region, visible or not; also counted on a
   * `visibility_unclear` page. */
  glyphCount: number;
  /** Glyphs inside the region that are not visible. */
  hiddenGlyphCount: number;
}

/** The part of a found phrase on one line. */
export interface PhraseLine {
  /** The full letters, for showing where the phrase is. */
  area: PercentRegion;
  /** A thin strip through the letters. Pass this one to redaction: it removes
   * the phrase and leaves the lines above and below alone. The black bar on the
   * page is as high as the line. */
  redactArea: PercentRegion;
}

export interface PhrasePlace {
  /** One entry for each line the phrase runs over. */
  lines: PhraseLine[];
}

export interface PhraseResult {
  /** Position in the request's `phrases`. */
  index: number;
  pageIndex: number;
  /** The page's reason. When it is set, the phrase may be on the page although
   * `places` is empty. */
  reason: PageReadReason | null;
  /** Empty when the phrase is not in the page's visible text. */
  places: PhrasePlace[];
}

export interface PageTextResult {
  pageCount: number;
  pages: PageTextPage[];
  regions: PageTextRegion[];
  /** One entry for each requested phrase; `[]` without phrases. More than
   * 2,000 lines in one answer fail the call with `resource_limit`. */
  phrases: PhraseResult[];
}

/** `pageImages` options (as JSON). Pages are zero-based. */
export interface PageImagesOptions {
  /** Default every page; at most 2,000 pages and 1,000 images per call. */
  pageIndexes?: number[];
  /** 1 to 100,000,000; default 50,000,000. */
  maxPixels?: number;
  /** 1 to 67,108,864; default 33,554,432. */
  maxImageBytes?: number;
}

/** `pageImage` options (as JSON). */
export interface PageImageOptions {
  pageIndex: number;
  /** As listed by `pageImages`. */
  imageIndex: number;
  maxPixels?: number;
  maxImageBytes?: number;
}

export type PageImageUnreadableReason =
  | "jbig2" | "jpx" | "ccitt" | "lzw" | "crypt" | "filter" | "filter_order"
  | "predictor" | "color_space" | "bits_per_component" | "decode_array"
  | "image_mask" | "dimensions" | "missing_data" | "corrupt_data"
  | "truncated_data" | "encode_failed"
  /** Something cuts a part of the picture away or is painted over it. */
  | "partly_hidden"
  /** The engine cannot tell how much of the picture a reader sees. */
  | "visibility_unclear";

export interface PageImageInfo {
  imageIndex: number;
  origin: "xobject" | "inline";
  pixelWidth: number;
  pixelHeight: number;
  bitsPerComponent: number | null;
  colorSpace: "gray" | "rgb" | "cmyk" | "indexed" | "mask" | "other";
  filters: string[];
  /** Has a mask or soft mask of its own; masks are not applied to returned
   * bytes and do not make a picture `partly_hidden`. */
  hasMask: boolean;
  /** Image space (unit square) to PDF points. */
  matrix: [number, number, number, number, number, number];
  /** Bounding box on the page in points. */
  points: PointRegion;
  /** Bounding box in displayed-page percent (may extend outside 0..100). */
  percent: PercentRegion;
  status: "ok" | "unreadable" | "too_large";
  reason: PageImageUnreadableReason | "pixel_limit" | "byte_limit" | null;
  format: "jpeg" | "png" | null;
  mimeType: "image/jpeg" | "image/png" | null;
  /** JPEG length in the manifest; PNG length only from `pageImage`. */
  byteLength: number | null;
  /** Why a viewer cannot draw this picture completely; `null` when it can.
   * Independent of `status`, which is about returning the picture's bytes. */
  drawRefusal: "damaged" | "too_complex" | "unsupported" | null;
}

export interface PageImagesPage {
  pageIndex: number;
  page: PageGeometry | null;
  failure: PageFailure | null;
  hasVisibleText: boolean;
  needsRecognition: boolean;
  /** The same as in `pageText`, unless the text of the regions requested there
   * took the page over its text limit: only `pageText` then says
   * `too_complex`. */
  reason: PageReadReason | null;
  /** The same as in `pageText`, with the same exception as `reason`. */
  hasCommentText: boolean;
  /** At least one listed image has the status `ok`, so that its bytes can be
   * returned. Independent of `needsRecognition`: a scan can have both. */
  imageAvailable: boolean;
  empty: boolean;
  /** Empty on a `damaged`, `too_complex` or `unsupported` page; still listed
   * on a `visibility_unclear` page. */
  images: PageImageInfo[];
  /** Images drawn wholly off the page, clipped away, on a switched-off layer
   * or almost transparent. */
  leftOutImages: number;
}

export interface PageImagesResult {
  pageCount: number;
  pages: PageImagesPage[];
}

export interface PageImageResult {
  pageIndex: number;
  page: PageGeometry;
  image: PageImageInfo;
  /** JPEG or PNG bytes when `image.status` is `ok`, otherwise `null`. */
  bytes: Uint8Array | null;
}

/** `mapPageRegion` options (as JSON). `page` and `image` may be the objects
 * `pageImages` returned; their other fields are ignored. */
export type MapPageRegionOptions = {
  page: Pick<PageGeometry, "box" | "rotation">;
  image?: Pick<PageImageInfo, "matrix" | "pixelWidth" | "pixelHeight">;
} & (
  | { from: "percent"; region: PercentRegion }
  | { from: "points"; region: PointRegion }
  | { from: "pixels"; region: PixelRegion }
);

export interface MapPageRegionResult {
  percent: PercentRegion;
  points: PointRegion;
  /** Clamped to the image; `null` without an image, or when the region misses
   * it or has no width or height. */
  pixels: PixelRegion | null;
}

export interface OptionsJsonInput extends TimedWorkerInput {
  optionsJson: string;
}

export interface PdfEngineWorker {
  mergePdfs(input: MergePdfsInput): Promise<Uint8Array>;
  applyWatermark(input: ApplyWatermarkInput): Promise<Uint8Array>;
  csvToPdf(input: CsvToPdfInput): Promise<Uint8Array>;
  markdownToPdf(input: MarkdownToPdfInput): Promise<Uint8Array>;
  textToPdf(input: TextToPdfInput): Promise<Uint8Array>;
  redactPdf(input: RedactPdfInput): Promise<Uint8Array>;
  redactPdfWithReport(input: RedactPdfInput): Promise<RedactionResult>;
  pageCount(input: PdfInput): Promise<number>;
  stampPageNumbers(input: OptionalPdfOptionsInput): Promise<Uint8Array>;
  stampBates(input: OptionalPdfOptionsInput): Promise<Uint8Array>;
  extractPages(input: PdfOptionsInput): Promise<Uint8Array>;
  deletePages(input: PdfOptionsInput): Promise<Uint8Array>;
  reorderPages(input: PdfOptionsInput): Promise<Uint8Array>;
  rotatePages(input: PdfOptionsInput): Promise<Uint8Array>;
  /** One single-page PDF per page; more than 1,000 pages is `resource_limit`. */
  splitPdf(input: OptionalPdfOptionsInput): Promise<Uint8Array[]>;
  getMetadata(input: OptionalPdfOptionsInput): Promise<PdfMetadataResult>;
  setMetadata(input: PdfOptionsInput): Promise<Uint8Array>;
  imagesToPdf(input: ImagesToPdfInput): Promise<Uint8Array>;
  validatePdf(input: PdfInput): Promise<string>;
  /** Visible text per page; `optionsJson` is a `PageTextOptions` JSON. */
  pageText(input: OptionalPdfOptionsInput): Promise<PageTextResult>;
  /** Image manifest per page, without bytes; `PageImagesOptions` JSON. */
  pageImages(input: OptionalPdfOptionsInput): Promise<PageImagesResult>;
  /** One image with its bytes; `PageImageOptions` JSON. */
  pageImage(input: PdfOptionsInput): Promise<PageImageResult>;
  /** Maps a region between percent, points and pixels; `MapPageRegionOptions` JSON. */
  mapPageRegion(input: OptionsJsonInput): Promise<MapPageRegionResult>;
  close(): Promise<void>;
  engineVersion(): Promise<string>;
}

export declare class EngineWorkerError extends Error implements EngineErrorEnvelope {
  constructor(code: EngineWorkerErrorCode, message: string, detail?: EngineErrorDetail);
  code: EngineWorkerErrorCode;
  detail?: EngineErrorDetail;
  /** @deprecated String alias: the string detail itself, or a structured
   * detail's `reason` slug. Use detail. */
  engineMessage?: string;
}

export declare function createPdfEngineWorker(options?: PdfEngineWorkerOptions): PdfEngineWorker;
