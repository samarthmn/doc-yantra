import type { ProviderFailure } from "./provider-interface.js";
/**
 * Page tools, stamps, metadata and images-to-PDF over the DocYantra PDF
 * worker. Each tool calls one engine export and returns either its result or
 * a failure in the engine-error shape the provider uses everywhere else.
 * Failures report the nearest provider operation: stamps are `watermark`,
 * page tools and metadata are `merge` (PDF assembly) and images-to-PDF is
 * `conversion`.
 */
export type PdfToolBinary = ArrayBuffer | Uint8Array;
export type PdfToolFailure = ProviderFailure & {
    ok: false;
};
export type PdfToolResult = {
    ok: true;
    pdf: ArrayBuffer;
} | PdfToolFailure;
export type SplitPdfResult = {
    ok: true;
    pdfs: ArrayBuffer[];
} | PdfToolFailure;
export interface PdfToolMetadata {
    title: string | null;
    author: string | null;
    subject: string | null;
    keywords: string | null;
    creator: string | null;
    producer: string | null;
    hasXmp: boolean;
}
export type GetMetadataResult = {
    ok: true;
    metadata: PdfToolMetadata;
} | PdfToolFailure;
interface TimedOptions {
    /** Absolute budget for the call, in milliseconds. */
    timeoutMs?: number;
}
export type StampPosition = "bottom-right" | "bottom-center" | "bottom-left" | "top-right" | "top-center" | "top-left";
export interface StampPageNumbersOptions extends TimedOptions {
    template?: string;
    position?: StampPosition;
    fontSizePt?: number;
    startAt?: number;
}
export interface StampBatesOptions extends TimedOptions {
    prefix?: string;
    suffix?: string;
    digits?: number;
    startAt?: number;
    position?: StampPosition;
    fontSizePt?: number;
}
export interface PageListOptions extends TimedOptions {
    pages: number[];
}
export interface ReorderPagesOptions extends TimedOptions {
    order: number[];
}
export interface RotatePagesOptions extends TimedOptions {
    pages: number[];
    degrees: 90 | 180 | 270;
}
export interface SetMetadataOptions extends TimedOptions {
    title?: string | null;
    author?: string | null;
    subject?: string | null;
    keywords?: string | null;
    creator?: string | null;
    producer?: string | null;
}
export interface ImagesToPdfOptions extends TimedOptions {
    pageSize?: "letter" | "letterLandscape" | "a4";
    marginPt?: number;
}
interface EnginePdfInput {
    pdf: Uint8Array;
    optionsJson: string;
    timeoutMs?: number;
}
/** The worker methods the tools call (`createPdfEngineWorker()` provides them). */
export interface PdfToolsEngine {
    stampPageNumbers(input: EnginePdfInput): Promise<unknown>;
    stampBates(input: EnginePdfInput): Promise<unknown>;
    extractPages(input: EnginePdfInput): Promise<unknown>;
    deletePages(input: EnginePdfInput): Promise<unknown>;
    reorderPages(input: EnginePdfInput): Promise<unknown>;
    rotatePages(input: EnginePdfInput): Promise<unknown>;
    splitPdf(input: EnginePdfInput): Promise<unknown>;
    getMetadata(input: EnginePdfInput): Promise<unknown>;
    setMetadata(input: EnginePdfInput): Promise<unknown>;
    imagesToPdf(input: {
        images: Uint8Array[];
        optionsJson: string;
        timeoutMs?: number;
    }): Promise<unknown>;
}
export interface PdfTools {
    stampPageNumbers(input: PdfToolBinary, options?: StampPageNumbersOptions): Promise<PdfToolResult>;
    stampBates(input: PdfToolBinary, options?: StampBatesOptions): Promise<PdfToolResult>;
    extractPages(input: PdfToolBinary, options: PageListOptions): Promise<PdfToolResult>;
    deletePages(input: PdfToolBinary, options: PageListOptions): Promise<PdfToolResult>;
    reorderPages(input: PdfToolBinary, options: ReorderPagesOptions): Promise<PdfToolResult>;
    rotatePages(input: PdfToolBinary, options: RotatePagesOptions): Promise<PdfToolResult>;
    splitPdf(input: PdfToolBinary, options?: TimedOptions): Promise<SplitPdfResult>;
    getMetadata(input: PdfToolBinary, options?: TimedOptions): Promise<GetMetadataResult>;
    setMetadata(input: PdfToolBinary, options: SetMetadataOptions): Promise<PdfToolResult>;
    imagesToPdf(input: PdfToolBinary[], options?: ImagesToPdfOptions): Promise<PdfToolResult>;
}
/** Creates the PDF tools over `engine`, usually `createPdfEngineWorker()`. */
export declare const createPdfTools: (engine: PdfToolsEngine) => PdfTools;
export {};
//# sourceMappingURL=pdf-tools.d.ts.map