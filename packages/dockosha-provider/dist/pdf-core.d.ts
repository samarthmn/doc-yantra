import { type MapPageRegionInput, type MapPageRegionResult, type MergeAndWatermarkOptions, type PageCountResult, type PageImageOptions, type PageImageResult, type PageImagesOptions, type PageImagesResult, type PageTextOptions, type PageTextResult, type PdfResult, type ProbeResult, type ProviderBinary, type RedactionResult } from "./provider-interface.js";
export declare const mergeAndWatermark: (options: MergeAndWatermarkOptions) => Promise<PdfResult>;
export declare const csvToPdf: (csvBytes: ProviderBinary, timeoutMs?: number) => Promise<PdfResult>;
export declare const markdownToPdf: (markdown: string, timeoutMs?: number) => Promise<PdfResult>;
export declare const redactPdfWithReport: (pdf: ProviderBinary, areasJson: string, timeoutMs?: number) => Promise<RedactionResult>;
export declare const probePdfEngine: (timeoutMs?: number) => Promise<ProbeResult>;
export declare const pageCount: (pdf: ProviderBinary, timeoutMs?: number) => Promise<PageCountResult>;
export declare const pageText: (pdf: ProviderBinary, options?: PageTextOptions) => Promise<PageTextResult>;
export declare const pageImages: (pdf: ProviderBinary, options?: PageImagesOptions) => Promise<PageImagesResult>;
export declare const pageImage: (pdf: ProviderBinary, options: PageImageOptions) => Promise<PageImageResult>;
export declare const mapPageRegion: (input: MapPageRegionInput) => Promise<MapPageRegionResult>;
//# sourceMappingURL=pdf-core.d.ts.map