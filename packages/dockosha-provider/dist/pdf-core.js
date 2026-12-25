"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.mapPageRegion = exports.pageImage = exports.pageImages = exports.pageText = exports.pageCount = exports.probePdfEngine = exports.redactPdfWithReport = exports.markdownToPdf = exports.csvToPdf = exports.mergeAndWatermark = void 0;
const node_module_1 = require("node:module");
const node_perf_hooks_1 = require("node:perf_hooks");
const zod_1 = require("zod");
const constants_js_1 = require("./constants.js");
const engine_errors_js_1 = require("./engine-errors.js");
const provider_interface_js_1 = require("./provider-interface.js");
const isRecord = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const isPdfWorkerModule = (value) => isRecord(value) && typeof value.createPdfEngineWorker === "function";
const binaryOutputSchema = zod_1.z.instanceof(Uint8Array);
const engineVersionSchema = zod_1.z.string().min(1);
const redactionReportSchema = zod_1.z.object({
    pdf: zod_1.z.instanceof(Uint8Array),
    pageCount: zod_1.z.number().int().positive(),
    warnings: zod_1.z
        .array(zod_1.z.union([
        zod_1.z.string().max(512),
        zod_1.z.object({
            code: zod_1.z.string().trim().min(1).max(64),
            page: zod_1.z.number().int().nonnegative(),
            kind: zod_1.z.string().trim().min(1).max(64).optional(),
            message: zod_1.z.string().max(512).optional(),
        }),
    ]))
        .max(1_024),
});
const count = zod_1.z.number().int().nonnegative();
const finite = zod_1.z.number().finite();
const pageFailureSchema = zod_1.z
    .object({
    kind: zod_1.z.enum(["unsupported", "too_large", "unreadable"]),
    code: zod_1.z.enum(provider_interface_js_1.PROVIDER_ERROR_CODES),
    message: zod_1.z.string().max(1_024),
})
    .nullable();
