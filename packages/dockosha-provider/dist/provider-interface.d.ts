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
    timeoutMs?: number;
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
     * No visible text and the page draws something, the parts of its images
     * that can show cover at least a quarter of the page (a scan with a native
     * header), or it could not be read.
     */
    needsRecognition: boolean;
    /** Draws nothing visible at all. */
    empty: boolean;
    visibleImages: number;
    /** Glyphs left out of `text`. */
    leftOut: {
        /**
         * Invisible render mode, transparent paint, zero size, hidden optional
         * content, or filled in plain white with nothing painted behind it.
         */
        invisible: number;
        clipped: number;
        covered: number;
        outsidePage: number;
        unmapped: number;
    };
}
export interface RegionText {
    /** Position in the request's `regions`. */
    index: number;
    pageIndex: number;
    failure: PageFailure | null;
    text: string;
    glyphCount: number;
    hiddenGlyphCount: number;
}
export type PageTextResult = {
    ok: true;
    pageCount: number;
    pages: PageText[];
    regions: RegionText[];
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
    /** Masks are not applied to returned bytes. */
    hasMask: boolean;
    /** Image space (unit square) to PDF points. */
    matrix: [number, number, number, number, number, number];
    points: PointRegion;
    /** May extend outside 0..100 when the image runs off the page. */
    percent: PercentRegion;
    status: "ok" | "unreadable" | "too_large";
    /** Why the image is unreadable or too large (for example `jbig2`, `pixel_limit`). */
    reason: string | null;
    format: "jpeg" | "png" | null;
    mimeType: "image/jpeg" | "image/png" | null;
    byteLength: number | null;
}
export interface PageImages {
    pageIndex: number;
    page: PageGeometry | null;
    failure: PageFailure | null;
    hasVisibleText: boolean;
    needsRecognition: boolean;
    /** False on a page that needs recognition: no picture of it can be returned. */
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
    /** `null` without an image or when the region misses it. */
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