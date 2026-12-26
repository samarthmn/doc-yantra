import { createRequire } from "node:module";
import { performance } from "node:perf_hooks";
import { z } from "zod";
import {
  DOCUMENT_CONVERSION_MAX_INPUT_BYTES,
  DOCUMENT_CONVERSION_TIMEOUT_MS,
  ENGINE_BOOT_PROBE_TIMEOUT_MS,
  PDF_MERGE_MAX_TOTAL_BYTES,
  PDF_PROCESSING_MAX_INPUT_BYTES,
} from "./constants.js";
import {
  createEngineFailure,
  normalizeEngineError,
  toFailureResult,
  type EngineOperation,
} from "./engine-errors.js";
import {
  PROVIDER_ERROR_CODES,
  type MapPageRegionInput,
  type MapPageRegionResult,
  type MergeAndWatermarkOptions,
  type PageCountResult,
  type PageImageOptions,
  type PageImageResult,
  type PageImagesOptions,
  type PageImagesResult,
  type PageTextOptions,
  type PageTextResult,
  type PdfResult,
  type ProbeResult,
  type ProviderBinary,
  type ProviderFailure,
  type RedactionResult,
} from "./provider-interface.js";

type PdfOptionsInput = {
  pdf: Uint8Array;
  optionsJson: string;
  timeoutMs?: number;
};

type PdfWorkerClient = {
  mergePdfs(input: {
    pdfs: ProviderBinary[];
    watermarkJson?: string;
    watermarkImage?: ProviderBinary;
    timeoutMs?: number;
  }): Promise<unknown>;
  csvToPdf(input: {
    csv: ProviderBinary;
    timeoutMs?: number;
  }): Promise<unknown>;
  markdownToPdf(input: {
    markdown: string;
    timeoutMs?: number;
  }): Promise<unknown>;
  textToPdf(input: {
    text: string;
    timeoutMs?: number;
  }): Promise<unknown>;
  redactPdfWithReport(input: {
    pdf: ProviderBinary;
    areasJson: string;
    timeoutMs?: number;
  }): Promise<unknown>;
  pageCount(input: {
    pdf: ProviderBinary;
    timeoutMs?: number;
  }): Promise<unknown>;
  pageText(input: PdfOptionsInput): Promise<unknown>;
  pageImages(input: PdfOptionsInput): Promise<unknown>;
  pageImage(input: PdfOptionsInput): Promise<unknown>;
  mapPageRegion(input: {
    optionsJson: string;
    timeoutMs?: number;
  }): Promise<unknown>;
  engineVersion(): Promise<unknown>;
  close(): Promise<void>;
};

type PdfWorkerModule = {
  createPdfEngineWorker(options?: {
    defaultTimeoutMs?: number;
  }): PdfWorkerClient;
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);

const isPdfWorkerModule = (value: unknown): value is PdfWorkerModule =>
  isRecord(value) && typeof value.createPdfEngineWorker === "function";

const binaryOutputSchema = z.instanceof(Uint8Array);
const engineVersionSchema = z.string().min(1);
const redactionReportSchema = z.object({
  pdf: z.instanceof(Uint8Array),
  pageCount: z.number().int().positive(),
  warnings: z
    .array(
      z.union([
        z.string().max(512),
        z.object({
          code: z.string().trim().min(1).max(64),
          page: z.number().int().nonnegative(),
          kind: z.string().trim().min(1).max(64).optional(),
          message: z.string().max(512).optional(),
        }),
      ]),
    )
    .max(1_024),
});

const count = z.number().int().nonnegative();
const finite = z.number().finite();
const pageFailureSchema = z
  .object({
    kind: z.enum(["unsupported", "too_large", "unreadable"]),
    code: z.enum(PROVIDER_ERROR_CODES),
    message: z.string().max(1_024),
  })
  .nullable();
const pageReadReasonSchema = z
  .enum([
    "damaged",
    "too_complex",
    "unsupported",
    "visibility_unclear",
    "scan",
    "unknown_letters",
    "no_text",
  ])
  .nullable();