const pageReadReasonSchema = zod_1.z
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
const pageGeometrySchema = zod_1.z.object({
    box: zod_1.z.object({
        left: finite,
        bottom: finite,
        width: finite.positive(),
        height: finite.positive(),
    }),
    rotation: zod_1.z.union([
        zod_1.z.literal(0),
        zod_1.z.literal(90),
        zod_1.z.literal(180),
        zod_1.z.literal(270),
    ]),
    displayedWidth: finite.positive(),
    displayedHeight: finite.positive(),
});
const percentSchema = zod_1.z.object({
    left: finite,
    top: finite,
    width: finite,
    height: finite,
});
const pointsSchema = zod_1.z.object({
    left: finite,
    bottom: finite,
    width: finite,
    height: finite,
});
const pixelsSchema = zod_1.z.object({
    x: count,
    y: count,
    width: count,
    height: count,
});
const pageTextSchema = zod_1.z.object({
    pageCount: zod_1.z.number().int().positive(),
    pages: zod_1.z
        .array(zod_1.z.object({
        pageIndex: count,
        page: pageGeometrySchema.nullable(),
        failure: pageFailureSchema,
        text: zod_1.z.string(),
        hasVisibleText: zod_1.z.boolean(),
        imageOnly: zod_1.z.boolean(),
        needsRecognition: zod_1.z.boolean(),
        reason: pageReadReasonSchema,
        hasCommentText: zod_1.z.boolean(),
        empty: zod_1.z.boolean(),
        visibleImages: count,
        leftOut: zod_1.z.object({
            invisible: count,
            clipped: count,
            covered: count,
            outsidePage: count,
            unmapped: count,
        }),
    }))
        .max(2_000),
    regions: zod_1.z
        .array(zod_1.z.object({
        index: count,
        pageIndex: count,
        failure: pageFailureSchema,
        text: zod_1.z.string(),
        glyphCount: count,
        hiddenGlyphCount: count,
    }))
        .max(800),
    phrases: zod_1.z
        .array(zod_1.z.object({
        index: count,
        pageIndex: count,
        reason: pageReadReasonSchema,
        places: zod_1.z
            .array(zod_1.z.object({
            lines: zod_1.z
                .array(zod_1.z.object({ area: percentSchema, redactArea: percentSchema }))
                .max(2_000),
        }))
            .max(2_000),
    }))
        .max(200),
});
const pageImageInfoSchema = zod_1.z.object({
    imageIndex: count,
    origin: zod_1.z.enum(["xobject", "inline"]),
    pixelWidth: count,
    pixelHeight: count,
    bitsPerComponent: count.nullable(),
    colorSpace: zod_1.z.enum(["gray", "rgb", "cmyk", "indexed", "mask", "other"]),
    // Names come from the file; the worker limits the size of the whole answer.
    filters: zod_1.z.array(zod_1.z.string()).max(32),
    hasMask: zod_1.z.boolean(),
    matrix: zod_1.z.tuple([finite, finite, finite, finite, finite, finite]),
    points: pointsSchema,
    percent: percentSchema,
    status: zod_1.z.enum(["ok", "unreadable", "too_large"]),
    reason: zod_1.z.string().max(64).nullable(),
    format: zod_1.z.enum(["jpeg", "png"]).nullable(),
    mimeType: zod_1.z.enum(["image/jpeg", "image/png"]).nullable(),
    byteLength: count.nullable(),
    drawRefusal: zod_1.z.enum(["damaged", "too_complex", "unsupported"]).nullable(),
});
const pageImagesSchema = zod_1.z.object({
    pageCount: zod_1.z.number().int().positive(),
    pages: zod_1.z
        .array(zod_1.z.object({
        pageIndex: count,
        page: pageGeometrySchema.nullable(),
        failure: pageFailureSchema,
        hasVisibleText: zod_1.z.boolean(),
        needsRecognition: zod_1.z.boolean(),
        reason: pageReadReasonSchema,
        hasCommentText: zod_1.z.boolean(),
        imageAvailable: zod_1.z.boolean(),
        empty: zod_1.z.boolean(),
        images: zod_1.z.array(pageImageInfoSchema).max(1_000),
        leftOutImages: count,
    }))
        .max(2_000),
});
const pageImageSchema = zod_1.z.object({
    pageIndex: count,
    page: pageGeometrySchema,
    image: pageImageInfoSchema,
    bytes: zod_1.z.instanceof(Uint8Array).nullable(),
});
const mappedRegionSchema = zod_1.z.object({
    percent: percentSchema,
    points: pointsSchema,
    pixels: pixelsSchema.nullable(),
});
const requireCjs = (0, node_module_1.createRequire)(__filename);
const PDF_ENGINE_UNAVAILABLE_MESSAGE = "The PDF engine is temporarily unavailable.";
let worker = null;
let createWorker = null;
let startupFailure = null;
let hasReportedVersion = false;
let testIdleClose = null;
const unknownDetail = (error) => error instanceof Error
    ? error.message
    : typeof error === "string" && error.length > 0
        ? error
        : undefined;
