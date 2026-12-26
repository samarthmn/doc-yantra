'use strict';

function createOperations(engine) {
  const registeredFonts = new Set();
  return {
    mergePdfs: ({ pdfs, watermarkJson, watermarkImage }) =>
      engine.merge_pdfs(pdfs, watermarkJson, watermarkImage),
    applyWatermark: ({ pdf, watermarkJson, watermarkImage }) =>
      engine.apply_watermark(pdf, watermarkJson, watermarkImage),
    csvToPdf: ({ csv }) => engine.csv_to_pdf(csv),
    markdownToPdf: ({ markdown }) => engine.markdown_to_pdf(markdown),
    textToPdf: ({ text }) => engine.text_to_pdf(text),
    redactPdf: ({ pdf, areasJson }) => engine.redact_pdf(pdf, areasJson),
    redactPdfWithReport: ({ pdf, areasJson }) => engine.redact_pdf_with_report(pdf, areasJson),
    pageCount: ({ pdf }) => engine.page_count(pdf),
    stampPageNumbers: ({ pdf, optionsJson }) => engine.stamp_page_numbers(pdf, optionsJson),
    stampBates: ({ pdf, optionsJson }) => engine.stamp_bates(pdf, optionsJson),
    extractPages: ({ pdf, optionsJson }) => engine.extract_pages(pdf, optionsJson),
    deletePages: ({ pdf, optionsJson }) => engine.delete_pages(pdf, optionsJson),
    reorderPages: ({ pdf, optionsJson }) => engine.reorder_pages(pdf, optionsJson),
    rotatePages: ({ pdf, optionsJson }) => engine.rotate_pages(pdf, optionsJson),
    splitPdf: ({ pdf, optionsJson }) => engine.split_pdf(pdf, optionsJson),
    getMetadata: ({ pdf, optionsJson }) => engine.get_metadata(pdf, optionsJson),
    setMetadata: ({ pdf, optionsJson }) => engine.set_metadata(pdf, optionsJson),
    imagesToPdf: ({ images, optionsJson }) => engine.images_to_pdf(images, optionsJson),
    validatePdf: ({ pdf }) => engine.validate_pdf(pdf),
    pageText: ({ pdf, optionsJson }) => engine.page_text(pdf, optionsJson),
    pageImages: ({ pdf, optionsJson }) => engine.page_images(pdf, optionsJson),
    pageImage: ({ pdf, optionsJson }) => engine.page_image(pdf, optionsJson),
    mapPageRegion: ({ optionsJson }) => engine.map_page_region(optionsJson),
    registerFont: ({ bytes, key }) => {
      if (registeredFonts.has(key)) return null;
      engine.register_font(bytes);
      registeredFonts.add(key);
      return null;
    },
  };
}

module.exports = { createOperations };