const pageGeometrySchema = z.object({
  box: z.object({
    left: finite,
    bottom: finite,
    width: finite.positive(),
    height: finite.positive(),
  }),
  rotation: z.union([
    z.literal(0),
    z.literal(90),
    z.literal(180),
    z.literal(270),
  ]),
  displayedWidth: finite.positive(),
  displayedHeight: finite.positive(),
});
const percentSchema = z.object({
  left: finite,
  top: finite,
  width: finite,
  height: finite,
});
const pointsSchema = z.object({
  left: finite,
  bottom: finite,
  width: finite,
  height: finite,
});
const pixelsSchema = z.object({
  x: count,
  y: count,
  width: count,
  height: count,
});
const pageTextSchema = z.object({
  pageCount: z.number().int().positive(),
  pages: z
    .array(
      z.object({
        pageIndex: count,
        page: pageGeometrySchema.nullable(),
        failure: pageFailureSchema,
        text: z.string(),
        hasVisibleText: z.boolean(),
        imageOnly: z.boolean(),
        needsRecognition: z.boolean(),
        reason: pageReadReasonSchema,
        hasCommentText: z.boolean(),
        empty: z.boolean(),
        visibleImages: count,
        leftOut: z.object({
          invisible: count,
          clipped: count,
          covered: count,
          outsidePage: count,
          unmapped: count,
        }),
      }),
    )
    .max(2_000),
  regions: z
    .array(
      z.object({
        index: count,
        pageIndex: count,
        failure: pageFailureSchema,
        text: z.string(),
        glyphCount: count,
        hiddenGlyphCount: count,
      }),
    )
    .max(800),
  phrases: z
    .array(
      z.object({
        index: count,
        pageIndex: count,
        reason: pageReadReasonSchema,
        places: z
          .array(
            z.object({
              lines: z
                .array(
                  z.object({ area: percentSchema, redactArea: percentSchema }),
                )
                .max(2_000),
            }),
          )
          .max(2_000),
      }),
    )
    .max(200),
});
const pageImageInfoSchema = z.object({
  imageIndex: count,
  origin: z.enum(["xobject", "inline"]),
  pixelWidth: count,
  pixelHeight: count,
  bitsPerComponent: count.nullable(),
  colorSpace: z.enum(["gray", "rgb", "cmyk", "indexed", "mask", "other"]),
  // Names come from the file; the worker limits the size of the whole answer.
  filters: z.array(z.string()).max(32),
  hasMask: z.boolean(),
  matrix: z.tuple([finite, finite, finite, finite, finite, finite]),
  points: pointsSchema,
  percent: percentSchema,
  status: z.enum(["ok", "unreadable", "too_large"]),
  reason: z.string().max(64).nullable(),
  format: z.enum(["jpeg", "png"]).nullable(),
  mimeType: z.enum(["image/jpeg", "image/png"]).nullable(),
  byteLength: count.nullable(),
  drawRefusal: z.enum(["damaged", "too_complex", "unsupported"]).nullable(),
});
const pageImagesSchema = z.object({
  pageCount: z.number().int().positive(),
  pages: z
    .array(
      z.object({
        pageIndex: count,
        page: pageGeometrySchema.nullable(),
        failure: pageFailureSchema,
        hasVisibleText: z.boolean(),
        needsRecognition: z.boolean(),
        reason: pageReadReasonSchema,
        hasCommentText: z.boolean(),
        imageAvailable: z.boolean(),
        empty: z.boolean(),
        images: z.array(pageImageInfoSchema).max(1_000),
        leftOutImages: count,
      }),
    )
    .max(2_000),
});
const pageImageSchema = z.object({
  pageIndex: count,
  page: pageGeometrySchema,
  image: pageImageInfoSchema,
  bytes: z.instanceof(Uint8Array).nullable(),
});
const mappedRegionSchema = z.object({
  percent: percentSchema,
  points: pointsSchema,
  pixels: pixelsSchema.nullable(),
});