try {
    const loaded = requireCjs("@samarthmn/doc-yantra/worker");
    if (!isPdfWorkerModule(loaded)) {
        throw new Error("PDF worker entrypoint has an invalid export contract");
    }
    createWorker = (defaultTimeoutMs) => loaded.createPdfEngineWorker(defaultTimeoutMs === undefined ? {} : { defaultTimeoutMs });
}
catch (error) {
    startupFailure = (0, engine_errors_js_1.createEngineFailure)({
        code: "worker_boot_failed",
        message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
        operation: "probe",
        format: "pdf",
        detail: unknownDetail(error),
    });
}
const scheduleTestIdleClose = () => {
    if (process.env.NODE_TEST_CONTEXT === undefined || !worker)
        return;
    if (testIdleClose)
        clearTimeout(testIdleClose);
    testIdleClose = setTimeout(() => {
        const current = worker;
        worker = null;
        hasReportedVersion = false;
        testIdleClose = null;
        void current?.close();
    }, 100);
    testIdleClose.unref();
};
const contextualFailure = (failure, operation, format) => (0, engine_errors_js_1.createEngineFailure)({
    code: failure.code,
    message: failure.message,
    operation,
    format,
    detail: failure.detail,
});
const getWorker = (operation, format, defaultTimeoutMs) => {
    if (testIdleClose) {
        clearTimeout(testIdleClose);
        testIdleClose = null;
    }
    if (worker)
        return { ok: true, client: worker };
    if (!createWorker) {
        return (0, engine_errors_js_1.toFailureResult)(contextualFailure(startupFailure ??
            (0, engine_errors_js_1.createEngineFailure)({
                code: "engine_unavailable",
                message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
                operation,
                format,
            }), operation, format));
    }
    try {
        worker = createWorker(defaultTimeoutMs);
        return { ok: true, client: worker };
    }
    catch (error) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "worker_boot_failed",
            message: PDF_ENGINE_UNAVAILABLE_MESSAGE,
            operation,
            format,
            detail: unknownDetail(error),
        }));
    }
};
const recordLoadedVersion = async (client) => {
    if (hasReportedVersion) {
        scheduleTestIdleClose();
        return;
    }
    const version = engineVersionSchema.parse(await client.engineVersion());
    hasReportedVersion = true;
    console.info(`[pdf-core-wasm] worker loaded (version ${version})`);
    scheduleTestIdleClose();
};
const normalizeFailure = (error, context) => {
    scheduleTestIdleClose();
    return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.normalizeEngineError)(error, context));
};
const immediateDeadline = (operation, format, timeoutMs, message) => {
    if (timeoutMs === undefined)
        return null;
    if (!Number.isFinite(timeoutMs)) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "invalid_input",
            message: "The PDF engine timeout must be a finite number.",
            operation,
            format,
        }));
    }
    if (timeoutMs > 0)
        return null;
    return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
        code: "deadline_exceeded",
        message,
        operation,
        format,
    }));
};
const toUint8 = (bytes) => bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
const toArrayBuffer = (bytes) => {
    const buffer = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(buffer).set(bytes);
    return buffer;
};
const mergeAndWatermark = async (options) => {
    const operation = options.watermarkPayloadJson
        ? "watermark"
        : "merge";
    const totalBytes = options.pdfs.reduce((sum, pdf) => sum + pdf.byteLength, 0) +
        (options.watermarkImageBytes?.byteLength ?? 0);
    if (totalBytes > constants_js_1.PDF_MERGE_MAX_TOTAL_BYTES) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "resource_limit",
            message: `Merge input (${totalBytes} bytes) exceeds the ${constants_js_1.PDF_MERGE_MAX_TOTAL_BYTES}-byte processing limit.`,
            operation,
            format: "pdf",
        }));
    }
    const deadline = immediateDeadline(operation, "pdf", options.timeoutMs, "PDF merge deadline exceeded.");
    if (deadline)
        return deadline;
    const clientResult = getWorker(operation, "pdf");
    if (!clientResult.ok)
        return clientResult;
    try {
        const parsed = binaryOutputSchema.safeParse(await clientResult.client.mergePdfs({
            pdfs: options.pdfs.map(toUint8),
            watermarkJson: options.watermarkPayloadJson ?? undefined,
            watermarkImage: options.watermarkImageBytes ?? undefined,
            timeoutMs: options.timeoutMs,
        }));
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: "The PDF engine returned invalid output.",
                operation,
                format: "pdf",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return { ok: true, pdf: toArrayBuffer(parsed.data) };
    }
    catch (error) {
        return normalizeFailure(error, {
            operation,
            format: "pdf",
            fallbackMessage: "The PDF engine failed to merge this document.",
        });
    }
};
exports.mergeAndWatermark = mergeAndWatermark;
const csvToPdf = async (csvBytes, timeoutMs = constants_js_1.DOCUMENT_CONVERSION_TIMEOUT_MS) => {
    const source = toUint8(csvBytes);
    if (source.byteLength > constants_js_1.DOCUMENT_CONVERSION_MAX_INPUT_BYTES) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "resource_limit",
            message: `CSV (${source.byteLength} bytes) exceeds the ${constants_js_1.DOCUMENT_CONVERSION_MAX_INPUT_BYTES}-byte processing limit.`,
            operation: "csv",
            format: "csv",
        }));
    }
    const deadline = immediateDeadline("csv", "csv", timeoutMs, "CSV conversion deadline exceeded.");
    if (deadline)
        return deadline;
    const clientResult = getWorker("csv", "csv");
    if (!clientResult.ok)
        return clientResult;
    try {
        const text = new TextDecoder("utf-8").decode(source);
        const value = text.trim().length === 0
            ? await clientResult.client.textToPdf({ text: " ", timeoutMs })
            : await clientResult.client.csvToPdf({
                csv: new TextEncoder().encode(text),
                timeoutMs,
            });
        const parsed = binaryOutputSchema.safeParse(value);
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: "The PDF engine returned invalid CSV output.",
                operation: "csv",
                format: "csv",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return { ok: true, pdf: toArrayBuffer(parsed.data) };
    }
    catch (error) {
        return normalizeFailure(error, {
            operation: "csv",
            format: "csv",
            fallbackMessage: "The PDF engine failed to convert this CSV.",
        });
    }
};
exports.csvToPdf = csvToPdf;
const markdownToPdf = async (markdown, timeoutMs = constants_js_1.DOCUMENT_CONVERSION_TIMEOUT_MS) => {
    if (markdown.length > constants_js_1.DOCUMENT_CONVERSION_MAX_INPUT_BYTES) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "resource_limit",
            message: `Markdown (${markdown.length} characters) exceeds the processing limit.`,
            operation: "markdown",
            format: "md",
        }));
    }
    const deadline = immediateDeadline("markdown", "md", timeoutMs, "Markdown conversion deadline exceeded.");
    if (deadline)
        return deadline;
    const clientResult = getWorker("markdown", "md");
    if (!clientResult.ok)
        return clientResult;
    try {
        const parsed = binaryOutputSchema.safeParse(await clientResult.client.markdownToPdf({ markdown, timeoutMs }));
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: "The PDF engine returned invalid Markdown output.",
                operation: "markdown",
                format: "md",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return { ok: true, pdf: toArrayBuffer(parsed.data) };
    }
    catch (error) {
        return normalizeFailure(error, {
            operation: "markdown",
            format: "md",
            fallbackMessage: "The PDF engine failed to convert this Markdown file.",
        });
    }
};
exports.markdownToPdf = markdownToPdf;
const redactPdfWithReport = async (pdf, areasJson, timeoutMs) => {
    const source = toUint8(pdf);
    if (source.byteLength > constants_js_1.PDF_PROCESSING_MAX_INPUT_BYTES) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "resource_limit",
            message: `PDF (${source.byteLength} bytes) exceeds the ${constants_js_1.PDF_PROCESSING_MAX_INPUT_BYTES}-byte processing limit.`,
            operation: "redaction",
            format: "pdf",
        }));
    }
    const deadline = immediateDeadline("redaction", "pdf", timeoutMs, "PDF redaction deadline exceeded.");
    if (deadline)
        return deadline;
    const clientResult = getWorker("redaction", "pdf");
    if (!clientResult.ok)
        return clientResult;
    try {
        const parsed = redactionReportSchema.safeParse(await clientResult.client.redactPdfWithReport({
            pdf: source,
            areasJson,
            timeoutMs,
        }));
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: "The PDF engine returned an invalid redaction report.",
                operation: "redaction",
                format: "pdf",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return {
            ok: true,
            pdf: toArrayBuffer(parsed.data.pdf),
            pageCount: parsed.data.pageCount,
            warnings: parsed.data.warnings,
        };
    }
    catch (error) {
        return normalizeFailure(error, {
            operation: "redaction",
            format: "pdf",
            fallbackMessage: "The PDF engine failed to redact this document.",
        });
    }
};
exports.redactPdfWithReport = redactPdfWithReport;
const elapsedMs = (startedAt) => Number((node_perf_hooks_1.performance.now() - startedAt).toFixed(2));
const probePdfEngine = async (timeoutMs = constants_js_1.ENGINE_BOOT_PROBE_TIMEOUT_MS) => {
    const startedAt = node_perf_hooks_1.performance.now();
    const deadline = immediateDeadline("probe", "pdf", timeoutMs, "PDF engine availability probe deadline exceeded.");
    if (deadline)
        return { ...deadline, bootDurationMs: elapsedMs(startedAt) };
    const clientResult = getWorker("probe", "pdf", timeoutMs);
    if (!clientResult.ok) {
        return { ...clientResult, bootDurationMs: elapsedMs(startedAt) };
    }
    try {
        await recordLoadedVersion(clientResult.client);
        return { ok: true, bootDurationMs: elapsedMs(startedAt) };
    }
    catch (error) {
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
exports.probePdfEngine = probePdfEngine;
const pageCount = async (pdf, timeoutMs) => {
    const deadline = immediateDeadline("page_count", "pdf", timeoutMs, "PDF page-count deadline exceeded.");
    if (deadline)
        return deadline;
    const clientResult = getWorker("page_count", "pdf");
    if (!clientResult.ok)
        return clientResult;
    try {
        const parsed = zod_1.z
            .number()
            .int()
            .positive()
            .safeParse(await clientResult.client.pageCount({ pdf: toUint8(pdf), timeoutMs }));
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: "The PDF engine returned an invalid page count.",
                operation: "page_count",
                format: "pdf",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return { ok: true, pageCount: parsed.data };
    }
    catch (error) {
        return normalizeFailure(error, {
            operation: "page_count",
            format: "pdf",
            fallbackMessage: "The PDF engine failed to count document pages.",
        });
    }
};
exports.pageCount = pageCount;
const OLDER_ENGINE_MESSAGE = "This PDF engine version does not offer this page operation.";
/** For an engine that has the operation but not yet its reasons, phrases or
 * picture check: the same failure as for one without the operation. */
const olderEngineError = () => Object.assign(new Error(OLDER_ENGINE_MESSAGE), {
    code: "unsupported_feature",
});
/** True for a page list whose first page lacks `field`. */
const firstPageLacks = (value, field) => {
    const pages = isRecord(value) ? value.pages : undefined;
    const first = Array.isArray(pages) ? pages[0] : undefined;
    return isRecord(first) && !(field in first);
};
/** Runs one page text or page images worker call with the shared input
 * limits, deadline handling, output validation and failure normalization. */
const runPageOperation = async (operation, method, pdf, timeoutMs, messages, call, schema, wrap) => {
    const source = pdf === null ? null : toUint8(pdf);
    if (source && source.byteLength > constants_js_1.PDF_PROCESSING_MAX_INPUT_BYTES) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "resource_limit",
            message: `PDF (${source.byteLength} bytes) exceeds the ${constants_js_1.PDF_PROCESSING_MAX_INPUT_BYTES}-byte processing limit.`,
            operation,
            format: "pdf",
        }));
    }
    const deadline = immediateDeadline(operation, "pdf", timeoutMs, messages.deadline);
    if (deadline)
        return deadline;
    const clientResult = getWorker(operation, "pdf");
    if (!clientResult.ok)
        return clientResult;
    // An engine release without this operation is not an outage.
    if (typeof clientResult.client[method] !== "function") {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
            code: "unsupported_feature",
            message: OLDER_ENGINE_MESSAGE,
            operation,
            format: "pdf",
        }));
    }
    try {
        const parsed = schema.safeParse(await call(clientResult.client, source));
        if (!parsed.success) {
            return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
                code: "invalid_output",
                message: messages.invalid,
                operation,
                format: "pdf",
                detail: zod_1.z.prettifyError(parsed.error),
            }));
        }
        await recordLoadedVersion(clientResult.client);
        return wrap(parsed.data);
    }
    catch (error) {
        return normalizeFailure(error, {
            operation,
            format: "pdf",
            fallbackMessage: messages.failed,
        });
    }
};
/** Splits the call budget from the engine options. */
const engineOptions = (options) => {
    const { timeoutMs, ...rest } = options ?? {};
    return { optionsJson: JSON.stringify(rest), timeoutMs };
};
const pageText = (pdf, options) => {
    const { optionsJson, timeoutMs } = engineOptions(options);
    return runPageOperation("page_text", "pageText", pdf, timeoutMs, {
        deadline: "PDF page text deadline exceeded.",
        invalid: "The PDF engine returned invalid page text.",
        failed: "The PDF engine failed to read page text.",
    }, async (client, source) => {
        let value;
        try {
            value = await client.pageText({
                pdf: source,
                optionsJson,
                timeoutMs,
            });
        }
        catch (error) {
            // Only an engine without the option refuses its name.
            if (options?.phrases !== undefined &&
                error instanceof Error &&
                error.message.includes("unknown field `phrases`")) {
                throw olderEngineError();
            }
            throw error;
        }
        if (firstPageLacks(value, "reason"))
            throw olderEngineError();
        return value;
    }, pageTextSchema, (value) => ({ ok: true, ...value }));
};
exports.pageText = pageText;
const pageImages = (pdf, options) => {
    const { optionsJson, timeoutMs } = engineOptions(options);
    return runPageOperation("page_images", "pageImages", pdf, timeoutMs, {
        deadline: "PDF page images deadline exceeded.",
        invalid: "The PDF engine returned an invalid image list.",
        failed: "The PDF engine failed to list page images.",
    }, async (client, source) => {
        const value = await client.pageImages({
            pdf: source,
            optionsJson,
            timeoutMs,
        });
        if (firstPageLacks(value, "reason"))
            throw olderEngineError();
        return value;
    }, pageImagesSchema, (value) => ({ ok: true, ...value }));
};
exports.pageImages = pageImages;
const pageImage = (pdf, options) => {
    const { optionsJson, timeoutMs } = engineOptions(options);
    return runPageOperation("page_images", "pageImage", pdf, timeoutMs, {
        deadline: "PDF page image deadline exceeded.",
        invalid: "The PDF engine returned an invalid page image.",
        failed: "The PDF engine failed to read this page image.",
    }, async (client, source) => {
        const value = await client.pageImage({
            pdf: source,
            optionsJson,
            timeoutMs,
        });
        const image = isRecord(value) ? value.image : undefined;
        if (isRecord(image) && !("drawRefusal" in image)) {
            throw olderEngineError();
        }
        return value;
    }, pageImageSchema, (value) => ({
        ok: true,
        ...value,
        bytes: value.bytes === null ? null : toArrayBuffer(value.bytes),
    }));
};
exports.pageImage = pageImage;
const mapPageRegion = (input) => {
    const { optionsJson, timeoutMs } = engineOptions(input);
    return runPageOperation("page_images", "mapPageRegion", null, timeoutMs, {
        deadline: "PDF region mapping deadline exceeded.",
        invalid: "The PDF engine returned an invalid region.",
        failed: "The PDF engine failed to map this region.",
    }, (client) => client.mapPageRegion({ optionsJson, timeoutMs }), mappedRegionSchema, (value) => ({ ok: true, ...value }));
};
exports.mapPageRegion = mapPageRegion;
//# sourceMappingURL=pdf-core.js.map