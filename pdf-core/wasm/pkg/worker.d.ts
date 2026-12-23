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
   * `over_redaction`: an area also removed content that only partly overlapped
   * it. The `*_removed` codes each report one kind of hidden document data
   * that redaction removed because it can hold a copy of the redacted text;
   * they appear at most once, with kind `document` and page 0.
   */
  code: 'over_redaction'
    | 'document_info_removed'
    | 'xmp_metadata_removed'
    | 'attachments_removed'
    | 'bookmarks_removed'
    | 'named_destinations_removed'
    | 'page_labels_removed'
    | 'thumbnails_removed'
    | 'piece_info_removed';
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
}

export interface PageTextPage {
  pageIndex: number;
  /** `null` only when the page box itself cannot be read. */
  page: PageGeometry | null;
  /** Set when the page could not be read; its text is then empty. */
  failure: PageFailure | null;
  /** Visible text in content order, lines separated by `\n`. */
  text: string;
  hasVisibleText: boolean;
  /** No visible text, but at least one visible image. */
  imageOnly: boolean;
  /** No visible text and the page draws something, the parts of its images
   * that can show (placement cut to the page and the clipping) cover at least
   * a quarter of the page (a scan with a native header), or it could not be read. */
  needsRecognition: boolean;
  /** Draws nothing visible at all. */
  empty: boolean;
  visibleImages: number;
  /** Glyphs left out of `text`. */
  leftOut: {
    /** Invisible render mode, transparent paint, zero size, hidden optional
     * content, or filled in plain white with nothing painted behind it (white
     * text under a blend mode other than Normal, a soft mask or a transfer
     * function, on the text or an enclosing Form XObject, is returned). */
    invisible: number;
    /** No part of the clipping region (the part inside every clipping path
     * in force at once) comes within 0.01 pt of the glyph (0.02 pt when a
     * curved clipping path is in force), or the glyph is drawn under a
     * clipping shape that cannot be kept exactly. */
    clipped: number;
    /** Under later opaque rectangles or images, judged together. */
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
  failure: PageFailure | null;
  text: string;
  /** Glyphs inside the region, visible or not. */
  glyphCount: number;
  /** Glyphs inside the region that are not visible. */
  hiddenGlyphCount: number;
}

export interface PageTextResult {
  pageCount: number;
  pages: PageTextPage[];
  regions: PageTextRegion[];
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
  | "truncated_data" | "encode_failed";

export interface PageImageInfo {
  imageIndex: number;
  origin: "xobject" | "inline";
  pixelWidth: number;
  pixelHeight: number;
  bitsPerComponent: number | null;
  colorSpace: "gray" | "rgb" | "cmyk" | "indexed" | "mask" | "other";
  filters: string[];
  /** Has a mask or soft mask; masks are not applied to returned bytes. */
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
}

export interface PageImagesPage {
  pageIndex: number;
  page: PageGeometry | null;
  failure: PageFailure | null;
  hasVisibleText: boolean;
  needsRecognition: boolean;
  /** At least one image can be returned; false on a page that needs
   * recognition means no usable picture (for example outlined text). */
  imageAvailable: boolean;
  empty: boolean;
  images: PageImageInfo[];
  /** Images drawn wholly off the page or clipped away. */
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
  /** Clamped to the image; `null` without an image or when the region misses it. */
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