const requireCjs = createRequire(__filename);
const PDF_ENGINE_UNAVAILABLE_MESSAGE =
  "The PDF engine is temporarily unavailable.";
let worker: PdfWorkerClient | null = null;
let createWorker: ((defaultTimeoutMs?: number) => PdfWorkerClient) | null =
  null;
let startupFailure: ProviderFailure | null = null;
let hasReportedVersion = false;
let testIdleClose: ReturnType<typeof setTimeout> | null = null;

const unknownDetail = (error: unknown): string | undefined =>
  error instanceof Error
    ? error.message
    : typeof error === "string" && error.length > 0
      ? error
      : undefined;

try {
  const loaded: unknown = requireCjs("@samarthmn/doc-yantra/worker");
  if (!isPdfWorkerModule(loaded)) {
    throw new Error("PDF worker entrypoint has an invalid export contract");
  }
  createWorker = (defaultTimeoutMs) =>
    loaded.createPdfEngineWorker(
      defaultTimeoutMs === undefined ? {} : { defaultTimeoutMs },
    );
} catch (error) {
  startupFailure = createEngineFailure({
    code: "worker_boot_failed",
    message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
    operation: "probe",
    format: "pdf",
    detail: unknownDetail(error),
  });
}

const scheduleTestIdleClose = (): void => {
  if (process.env.NODE_TEST_CONTEXT === undefined || !worker) return;
  if (testIdleClose) clearTimeout(testIdleClose);
  testIdleClose = setTimeout(() => {
    const current = worker;
    worker = null;
    hasReportedVersion = false;
    testIdleClose = null;
    void current?.close();
  }, 100);
  testIdleClose.unref();
};

const contextualFailure = (
  failure: ProviderFailure,
  operation: EngineOperation,
  format: string,
): ProviderFailure =>
  createEngineFailure({
    code: failure.code,
    message: failure.message,
    operation,
    format,
    detail: failure.detail,
  });

type WorkerResult =
  | { ok: true; client: PdfWorkerClient }
  | (ProviderFailure & { ok: false });

const getWorker = (
  operation: EngineOperation,
  format: string,
  defaultTimeoutMs?: number,
): WorkerResult => {
  if (testIdleClose) {
    clearTimeout(testIdleClose);
    testIdleClose = null;
  }
  if (worker) return { ok: true, client: worker };
  if (!createWorker) {
    return toFailureResult(
      contextualFailure(
        startupFailure ??
          createEngineFailure({
            code: "engine_unavailable",
            message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
            operation,
            format,
          }),
        operation,
        format,
      ),
    );
  }

  try {
    worker = createWorker(defaultTimeoutMs);
    return { ok: true, client: worker };
  } catch (error) {
    return toFailureResult(
      createEngineFailure({
        code: "worker_boot_failed",
        message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
        operation,
        format,
        detail: unknownDetail(error),
      }),
    );
  }
};

const recordLoadedVersion = async (client: PdfWorkerClient): Promise<void> => {
  if (hasReportedVersion) {
    scheduleTestIdleClose();
    return;
  }
  const version = engineVersionSchema.parse(await client.engineVersion());
  hasReportedVersion = true;
  console.info(`[pdf-core-wasm] worker loaded (version ${version})`);
  scheduleTestIdleClose();
};

const normalizeFailure = (
  error: unknown,
  context: {
    operation: EngineOperation;
    format: string;
    fallbackMessage: string;
  },
): ProviderFailure & { ok: false } => {
  scheduleTestIdleClose();
  return toFailureResult(normalizeEngineError(error, context));
};

