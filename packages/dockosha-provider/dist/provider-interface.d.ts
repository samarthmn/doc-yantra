/**
 * Vendored from DocKosha packages/provider-interface/src/index.ts.
 *
 * DocKosha is the source of truth while the interface package is local-only.
 * Before publishing this adapter, replace this vendored file with the
 * published @dockosha/provider-interface dependency and import its types.
 */
export declare const PROVIDER_ERROR_CODES: readonly ["invalid_input", "unsupported_format", "unsupported_feature", "missing_glyph", "missing_asset", "password_protected", "malformed_container", "resource_limit", "invalid_output", "internal_error", "deadline_exceeded", "queue_busy", "worker_boot_failed", "engine_unavailable", "trap", "protocol_error"];
export type ProviderErrorCode = (typeof PROVIDER_ERROR_CODES)[number];
export declare const PROVIDER_OPERATIONS: readonly ["merge", "watermark", "csv", "markdown", "redaction", "page_count", "conversion", "office_conversion", "probe", "page_text", "page_images"];
export type ProviderOperation = (typeof PROVIDER_OPERATIONS)[number];
export type ProviderErrorContext = null | boolean | number | string | ProviderErrorContext[] | {
    [key: string]: ProviderErrorContext;
};
export type ProviderErrorDetail = string | {
    reason?: string;
    context?: ProviderErrorContext;
    [key: string]: unknown;
};
export interface ProviderFailure {
    code: ProviderErrorCode;
    message: string;
    operation: ProviderOperation;
    format?: string;
    retryable: boolean;
    detail?: ProviderErrorDetail;
}
export type ProviderFailureResult = ProviderFailure & {
    ok: false;
};
export type PdfResult = {
    ok: true;
    pdf: ArrayBuffer;
} | ProviderFailureResult;
export type OfficePdfResult = {
    ok: true;
    pdf: ArrayBuffer;
    ms: number;
} | ProviderFailureResult;
export type RedactionWarning = string | {
    /**
     * A person should look at `over_redaction` (more was removed than the
     * areas cover), `covered_text_kept` (a black area covers text that stays),
     * `possible_copy_kept` (a link, note, form field or picture that stays may
     * show what was removed) and any code that is not known here.
     *
     * For information: `hidden_text_removed`, and one code with the kind
     * `document` and page 0 for each kind of document data that was removed:
     * `document_info_removed`, `xmp_metadata_removed`, `attachments_removed`,
     * `bookmarks_removed`, `named_destinations_removed`,
     * `page_labels_removed`, `thumbnails_removed`, `piece_info_removed`,
     * `tags_removed`, `scripts_removed`, `form_data_removed` and
     * `hidden_pages_removed`.
     */
    code: string;
    page: number;
    kind?: string;
    message?: string;
};
export type RedactionResult = {
    ok: true;
    pdf: ArrayBuffer;
    pageCount: number;
    warnings: RedactionWarning[];
} | ProviderFailureResult;
export type PageCountResult = {
    ok: true;
    pageCount: number;
} | ProviderFailureResult;
export type ProbeResult = {
    ok: true;
    bootDurationMs: number;
} | (ProviderFailureResult & {
    bootDurationMs: number;
});
export type ProviderBinary = ArrayBuffer | Uint8Array;
export interface MergeAndWatermarkOptions {
    pdfs: ProviderBinary[];
    watermarkPayloadJson?: string | null;
    watermarkImageBytes?: ProviderBinary | null;
    timeoutMs?: number;
}
/** Page box in PDF points (CropBox, else MediaBox) and its rotation. */
export interface PageGeometry {
    box: {
        left: number;
        bottom: number;
        width: number;
        height: number;
    };
    /** Clockwise display rotation. */
    rotation: 0 | 90 | 180 | 270;
    /** Page size as displayed, after rotation. */
    displayedWidth: number;
    displayedHeight: number;
}
/** Why one page (or region) gave no result; the rest of the call stands. */
export interface PageFailure {
    kind: "unsupported" | "too_large" | "unreadable";
    code: ProviderErrorCode;
    message: string;
}
/**
 * Why a page has no text, or not all of it. The first one that applies:
 * - `damaged`: the page's data is broken or cut off
 * - `too_complex`: past a limit on size, memory or time
 * - `unsupported`: uses something the engine does not know
 * - `visibility_unclear`: the engine cannot tell what a reader sees
 * - `scan`: pictures cover at least a quarter of the page
 * - `unknown_letters`: the font does not say which letters it shows, for all
 *   of the text or for a good part of it; `text` then has the rest
 * - `no_text`: shapes, small pictures or comments only
 *
 * The first four also set the page's `failure`.
 */
