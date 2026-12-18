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