const immediateDeadline = (
  operation: EngineOperation,
  format: string,
  timeoutMs: number | undefined,
  message: string,
): (ProviderFailure & { ok: false }) | null => {
  if (timeoutMs === undefined) return null;
  if (!Number.isFinite(timeoutMs)) {
    return toFailureResult(
      createEngineFailure({
        code: "invalid_input",
        message: "The PDF engine timeout must be a finite number.",
        operation,
        format,
      }),
    );
  }
  if (timeoutMs > 0) return null;
  return toFailureResult(
    createEngineFailure({
      code: "deadline_exceeded",
      message,
      operation,
      format,
    }),
  );
};

const toUint8 = (bytes: ProviderBinary): Uint8Array =>
  bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);

const toArrayBuffer = (bytes: Uint8Array): ArrayBuffer => {
  const buffer = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buffer).set(bytes);
  return buffer;
};

export const mergeAndWatermark = async (
  options: MergeAndWatermarkOptions,
): Promise<PdfResult> => {
  const operation: EngineOperation = options.watermarkPayloadJson
    ? "watermark"
    : "merge";
  const totalBytes =
    options.pdfs.reduce((sum, pdf) => sum + pdf.byteLength, 0) +
    (options.watermarkImageBytes?.byteLength ?? 0);
  if (totalBytes > PDF_MERGE_MAX_TOTAL_BYTES) {
    return toFailureResult(
      createEngineFailure({
        code: "resource_limit",
        message: `Merge input (${totalBytes} bytes) exceeds the ${PDF_MERGE_MAX_TOTAL_BYTES}-byte processing limit.`,
        operation,
        format: "pdf",
      }),
    );
  }
  const deadline = immediateDeadline(
    operation,
    "pdf",
    options.timeoutMs,
    "PDF merge deadline exceeded.",
  );
  if (deadline) return deadline;
  const clientResult = getWorker(operation, "pdf");
  if (!clientResult.ok) return clientResult;

  try {
    const parsed = binaryOutputSchema.safeParse(
      await clientResult.client.mergePdfs({
        pdfs: options.pdfs.map(toUint8),
        watermarkJson: options.watermarkPayloadJson ?? undefined,
        watermarkImage: options.watermarkImageBytes ?? undefined,
        timeoutMs: options.timeoutMs,
      }),
    );
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: "The PDF engine returned invalid output.",
          operation,
          format: "pdf",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return { ok: true, pdf: toArrayBuffer(parsed.data) };
  } catch (error) {
    return normalizeFailure(error, {
      operation,
      format: "pdf",
      fallbackMessage: "The PDF engine failed to merge this document.",
    });
  }
};

export const csvToPdf = async (
  csvBytes: ProviderBinary,
  timeoutMs: number = DOCUMENT_CONVERSION_TIMEOUT_MS,
): Promise<PdfResult> => {
  const source = toUint8(csvBytes);
  if (source.byteLength > DOCUMENT_CONVERSION_MAX_INPUT_BYTES) {
    return toFailureResult(
      createEngineFailure({
        code: "resource_limit",
        message: `CSV (${source.byteLength} bytes) exceeds the ${DOCUMENT_CONVERSION_MAX_INPUT_BYTES}-byte processing limit.`,
        operation: "csv",
        format: "csv",
      }),
    );
  }
  const deadline = immediateDeadline(
    "csv",
    "csv",
    timeoutMs,
    "CSV conversion deadline exceeded.",
  );
  if (deadline) return deadline;
  const clientResult = getWorker("csv", "csv");
  if (!clientResult.ok) return clientResult;

  try {
    const text = new TextDecoder("utf-8").decode(source);
    const value =
      text.trim().length === 0
        ? await clientResult.client.textToPdf({ text: " ", timeoutMs })
        : await clientResult.client.csvToPdf({
            csv: new TextEncoder().encode(text),
            timeoutMs,
          });
    const parsed = binaryOutputSchema.safeParse(value);
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: "The PDF engine returned invalid CSV output.",
          operation: "csv",
          format: "csv",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return { ok: true, pdf: toArrayBuffer(parsed.data) };
  } catch (error) {
    return normalizeFailure(error, {
      operation: "csv",
      format: "csv",
      fallbackMessage: "The PDF engine failed to convert this CSV.",
    });
  }
};

