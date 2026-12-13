import { z } from "zod";
import {
  createEngineFailure,
  normalizeEngineError,
  toFailureResult,
  type EngineOperation,
} from "./engine-errors.js";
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
export type PdfToolFailure = ProviderFailure & { ok: false };
export type PdfToolResult = { ok: true; pdf: ArrayBuffer } | PdfToolFailure;
export type SplitPdfResult = { ok: true; pdfs: ArrayBuffer[] } | PdfToolFailure;

export interface PdfToolMetadata {
  title: string | null;
  author: string | null;
  subject: string | null;
  keywords: string | null;
  creator: string | null;
  producer: string | null;
  hasXmp: boolean;
}

export type GetMetadataResult =
  | { ok: true; metadata: PdfToolMetadata }
  | PdfToolFailure;

interface TimedOptions {
  /** Absolute budget for the call, in milliseconds. */
  timeoutMs?: number;
}

export type StampPosition =
  | "bottom-right"
  | "bottom-center"
  | "bottom-left"
  | "top-right"
  | "top-center"
  | "top-left";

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

const bytesSchema = z.instanceof(Uint8Array);
const partsSchema = z.array(bytesSchema);
const metadataSchema = z.object({
  title: z.string().nullable(),
  author: z.string().nullable(),
  subject: z.string().nullable(),
  keywords: z.string().nullable(),
  creator: z.string().nullable(),
  producer: z.string().nullable(),
  hasXmp: z.boolean(),
});

const toUint8 = (bytes: PdfToolBinary): Uint8Array =>
  bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);

const toArrayBuffer = (bytes: Uint8Array): ArrayBuffer => {
  const buffer = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buffer).set(bytes);
  return buffer;
};

/** Splits the call budget from the engine options. */
const splitOptions = (
  options: TimedOptions | undefined,
): { optionsJson: string; timeoutMs?: number } => {
  const { timeoutMs, ...engineOptions } = options ?? {};
  return { optionsJson: JSON.stringify(engineOptions), timeoutMs };
};

const invalidOutput = (
  operation: EngineOperation,
  error: z.ZodError,
): PdfToolFailure =>
  toFailureResult(
    createEngineFailure({
      code: "invalid_output",
      message: "The PDF engine returned an invalid result.",
      operation,
      format: "pdf",
      detail: z.prettifyError(error),
    }),
  );

const run = async <Schema extends z.ZodType, Result>(
  operation: EngineOperation,
  fallbackMessage: string,
  call: () => Promise<unknown>,
  schema: Schema,
  wrap: (value: z.infer<Schema>) => Result,
): Promise<Result | PdfToolFailure> => {
  try {
    const parsed = schema.safeParse(await call());
    if (!parsed.success) return invalidOutput(operation, parsed.error);
    return wrap(parsed.data);
  } catch (error) {
    return toFailureResult(
      normalizeEngineError(error, { operation, format: "pdf", fallbackMessage }),
    );
  }
};

/** Creates the PDF tools over `engine`, usually `createPdfEngineWorker()`. */
export const createPdfTools = (engine: PdfToolsEngine): PdfTools => {
  const pdfTool =
    (
      method: Exclude<keyof PdfToolsEngine, "imagesToPdf" | "splitPdf" | "getMetadata">,
      operation: EngineOperation,
      fallbackMessage: string,
    ) =>
    (input: PdfToolBinary, options?: TimedOptions): Promise<PdfToolResult> =>
      run(
        operation,
        fallbackMessage,
        () => engine[method]({ pdf: toUint8(input), ...splitOptions(options) }),
        bytesSchema,
        (pdf) => ({ ok: true as const, pdf: toArrayBuffer(pdf) }),
      );

  return {
    stampPageNumbers: pdfTool(
      "stampPageNumbers",
      "watermark",
      "The PDF engine failed to stamp page numbers.",
    ),
    stampBates: pdfTool("stampBates", "watermark", "The PDF engine failed to stamp Bates numbers."),
    extractPages: pdfTool("extractPages", "merge", "The PDF engine failed to extract pages."),
    deletePages: pdfTool("deletePages", "merge", "The PDF engine failed to delete pages."),
    reorderPages: pdfTool("reorderPages", "merge", "The PDF engine failed to reorder pages."),
    rotatePages: pdfTool("rotatePages", "merge", "The PDF engine failed to rotate pages."),
    setMetadata: pdfTool("setMetadata", "merge", "The PDF engine failed to write metadata."),
    splitPdf: (input, options) =>
      run(
        "merge",
        "The PDF engine failed to split this document.",
        () => engine.splitPdf({ pdf: toUint8(input), ...splitOptions(options) }),
        partsSchema,
        (parts) => ({ ok: true as const, pdfs: parts.map(toArrayBuffer) }),
      ),
    getMetadata: (input, options) =>
      run(
        "merge",
        "The PDF engine failed to read metadata.",
        () => engine.getMetadata({ pdf: toUint8(input), ...splitOptions(options) }),
        metadataSchema,
        (metadata) => ({ ok: true as const, metadata }),
      ),
    imagesToPdf: (input, options) =>
      run(
        "conversion",
        "The PDF engine failed to turn these pictures into a PDF.",
        () =>
          engine.imagesToPdf({
            images: input.map(toUint8),
            ...splitOptions(options),
          }),
        bytesSchema,
        (pdf) => ({ ok: true as const, pdf: toArrayBuffer(pdf) }),
      ),
  };
};