export type PageReadReason = "damaged" | "too_complex" | "unsupported" | "visibility_unclear" | "scan" | "unknown_letters" | "no_text";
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
export interface PageTextOptions {
    /** Zero-based pages; default every page, at most 2,000 per call. */
    pageIndexes?: number[];
    /** Up to 800 regions on the requested pages whose visible text is returned. */
    regions?: Array<PercentRegion & {
        pageIndex: number;
    }>;
    /** Up to 200 phrases to find in the visible text of the requested pages. */
    phrases?: PhraseQuery[];
    timeoutMs?: number;
}
export interface PhraseQuery {
    pageIndex: number;
    /** 1 to 500 characters. Found as whole words in the same case. */
    text: string;
}
export interface PageText {
    pageIndex: number;
    page: PageGeometry | null;
    failure: PageFailure | null;
    /** Visible text only, lines separated by "\n". */
    text: string;
    hasVisibleText: boolean;
    /** No visible text, but at least one visible image. */
    imageOnly: boolean;
    /**
     * `text` is not all there is to read: no visible text although the page
     * draws something, pictures over at least a quarter of the page (a scan with
     * a typed header), a good part of the letters unknown, or a page that could
     * not be read.
     */
    needsRecognition: boolean;
    /** Why the page needs recognition; set exactly when `needsRecognition` is. */
    reason: PageReadReason | null;
    /** A comment or form field that a reader can see has text. It is not in `text`. */
    hasCommentText: boolean;
    /** Draws nothing visible at all. */
    empty: boolean;
    visibleImages: number;
    /** Glyphs left out of `text` because a reader does not see them. */
    leftOut: {
        /**
         * Invisible render mode, transparent paint, under 1 pt in size, on a layer
         * that is switched off, or in the colour of what is behind it.
         */
        invisible: number;
        /** Too little of its ink lies inside all clipping paths at once. */
        clipped: number;
        /** Too little of its ink can be seen under what is painted later. */
        covered: number;
        outsidePage: number;
        unmapped: number;
    };
}
export interface RegionText {
    /** Position in the request's `regions`. */
    index: number;
    pageIndex: number;
    /** The page's failure, but `null` on a `visibility_unclear` page. */
    failure: PageFailure | null;
    /** Empty on a `visibility_unclear` page. */
    text: string;
    /** Visible or not; also counted on a `visibility_unclear` page. */
    glyphCount: number;
    hiddenGlyphCount: number;
}
/** The part of a found phrase on one line. */
export interface PhraseLine {
    /** The full letters, for showing where the phrase is. */
    area: PercentRegion;
    /** A thin strip through the letters. Redact this one: it leaves the lines above and below alone. */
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
    /** The page's reason. When set, the phrase may be on the page although `places` is empty. */
    reason: PageReadReason | null;
    /** Empty when the phrase is not in the page's visible text. */
    places: PhrasePlace[];
}
export type PageTextResult = {
    ok: true;
    pageCount: number;
    pages: PageText[];
    regions: RegionText[];
    /** One entry for each requested phrase; `[]` without phrases. */
    phrases: PhraseResult[];
} | ProviderFailureResult;
export interface PageImagesOptions {
    /** Zero-based pages; default every page, at most 2,000 pages and 1,000 images per call. */
    pageIndexes?: number[];
    /** 1 to 100,000,000; default 50,000,000. */
    maxPixels?: number;
    /** 1 to 67,108,864; default 33,554,432. */
    maxImageBytes?: number;
    timeoutMs?: number;
}
export interface PageImageOptions {
    pageIndex: number;
    /** As listed by `pageImages`. */
    imageIndex: number;
    maxPixels?: number;
    maxImageBytes?: number;
    timeoutMs?: number;
}
export interface PageImageInfo {
    imageIndex: number;
    origin: "xobject" | "inline";
    pixelWidth: number;
    pixelHeight: number;
    bitsPerComponent: number | null;
    colorSpace: "gray" | "rgb" | "cmyk" | "indexed" | "mask" | "other";
    filters: string[];
    /** Has a mask of its own; masks are not applied to returned bytes. */
    hasMask: boolean;
    /** Image space (unit square) to PDF points. */
    matrix: [number, number, number, number, number, number];
    points: PointRegion;
    /** May extend outside 0..100 when the image runs off the page. */
    percent: PercentRegion;
    status: "ok" | "unreadable" | "too_large";
    /**
     * Why the image is unreadable or too large (for example `jbig2`,
     * `pixel_limit`, `partly_hidden`, `visibility_unclear`).
     */
    reason: string | null;
    format: "jpeg" | "png" | null;
    mimeType: "image/jpeg" | "image/png" | null;
    byteLength: number | null;
    /** Why a viewer cannot draw this picture completely; `null` when it can. */
    drawRefusal: "damaged" | "too_complex" | "unsupported" | null;
}
export interface PageImages {
    pageIndex: number;
    page: PageGeometry | null;
    failure: PageFailure | null;
    hasVisibleText: boolean;
    needsRecognition: boolean;
    /**
     * The same as in page text, unless the text of the regions requested there
     * took the page over its text limit: only page text then says `too_complex`.
     */
    reason: PageReadReason | null;
    /** The same as in page text, with the same exception as `reason`. */
    hasCommentText: boolean;
    /**
     * At least one listed image has the status `ok`, so that its bytes can be
     * returned. Independent of `needsRecognition`: a scan can have both.
     */
    imageAvailable: boolean;
    empty: boolean;
    images: PageImageInfo[];
    leftOutImages: number;
}
export type PageImagesResult = {
    ok: true;
    pageCount: number;
    pages: PageImages[];
} | ProviderFailureResult;
export type PageImageResult = {
    ok: true;
    pageIndex: number;
    page: PageGeometry;
    image: PageImageInfo;
    /** JPEG or PNG when `image.status` is `ok`, otherwise `null`. */
    bytes: ArrayBuffer | null;
} | ProviderFailureResult;
export type MapPageRegionInput = {
    page: Pick<PageGeometry, "box" | "rotation">;
    image?: Pick<PageImageInfo, "matrix" | "pixelWidth" | "pixelHeight">;
    timeoutMs?: number;
} & ({
    from: "percent";
    region: PercentRegion;
} | {
    from: "points";
    region: PointRegion;
} | {
    from: "pixels";
    region: PixelRegion;
});
export type MapPageRegionResult = {
    ok: true;
    percent: PercentRegion;
    points: PointRegion;
    /** `null` without an image, or when the region misses it or has no width or height. */
    pixels: PixelRegion | null;
} | ProviderFailureResult;
export interface DocumentProcessingProvider {
    readonly id: string;
    readonly capabilities: ReadonlySet<ProviderOperation>;
    mergeAndWatermark(options: MergeAndWatermarkOptions): Promise<PdfResult>;
    pageCount(pdf: ProviderBinary, timeoutMs?: number): Promise<PageCountResult>;
    csvToPdf?(csvBytes: ProviderBinary, timeoutMs?: number): Promise<PdfResult>;
    markdownToPdf?(markdown: string, timeoutMs?: number): Promise<PdfResult>;
    officeToPdf?(bytes: ProviderBinary, extension: string, timeoutMs?: number): Promise<OfficePdfResult>;
    redactPdfWithReport?(pdf: ProviderBinary, areasJson: string, timeoutMs?: number): Promise<RedactionResult>;
    probe?(timeoutMs?: number): Promise<ProbeResult>;
    /** Capability `page_text`. */
    pageText?(pdf: ProviderBinary, options?: PageTextOptions): Promise<PageTextResult>;
    /** Capability `page_images`: the image manifest, without bytes. */
    pageImages?(pdf: ProviderBinary, options?: PageImagesOptions): Promise<PageImagesResult>;
    /** Capability `page_images`: one image with its bytes. */
    pageImage?(pdf: ProviderBinary, options: PageImageOptions): Promise<PageImageResult>;
    /** Capability `page_images`: maps a region between percent, points and pixels. */
    mapPageRegion?(input: MapPageRegionInput): Promise<MapPageRegionResult>;
}
//# sourceMappingURL=provider-interface.d.ts.map