export const markdownToPdf = async (
  markdown: string,
  timeoutMs: number = DOCUMENT_CONVERSION_TIMEOUT_MS,
): Promise<PdfResult> => {
  if (markdown.length > DOCUMENT_CONVERSION_MAX_INPUT_BYTES) {
    return toFailureResult(
      createEngineFailure({
        code: "resource_limit",
        message: `Markdown (${markdown.length} characters) exceeds the processing limit.`,
        operation: "markdown",
        format: "md",
      }),
    );
  }
  const deadline = immediateDeadline(
    "markdown",
    "md",
    timeoutMs,
    "Markdown conversion deadline exceeded.",
  );
  if (deadline) return deadline;
  const clientResult = getWorker("markdown", "md");
  if (!clientResult.ok) return clientResult;

  try {
    const parsed = binaryOutputSchema.safeParse(
      await clientResult.client.markdownToPdf({ markdown, timeoutMs }),
    );
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: "The PDF engine returned invalid Markdown output.",
          operation: "markdown",
          format: "md",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return { ok: true, pdf: toArrayBuffer(parsed.data) };
  } catch (error) {
    return normalizeFailure(error, {
      operation: "markdown",
      format: "md",
      fallbackMessage: "The PDF engine failed to convert this Markdown file.",
    });
  }
};

export const redactPdfWithReport = async (
  pdf: ProviderBinary,
  areasJson: string,
  timeoutMs?: number,
): Promise<RedactionResult> => {
  const source = toUint8(pdf);
  if (source.byteLength > PDF_PROCESSING_MAX_INPUT_BYTES) {
    return toFailureResult(
      createEngineFailure({
        code: "resource_limit",
        message: `PDF (${source.byteLength} bytes) exceeds the ${PDF_PROCESSING_MAX_INPUT_BYTES}-byte processing limit.`,
        operation: "redaction",
        format: "pdf",
      }),
    );
  }
  const deadline = immediateDeadline(
    "redaction",
    "pdf",
    timeoutMs,
    "PDF redaction deadline exceeded.",
  );
  if (deadline) return deadline;
  const clientResult = getWorker("redaction", "pdf");
  if (!clientResult.ok) return clientResult;

  try {
    const parsed = redactionReportSchema.safeParse(
      await clientResult.client.redactPdfWithReport({
        pdf: source,
        areasJson,
        timeoutMs,
      }),
    );
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: "The PDF engine returned an invalid redaction report.",
          operation: "redaction",
          format: "pdf",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return {
      ok: true,
      pdf: toArrayBuffer(parsed.data.pdf),
      pageCount: parsed.data.pageCount,
      warnings: parsed.data.warnings,
    };
  } catch (error) {
    return normalizeFailure(error, {
      operation: "redaction",
      format: "pdf",
      fallbackMessage: "The PDF engine failed to redact this document.",
    });
  }
};

const elapsedMs = (startedAt: number): number =>
  Number((performance.now() - startedAt).toFixed(2));

export const probePdfEngine = async (
  timeoutMs: number = ENGINE_BOOT_PROBE_TIMEOUT_MS,
): Promise<ProbeResult> => {
  const startedAt = performance.now();
  const deadline = immediateDeadline(
    "probe",
    "pdf",
    timeoutMs,
    "PDF engine availability probe deadline exceeded.",
  );
  if (deadline) return { ...deadline, bootDurationMs: elapsedMs(startedAt) };
  const clientResult = getWorker("probe", "pdf", timeoutMs);
  if (!clientResult.ok) {
    return { ...clientResult, bootDurationMs: elapsedMs(startedAt) };
  }
  try {
    await recordLoadedVersion(clientResult.client);
    return { ok: true, bootDurationMs: elapsedMs(startedAt) };
  } catch (error) {
    return {
      ...normalizeFailure(error, {
        operation: "probe",
        format: "pdf",
        fallbackMessage: PDF_ENGINE_UNAVAILABLE_MESSAGE,
      }),
      bootDurationMs: elapsedMs(startedAt),
    };
  }
};

