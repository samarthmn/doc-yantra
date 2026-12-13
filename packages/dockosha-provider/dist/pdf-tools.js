"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.createPdfTools = void 0;
const zod_1 = require("zod");
const engine_errors_js_1 = require("./engine-errors.js");
const bytesSchema = zod_1.z.instanceof(Uint8Array);
const partsSchema = zod_1.z.array(bytesSchema);
const metadataSchema = zod_1.z.object({
    title: zod_1.z.string().nullable(),
    author: zod_1.z.string().nullable(),
    subject: zod_1.z.string().nullable(),
    keywords: zod_1.z.string().nullable(),
    creator: zod_1.z.string().nullable(),
    producer: zod_1.z.string().nullable(),
    hasXmp: zod_1.z.boolean(),
});
const toUint8 = (bytes) => bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
const toArrayBuffer = (bytes) => {
    const buffer = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(buffer).set(bytes);
    return buffer;
};
/** Splits the call budget from the engine options. */
const splitOptions = (options) => {
    const { timeoutMs, ...engineOptions } = options ?? {};
    return { optionsJson: JSON.stringify(engineOptions), timeoutMs };
};
const invalidOutput = (operation, error) => (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.createEngineFailure)({
    code: "invalid_output",
    message: "The PDF engine returned an invalid result.",
    operation,
    format: "pdf",
    detail: zod_1.z.prettifyError(error),
}));
const run = async (operation, fallbackMessage, call, schema, wrap) => {
    try {
        const parsed = schema.safeParse(await call());
        if (!parsed.success)
            return invalidOutput(operation, parsed.error);
        return wrap(parsed.data);
    }
    catch (error) {
        return (0, engine_errors_js_1.toFailureResult)((0, engine_errors_js_1.normalizeEngineError)(error, { operation, format: "pdf", fallbackMessage }));
    }
};
/** Creates the PDF tools over `engine`, usually `createPdfEngineWorker()`. */
const createPdfTools = (engine) => {
    const pdfTool = (method, operation, fallbackMessage) => (input, options) => run(operation, fallbackMessage, () => engine[method]({ pdf: toUint8(input), ...splitOptions(options) }), bytesSchema, (pdf) => ({ ok: true, pdf: toArrayBuffer(pdf) }));
    return {
        stampPageNumbers: pdfTool("stampPageNumbers", "watermark", "The PDF engine failed to stamp page numbers."),
        stampBates: pdfTool("stampBates", "watermark", "The PDF engine failed to stamp Bates numbers."),
        extractPages: pdfTool("extractPages", "merge", "The PDF engine failed to extract pages."),
        deletePages: pdfTool("deletePages", "merge", "The PDF engine failed to delete pages."),
        reorderPages: pdfTool("reorderPages", "merge", "The PDF engine failed to reorder pages."),
        rotatePages: pdfTool("rotatePages", "merge", "The PDF engine failed to rotate pages."),
        setMetadata: pdfTool("setMetadata", "merge", "The PDF engine failed to write metadata."),
        splitPdf: (input, options) => run("merge", "The PDF engine failed to split this document.", () => engine.splitPdf({ pdf: toUint8(input), ...splitOptions(options) }), partsSchema, (parts) => ({ ok: true, pdfs: parts.map(toArrayBuffer) })),
        getMetadata: (input, options) => run("merge", "The PDF engine failed to read metadata.", () => engine.getMetadata({ pdf: toUint8(input), ...splitOptions(options) }), metadataSchema, (metadata) => ({ ok: true, metadata })),
        imagesToPdf: (input, options) => run("conversion", "The PDF engine failed to turn these pictures into a PDF.", () => engine.imagesToPdf({
            images: input.map(toUint8),
            ...splitOptions(options),
        }), bytesSchema, (pdf) => ({ ok: true, pdf: toArrayBuffer(pdf) })),
    };
};
exports.createPdfTools = createPdfTools;
//# sourceMappingURL=pdf-tools.js.map