export const pageCount = async (
  pdf: ProviderBinary,
  timeoutMs?: number,
): Promise<PageCountResult> => {
  const deadline = immediateDeadline(
    "page_count",
    "pdf",
    timeoutMs,
    "PDF page-count deadline exceeded.",
  );
  if (deadline) return deadline;
  const clientResult = getWorker("page_count", "pdf");
  if (!clientResult.ok) return clientResult;

  try {
    const parsed = z
      .number()
      .int()
      .positive()
      .safeParse(
        await clientResult.client.pageCount({ pdf: toUint8(pdf), timeoutMs }),
      );
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: "The PDF engine returned an invalid page count.",
          operation: "page_count",
          format: "pdf",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return { ok: true, pageCount: parsed.data };
  } catch (error) {
    return normalizeFailure(error, {
      operation: "page_count",
      format: "pdf",
      fallbackMessage: "The PDF engine failed to count document pages.",
    });
  }
};

type Failure = ProviderFailure & { ok: false };

const OLDER_ENGINE_MESSAGE =
  "This PDF engine version does not offer this page operation.";

/** For an engine that has the operation but not yet its reasons, phrases or
 * picture check: the same failure as for one without the operation. */
const olderEngineError = (): Error =>
  Object.assign(new Error(OLDER_ENGINE_MESSAGE), {
    code: "unsupported_feature" as const,
  });

/** True for a page list whose first page lacks `field`. */
const firstPageLacks = (value: unknown, field: string): boolean => {
  const pages = isRecord(value) ? value.pages : undefined;
  const first: unknown = Array.isArray(pages) ? pages[0] : undefined;
  return isRecord(first) && !(field in first);
};

/** Runs one page text or page images worker call with the shared input
 * limits, deadline handling, output validation and failure normalization. */
const runPageOperation = async <Schema extends z.ZodType, Result>(
  operation: "page_text" | "page_images",
  method: "pageText" | "pageImages" | "pageImage" | "mapPageRegion",
  pdf: ProviderBinary | null,
  timeoutMs: number | undefined,
  messages: { deadline: string; invalid: string; failed: string },
  call: (client: PdfWorkerClient, source: Uint8Array | null) => Promise<unknown>,
  schema: Schema,
  wrap: (value: z.infer<Schema>) => Result,
): Promise<Result | Failure> => {
  const source = pdf === null ? null : toUint8(pdf);
  if (source && source.byteLength > PDF_PROCESSING_MAX_INPUT_BYTES) {
    return toFailureResult(
      createEngineFailure({
        code: "resource_limit",
        message: `PDF (${source.byteLength} bytes) exceeds the ${PDF_PROCESSING_MAX_INPUT_BYTES}-byte processing limit.`,
        operation,
        format: "pdf",
      }),
    );
  }
  const deadline = immediateDeadline(operation, "pdf", timeoutMs, messages.deadline);
  if (deadline) return deadline;
  const clientResult = getWorker(operation, "pdf");
  if (!clientResult.ok) return clientResult;
  // An engine release without this operation is not an outage.
  if (typeof clientResult.client[method] !== "function") {
    return toFailureResult(
      createEngineFailure({
        code: "unsupported_feature",
        message: OLDER_ENGINE_MESSAGE,
        operation,
        format: "pdf",
      }),
    );
  }

  try {
    const parsed = schema.safeParse(await call(clientResult.client, source));
    if (!parsed.success) {
      return toFailureResult(
        createEngineFailure({
          code: "invalid_output",
          message: messages.invalid,
          operation,
          format: "pdf",
          detail: z.prettifyError(parsed.error),
        }),
      );
    }
    await recordLoadedVersion(clientResult.client);
    return wrap(parsed.data);
  } catch (error) {
    return normalizeFailure(error, {
      operation,
      format: "pdf",
      fallbackMessage: messages.failed,
    });
  }
};

/** Splits the call budget from the engine options. */
const engineOptions = (
  options: { timeoutMs?: number } | undefined,
): { optionsJson: string; timeoutMs?: number } => {
  const { timeoutMs, ...rest } = options ?? {};
  return { optionsJson: JSON.stringify(rest), timeoutMs };
};

export const pageText = (
  pdf: ProviderBinary,
  options?: PageTextOptions,
): Promise<PageTextResult> => {
  const { optionsJson, timeoutMs } = engineOptions(options);
  return runPageOperation(
    "page_text",
    "pageText",
    pdf,
    timeoutMs,
    {
      deadline: "PDF page text deadline exceeded.",
      invalid: "The PDF engine returned invalid page text.",
      failed: "The PDF engine failed to read page text.",
    },
    async (client, source) => {
      let value: unknown;
      try {
        value = await client.pageText({
          pdf: source as Uint8Array,
          optionsJson,
          timeoutMs,
        });
      } catch (error) {
        // Only an engine without the option refuses its name.
        if (
          options?.phrases !== undefined &&
          error instanceof Error &&
          error.message.includes("unknown field `phrases`")
        ) {
          throw olderEngineError();
        }
        throw error;
      }
      if (firstPageLacks(value, "reason")) throw olderEngineError();
      return value;
    },
    pageTextSchema,
    (value) => ({ ok: true as const, ...value }),
  );
};

export const pageImages = (
  pdf: ProviderBinary,
  options?: PageImagesOptions,
): Promise<PageImagesResult> => {
  const { optionsJson, timeoutMs } = engineOptions(options);
  return runPageOperation(
    "page_images",
    "pageImages",
    pdf,
    timeoutMs,
    {
      deadline: "PDF page images deadline exceeded.",
      invalid: "The PDF engine returned an invalid image list.",
      failed: "The PDF engine failed to list page images.",
    },
    async (client, source) => {
      const value = await client.pageImages({
        pdf: source as Uint8Array,
        optionsJson,
        timeoutMs,
      });
      if (firstPageLacks(value, "reason")) throw olderEngineError();
      return value;
    },
    pageImagesSchema,
    (value) => ({ ok: true as const, ...value }),
  );
};

export const pageImage = (
  pdf: ProviderBinary,
  options: PageImageOptions,
): Promise<PageImageResult> => {
  const { optionsJson, timeoutMs } = engineOptions(options);
  return runPageOperation(
    "page_images",
    "pageImage",
    pdf,
    timeoutMs,
    {
      deadline: "PDF page image deadline exceeded.",
      invalid: "The PDF engine returned an invalid page image.",
      failed: "The PDF engine failed to read this page image.",
    },
    async (client, source) => {
      const value = await client.pageImage({
        pdf: source as Uint8Array,
        optionsJson,
        timeoutMs,
      });
      const image = isRecord(value) ? value.image : undefined;
      if (isRecord(image) && !("drawRefusal" in image)) {
        throw olderEngineError();
      }
      return value;
    },
    pageImageSchema,
    (value) => ({
      ok: true as const,
      ...value,
      bytes: value.bytes === null ? null : toArrayBuffer(value.bytes),
    }),
  );
};

export const mapPageRegion = (
  input: MapPageRegionInput,
): Promise<MapPageRegionResult> => {
  const { optionsJson, timeoutMs } = engineOptions(input);
  return runPageOperation(
    "page_images",
    "mapPageRegion",
    null,
    timeoutMs,
    {
      deadline: "PDF region mapping deadline exceeded.",
      invalid: "The PDF engine returned an invalid region.",
      failed: "The PDF engine failed to map this region.",
    },
    (client) => client.mapPageRegion({ optionsJson, timeoutMs }),
    mappedRegionSchema,
    (value) => ({ ok: true as const, ...value }),
  );
};
