//! Zone 1 page images: the images embedded in each page, where they sit, and
//! their bytes, for recognition outside the engine.
//!
//! The engine has no rasterizer. A page is described by the images its content
//! draws (image XObjects, including those inside Form XObjects, and inline
//! images), each with its pixel size, its placement (the CTM-derived rectangle
//! in PDF points and in percent of the displayed page), and its bytes on
//! request: JPEG (`DCTDecode`) data is passed through unchanged; Flate, ASCII
//! hex, ASCII 85, run-length or unfiltered samples in gray, RGB, CMYK,
//! ICC-based (by component count), calibrated gray or RGB and indexed colour
//! spaces, and 1-bit image masks, at 1, 2, 4, 8 or 16 bits per component, are
//! returned as PNG. CMYK becomes RGB by the plain formula, without colour
//! management, and masks and soft masks are not applied.
//!
//! JBIG2, JPEG 2000 (`JPXDecode`), CCITT fax, LZW and Crypt-filtered images,
//! Lab, Separation, DeviceN and Pattern colour spaces, JPEG data with a
//! non-default `/Decode`, and data that does not decode report `unreadable`.
//! An image over the pixel or byte limit reports `too_large`. Neither carries
//! bytes.
//!
//! Each page also says whether it needs recognition: it has no visible text but
//! draws something (images, vector drawings such as outlined text, annotation
//! appearances), its visible images cover at least a quarter of the page (a
//! scanned body with a native text header), or it could not be read. `image_available` is false when no image
//! on such a page can be returned, so the page never looks blank or finished.

use std::io::Read;

use lopdf::{Dictionary, Document, Object, Stream};

use crate::error::{PdfCoreError, Result};
use crate::page_reason::PageReadReason;
use crate::page_text::{
    ImageKind, LoadedPdf, MAX_PAGES_PER_CALL, PageFailure, PageGeometry, ScannedImage,
    image_has_transparency,
};
use crate::redact_pure::Matrix;
use crate::redact_types::{BoxPts, PageRotation};

/// Default most pixels (width × height) one image may have.
pub const DEFAULT_MAX_PIXELS: u64 = 50_000_000;
/// Highest pixel limit a caller may set.
pub const MAX_PIXELS_CEILING: u64 = 100_000_000;
/// Default most bytes one returned image may have.
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Highest byte limit a caller may set.
pub const MAX_IMAGE_BYTES_CEILING: usize = 64 * 1024 * 1024;
/// Most images one manifest lists (keeps a full manifest inside the worker's
/// 100,000 property/item output bound).
pub const MAX_IMAGES_PER_CALL: usize = 1_000;
/// Largest indexed colour lookup table read (256 entries of 4 components).
const MAX_LOOKUP_BYTES: usize = 1024;

/// Pixel and byte limits for one image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    /// Most pixels (width × height).
    pub max_pixels: u64,
    /// Most bytes of the returned image (and of its decoded samples).
    pub max_image_bytes: usize,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_pixels: DEFAULT_MAX_PIXELS,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
        }
    }
}

impl ImageLimits {
    /// Refuses limits of zero or above the ceilings.
    pub fn validated(self) -> Result<Self> {
        if self.max_pixels == 0 || self.max_pixels > MAX_PIXELS_CEILING {
            return Err(PdfCoreError::InvalidInput(format!(
                "maxPixels must be between 1 and {MAX_PIXELS_CEILING}"
            )));
        }
        if self.max_image_bytes == 0 || self.max_image_bytes > MAX_IMAGE_BYTES_CEILING {
            return Err(PdfCoreError::InvalidInput(format!(
                "maxImageBytes must be between 1 and {MAX_IMAGE_BYTES_CEILING}"
            )));
        }
        Ok(self)
    }
}

/// Which pages to describe, and the image limits.
#[derive(Debug, Clone, Default)]
pub struct PageImagesOptions {
    /// Zero-based page indexes, in output order. `None` describes every page.
    pub pages: Option<Vec<u32>>,
    /// Pixel and byte limits.
    pub limits: ImageLimits,
}

/// Whether an image can be returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageStatus {
    /// The image can be returned.
    Ok,
    /// The image's format, colour space or data cannot be decoded.
    Unreadable,
    /// The image is over the pixel or byte limit.
    TooLarge,
}

impl ImageStatus {
    /// Stable snake_case status for API consumers.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unreadable => "unreadable",
            Self::TooLarge => "too_large",
        }
    }
}

/// The format of returned image bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// JPEG data passed through from the PDF.
    Jpeg,
    /// PNG encoded by the engine.
    Png,
}

impl ImageFormat {
    /// Stable lowercase name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }

    /// The MIME type.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

/// How the page draws an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOrigin {
    /// An image XObject (`Do`), possibly inside a Form XObject.
    XObject,
    /// An inline image (`BI … ID … EI`).
    Inline,
}

impl ImageOrigin {
    /// Stable lowercase name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::XObject => "xobject",
            Self::Inline => "inline",
        }
    }
}

/// A region in percent of the page as displayed (after rotation), with a
/// top-left origin: the redaction route's coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PercentRegion {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// A rectangle in unrotated PDF user space (points, bottom-left origin), in
/// the same coordinates as the page box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointRect {
    pub left: f64,
    pub bottom: f64,
    pub width: f64,
    pub height: f64,
}

/// A rectangle in image pixels; `(0, 0)` is the top-left of the image as
/// stored (its first sample row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// An image's placement: the matrix mapping its unit square to user space,
/// and its pixel size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImagePlacement {
    /// `[a, b, c, d, e, f]`.
    pub matrix: [f64; 6],
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// One embedded image on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageImageInfo {
    /// Position among the page's visible images, in drawing order.
    pub image_index: u32,
    pub origin: ImageOrigin,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub bits_per_component: Option<u8>,
    /// `gray`, `rgb`, `cmyk`, `indexed`, `mask`, or `other`.
    pub color_space: &'static str,
    /// Filter names as stored.
    pub filters: Vec<String>,
    /// The image has a mask or soft mask, which is not applied.
    pub has_mask: bool,
    /// Image space to user space, `[a, b, c, d, e, f]`.
    pub matrix: [f64; 6],
    /// Bounding box of the placed image in PDF points.
    pub points: PointRect,
    /// The same box in percent of the displayed page.
    pub percent: PercentRegion,
    pub status: ImageStatus,
    /// Machine slug explaining a non-`ok` status.
    pub reason: Option<&'static str>,
    /// Format of the returned bytes when the status is `ok`.
    pub format: Option<ImageFormat>,
    /// Byte length when known without encoding (JPEG), or of returned bytes.
    pub byte_length: Option<u64>,
    /// Why a viewer cannot draw this picture completely (damaged, too complex
    /// or unsupported); `None` when it can.
    pub draw_refusal: Option<PageReadReason>,
}

impl PageImageInfo {
    /// The placement for [`map_region`].
    pub fn placement(&self) -> ImagePlacement {
        ImagePlacement {
            matrix: self.matrix,
            pixel_width: self.pixel_width,
            pixel_height: self.pixel_height,
        }
    }
}

/// The images of one page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageImages {
    pub page_index: u32,
    /// Page box and rotation; `None` only when they cannot be read.
    pub geometry: Option<PageGeometry>,
    /// Set when the page could not be read.
    pub failure: Option<PageFailure>,
    pub has_visible_text: bool,
    /// No visible text but something is drawn, images cover at least a
    /// quarter of the page, or the page could not be read.
    pub needs_recognition: bool,
    /// Why the page needs recognition; set exactly when it does, and always
    /// the same as in page text.
    pub reason: Option<PageReadReason>,
    /// A comment or form field a reader can see has text of its own.
    pub has_comment_text: bool,
    /// At least one image has status `ok`.
    pub image_available: bool,
    /// Nothing visible is drawn on the page.
    pub empty: bool,
    pub images: Vec<PageImageInfo>,
    /// Images drawn hidden, transparent, clipped away or off the page.
    pub left_out_images: u64,
}

/// The result of [`page_images`].
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentImages {
    pub page_count: u32,
    pub pages: Vec<PageImages>,
}

/// One image with its bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedImage {
    pub page_index: u32,
    pub geometry: PageGeometry,
    pub image: PageImageInfo,
    /// JPEG or PNG bytes; `None` unless the status is `ok`.
    pub bytes: Option<Vec<u8>>,
}

/// Describes the images of the requested pages, without image bytes.
pub fn page_images(pdf: &[u8], options: &PageImagesOptions) -> Result<DocumentImages> {
    let limits = options.limits.validated()?;
    let loaded = LoadedPdf::load(pdf)?;
    let pages = loaded.select_pages(options.pages.as_deref())?;
    debug_assert!(pages.len() <= MAX_PAGES_PER_CALL);
    let mut out = Vec::with_capacity(pages.len());
    let mut listed = 0usize;
    for page_index in pages {
        let scan = match loaded.scan_page(page_index) {
            Ok(scan) => scan,
            Err(error) => {
                out.push(PageImages {
                    page_index,
                    geometry: loaded.geometry(page_index).ok(),
                    failure: Some(PageFailure::from_error(&error)),
                    has_visible_text: false,
                    needs_recognition: true,
                    reason: Some(PageReadReason::from_error(&error)),
                    has_comment_text: false,
                    image_available: false,
                    empty: false,
                    images: Vec::new(),
                    left_out_images: 0,
                });
                continue;
            }
        };
        listed += scan.images.len();
        if listed > MAX_IMAGES_PER_CALL {
            return Err(PdfCoreError::ResourceLimit(format!(
                "more than {MAX_IMAGES_PER_CALL} images in the requested pages; request fewer pages"
            )));
        }
        let summary = scan.summary();
        let images: Vec<PageImageInfo> = scan
            .images
            .iter()
            .enumerate()
            .map(|(index, image)| {
                describe(
                    &loaded.document,
                    &scan.geometry,
                    index,
                    image,
                    limits,
                    false,
                )
                .0
            })
            .collect();
        let image_available = images.iter().any(|image| image.status == ImageStatus::Ok);
        out.push(PageImages {
            page_index,
            geometry: Some(scan.geometry),
            failure: summary.failure,
            has_visible_text: summary.has_visible_text,
            needs_recognition: summary.needs_recognition,
            reason: summary.reason,
            has_comment_text: summary.has_comment_text,
            image_available,
            empty: summary.empty,
            images,
            left_out_images: scan.left_out_images,
        });
    }
    Ok(DocumentImages {
        page_count: loaded.page_count(),
        pages: out,
    })
}

/// Returns one image of one page with its bytes, when its status is `ok`.
pub fn page_image(
    pdf: &[u8],
    page_index: u32,
    image_index: u32,
    limits: ImageLimits,
) -> Result<ExtractedImage> {
    let limits = limits.validated()?;
    let loaded = LoadedPdf::load(pdf)?;
    loaded.select_pages(Some(&[page_index]))?;
    let scan = loaded.scan_page(page_index)?;
    let image = scan.images.get(image_index as usize).ok_or_else(|| {
        PdfCoreError::InvalidInput(format!(
            "image index {image_index} is out of range (page {page_index} has {} images)",
            scan.images.len()
        ))
    })?;
    let (info, bytes) = describe(
        &loaded.document,
        &scan.geometry,
        image_index as usize,
        image,
        limits,
        true,
    );
    Ok(ExtractedImage {
        page_index,
        geometry: scan.geometry,
        image: info,
        bytes,
    })
}

// ---------------------------------------------------------------------------
// Region mapping
// ---------------------------------------------------------------------------

/// A region to map, in one of the three coordinate systems.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RegionInput {
    Percent(PercentRegion),
    Points(PointRect),
    Pixels(PixelRect),
}

/// One region in every coordinate system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MappedRegion {
    pub percent: PercentRegion,
    pub points: PointRect,
    /// The region's pixels in the image, clamped to it; `None` without an
    /// image, when the region misses the image, and when the region has no
    /// width or no height.
    pub pixels: Option<PixelRect>,
}

/// Maps a region between displayed-page percent, PDF points and image pixels
/// for pages rotated 0, 90, 180 or 270 degrees. Rotated or skewed images map
/// to the bounding box of the region.
pub fn map_region(
    geometry: &PageGeometry,
    image: Option<&ImagePlacement>,
    input: RegionInput,
) -> Result<MappedRegion> {
    validate_geometry(geometry)?;
    // Decided on the region as it was given: rounding, or a turned image, can
    // give a line a width.
    let empty = match input {
        RegionInput::Percent(region) => region.width <= 0.0 || region.height <= 0.0,
        RegionInput::Points(rect) => rect.width <= 0.0 || rect.height <= 0.0,
        RegionInput::Pixels(rect) => rect.width == 0 || rect.height == 0,
    };
    let points = match input {
        RegionInput::Percent(region) => percent_to_points(geometry, region)?,
        RegionInput::Points(rect) => {
            validate_rect([rect.left, rect.bottom, rect.width, rect.height], "points")?;
            rect
        }
        RegionInput::Pixels(rect) => {
            let image = image.ok_or_else(|| {
                PdfCoreError::InvalidInput("a pixel region needs an image".to_string())
            })?;
            pixels_to_points(image, rect)?
        }
    };
    let percent = points_to_percent(geometry, points)?;
    let pixels = image
        .map(|image| points_to_pixels(image, points))
        .transpose()?
        .flatten()
        .filter(|_| !empty);
    Ok(MappedRegion {
        percent,
        points,
        pixels,
    })
}

fn validate_geometry(geometry: &PageGeometry) -> Result<()> {
    let values = [
        geometry.box_left,
        geometry.box_bottom,
        geometry.width,
        geometry.height,
    ];
    if values.iter().any(|value| !value.is_finite())
        || geometry.width <= 0.0
        || geometry.height <= 0.0
    {
        return Err(PdfCoreError::InvalidInput(
            "page box must be finite with a positive size".to_string(),
        ));
    }
    Ok(())
}

fn validate_rect(values: [f64; 4], label: &str) -> Result<()> {
    if values.iter().any(|value| !value.is_finite()) || values[2] < 0.0 || values[3] < 0.0 {
        return Err(PdfCoreError::InvalidInput(format!(
            "{label} region must be finite with a non-negative size"
        )));
    }
    Ok(())
}

/// A user-space point in displayed coordinates (bottom-left origin).
fn to_displayed(geometry: &PageGeometry, x: f64, y: f64) -> (f64, f64) {
    let (displayed_width, displayed_height) = geometry.displayed_size();
    let xu = x - geometry.box_left;
    let yu = y - geometry.box_bottom;
    match geometry.rotation {
        PageRotation::None => (xu, yu),
        PageRotation::Degrees90 => (yu, displayed_height - xu),
        PageRotation::Degrees180 => (displayed_width - xu, displayed_height - yu),
        PageRotation::Degrees270 => (displayed_width - yu, xu),
    }
}

/// A displayed point (bottom-left origin) in user space.
fn from_displayed(geometry: &PageGeometry, xd: f64, yd: f64) -> (f64, f64) {
    let (displayed_width, displayed_height) = geometry.displayed_size();
    let (xu, yu) = match geometry.rotation {
        PageRotation::None => (xd, yd),
        PageRotation::Degrees90 => (displayed_height - yd, xd),
        PageRotation::Degrees180 => (displayed_width - xd, displayed_height - yd),
        PageRotation::Degrees270 => (yd, displayed_width - xd),
    };
    (xu + geometry.box_left, yu + geometry.box_bottom)
}

fn bounding(points: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let left = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let right = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let bottom = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let top = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    (left, right, bottom, top)
}

/// Displayed-page percent to PDF points.
pub fn percent_to_points(geometry: &PageGeometry, region: PercentRegion) -> Result<PointRect> {
    validate_rect(
        [region.left, region.top, region.width, region.height],
        "percent",
    )?;
    let (displayed_width, displayed_height) = geometry.displayed_size();
    let x0 = region.left / 100.0 * displayed_width;
    let x1 = (region.left + region.width) / 100.0 * displayed_width;
    let y0 = displayed_height - region.top / 100.0 * displayed_height;
    let y1 = displayed_height - (region.top + region.height) / 100.0 * displayed_height;
    let corners = [
        from_displayed(geometry, x0, y0),
        from_displayed(geometry, x1, y1),
    ];
    let (left, right, bottom, top) = bounding(&corners);
    finite_rect(left, bottom, right - left, top - bottom)
}

/// PDF points to displayed-page percent.
pub fn points_to_percent(geometry: &PageGeometry, rect: PointRect) -> Result<PercentRegion> {
    let (displayed_width, displayed_height) = geometry.displayed_size();
    let corners = [
        to_displayed(geometry, rect.left, rect.bottom),
        to_displayed(geometry, rect.left + rect.width, rect.bottom + rect.height),
    ];
    let (left, right, bottom, top) = bounding(&corners);
    let region = PercentRegion {
        left: left / displayed_width * 100.0,
        top: (displayed_height - top) / displayed_height * 100.0,
        width: (right - left) / displayed_width * 100.0,
        height: (top - bottom) / displayed_height * 100.0,
    };
    if [region.left, region.top, region.width, region.height]
        .iter()
        .any(|value| !value.is_finite())
    {
        return Err(PdfCoreError::InvalidInput(
            "region is outside supported precision".to_string(),
        ));
    }
    Ok(region)
}

fn finite_rect(left: f64, bottom: f64, width: f64, height: f64) -> Result<PointRect> {
    if [left, bottom, width, height]
        .iter()
        .any(|value| !value.is_finite())
    {
        return Err(PdfCoreError::InvalidInput(
            "region is outside supported precision".to_string(),
        ));
    }
    Ok(PointRect {
        left,
        bottom,
        width,
        height,
    })
}

fn placement_matrix(image: &ImagePlacement) -> Result<(Matrix, Matrix)> {
    let [a, b, c, d, e, f] = image.matrix;
    let matrix = Matrix { a, b, c, d, e, f };
    let determinant = a * d - b * c;
    if !matrix.is_finite() || !determinant.is_finite() || determinant.abs() < 1e-12 {
        return Err(PdfCoreError::InvalidInput(
            "image matrix must be finite and invertible".to_string(),
        ));
    }
    if image.pixel_width == 0 || image.pixel_height == 0 {
        return Err(PdfCoreError::InvalidInput(
            "image pixel size must be positive".to_string(),
        ));
    }
    let inverse = Matrix {
        a: d / determinant,
        b: -b / determinant,
        c: -c / determinant,
        d: a / determinant,
        e: (c * f - d * e) / determinant,
        f: (b * e - a * f) / determinant,
    };
    Ok((matrix, inverse))
}

/// A pixel edge this close to a whole pixel is that pixel's edge: the
/// floating-point error of mapping through points, percent and rotation, which
/// must not widen a region by a pixel or shift it.
const PIXEL_EDGE_EPSILON: f64 = 1e-6;

/// The first pixel a region starting at `value` touches.
fn start_edge(value: f64) -> f64 {
    let whole = value.round();
    if (value - whole).abs() <= PIXEL_EDGE_EPSILON {
        whole
    } else {
        value.floor()
    }
}

/// The pixel edge after the last pixel a region ending at `value` touches.
fn end_edge(value: f64) -> f64 {
    let whole = value.round();
    if (value - whole).abs() <= PIXEL_EDGE_EPSILON {
        whole
    } else {
        value.ceil()
    }
}

/// PDF points to the image pixels they cover, clamped to the image. Each
/// rectangle edge is mapped on its own (start edges down, end edges up, both
/// snapped to a whole pixel within floating-point error), so a pixel region
/// maps back to the same pixels on every page rotation. A rectangle without a
/// width or a height covers no pixels.
pub fn points_to_pixels(image: &ImagePlacement, rect: PointRect) -> Result<Option<PixelRect>> {
    let (_, inverse) = placement_matrix(image)?;
    let width = f64::from(image.pixel_width);
    let height = f64::from(image.pixel_height);
    let corners: Vec<(f64, f64)> = [
        (rect.left, rect.bottom),
        (rect.left + rect.width, rect.bottom),
        (rect.left, rect.bottom + rect.height),
        (rect.left + rect.width, rect.bottom + rect.height),
    ]
    .iter()
    .map(|(x, y)| {
        let (u, v) = inverse.point(*x, *y);
        (u * width, (1.0 - v) * height)
    })
    .collect();
    let (left, right, top, bottom) = bounding(&corners);
    if ![left, right, top, bottom]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(PdfCoreError::InvalidInput(
            "region is outside supported precision".to_string(),
        ));
    }
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Ok(None);
    }
    let x0 = start_edge(left.clamp(0.0, width));
    let x1 = end_edge(right.clamp(0.0, width));
    let y0 = start_edge(top.clamp(0.0, height));
    let y1 = end_edge(bottom.clamp(0.0, height));
    if x1 <= x0 || y1 <= y0 {
        return Ok(None);
    }
    Ok(Some(PixelRect {
        x: x0 as u32,
        y: y0 as u32,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
    }))
}

/// Image pixels to the PDF points they cover.
pub fn pixels_to_points(image: &ImagePlacement, rect: PixelRect) -> Result<PointRect> {
    let (matrix, _) = placement_matrix(image)?;
    let width = f64::from(image.pixel_width);
    let height = f64::from(image.pixel_height);
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    let x1 = x0 + f64::from(rect.width);
    let y1 = y0 + f64::from(rect.height);
    let corners: Vec<(f64, f64)> = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)]
        .iter()
        .map(|(x, y)| matrix.point(x / width, 1.0 - y / height))
        .collect();
    let (left, right, bottom, top) = bounding(&corners);
    finite_rect(left, bottom, right - left, top - bottom)
}

fn box_rect(bounds: BoxPts) -> PointRect {
    PointRect {
        left: f64::from(bounds.left),
        bottom: f64::from(bounds.bottom),
        width: f64::from(bounds.right - bounds.left),
        height: f64::from(bounds.top - bounds.bottom),
    }
}

// ---------------------------------------------------------------------------
// Image decoding
// ---------------------------------------------------------------------------

/// Why an image cannot be returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Unreadable(&'static str),
    TooLarge(&'static str),
}

#[derive(Debug, Clone)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    Indexed {
        base: Box<Space>,
        hival: usize,
        lookup: Vec<u8>,
    },
    Mask,
}

impl Space {
    fn components(&self) -> usize {
        match self {
            Self::Gray | Self::Mask | Self::Indexed { .. } => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }

    fn output_channels(&self) -> usize {
        match self {
            Self::Gray | Self::Mask => 1,
            Self::Rgb | Self::Cmyk => 3,
            Self::Indexed { base, .. } => base.output_channels(),
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Gray => "gray",
            Self::Rgb => "rgb",
            Self::Cmyk => "cmyk",
            Self::Indexed { .. } => "indexed",
            Self::Mask => "mask",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    Flate,
    AsciiHex,
    Ascii85,
    RunLength,
    Dct,
    Unsupported(&'static str),
}

fn filter_kind(name: &[u8]) -> Filter {
    match name {
        b"FlateDecode" | b"Fl" => Filter::Flate,
        b"ASCIIHexDecode" | b"AHx" => Filter::AsciiHex,
        b"ASCII85Decode" | b"A85" => Filter::Ascii85,
        b"RunLengthDecode" | b"RL" => Filter::RunLength,
        b"DCTDecode" | b"DCT" => Filter::Dct,
        b"JBIG2Decode" => Filter::Unsupported("jbig2"),
        b"JPXDecode" => Filter::Unsupported("jpx"),
        b"CCITTFaxDecode" | b"CCF" => Filter::Unsupported("ccitt"),
        b"LZWDecode" | b"LZW" => Filter::Unsupported("lzw"),
        b"Crypt" => Filter::Unsupported("crypt"),
        _ => Filter::Unsupported("filter"),
    }
}

struct Decoded {
    width: u32,
    height: u32,
    bits: Option<u8>,
    color_space: &'static str,
    filters: Vec<String>,
    has_mask: bool,
    outcome: std::result::Result<Payload, Refusal>,
}

enum Payload {
    Jpeg(Vec<u8>),
    Raw {
        space: Space,
        bits: u8,
        decode: Option<Vec<f64>>,
        data: Vec<u8>,
    },
}

fn get<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    long: &[u8],
    short: &[u8],
) -> Option<&'a Object> {
    dict.get(long)
        .or_else(|_| dict.get(short))
        .ok()
        .and_then(|object| document.dereference(object).ok())
        .map(|(_, object)| object)
}

fn describe(
    document: &Document,
    geometry: &PageGeometry,
    index: usize,
    image: &ScannedImage,
    limits: ImageLimits,
    produce: bool,
) -> (PageImageInfo, Option<Vec<u8>>) {
    let matrix = [
        image.matrix.a,
        image.matrix.b,
        image.matrix.c,
        image.matrix.d,
        image.matrix.e,
        image.matrix.f,
    ];
    let points = box_rect(image.placed);
    let percent = points_to_percent(geometry, points).unwrap_or(PercentRegion {
        left: 0.0,
        top: 0.0,
        width: 0.0,
        height: 0.0,
    });
    let origin = match image.kind {
        ImageKind::XObject => ImageOrigin::XObject,
        ImageKind::Inline => ImageOrigin::Inline,
    };
    let decoded = match image.stream(document) {
        Ok(stream) => decode_image(document, stream, limits),
        Err(_) => Decoded {
            width: 0,
            height: 0,
            bits: None,
            color_space: "other",
            filters: Vec::new(),
            has_mask: false,
            outcome: Err(Refusal::Unreadable("missing_data")),
        },
    };
    let mut info = PageImageInfo {
        image_index: index as u32,
        origin,
        pixel_width: decoded.width,
        pixel_height: decoded.height,
        bits_per_component: decoded.bits,
        color_space: decoded.color_space,
        filters: decoded.filters,
        has_mask: decoded.has_mask,
        matrix,
        points,
        percent,
        status: ImageStatus::Ok,
        reason: None,
        format: None,
        byte_length: None,
        draw_refusal: None,
    };
    let refuse = |info: &mut PageImageInfo, refusal: Refusal| {
        let (status, reason) = match refusal {
            Refusal::Unreadable(reason) => (ImageStatus::Unreadable, reason),
            Refusal::TooLarge(reason) => (ImageStatus::TooLarge, reason),
        };
        info.status = status;
        info.reason = Some(reason);
        info.format = None;
        info.byte_length = None;
    };
    match decoded.outcome {
        Err(refusal) => {
            refuse(&mut info, refusal);
            (info, None)
        }
        Ok(Payload::Jpeg(bytes)) => {
            info.format = Some(ImageFormat::Jpeg);
            info.byte_length = Some(bytes.len() as u64);
            (info, produce.then_some(bytes))
        }
        Ok(Payload::Raw {
            space,
            bits,
            decode,
            data,
        }) => {
            info.format = Some(ImageFormat::Png);
            if !produce {
                return (info, None);
            }
            let pixels = to_pixels(
                &space,
                bits,
                decode.as_deref(),
                info.pixel_width as usize,
                info.pixel_height as usize,
                &data,
            );
            drop(data);
            match encode_png(&pixels, info.pixel_width, info.pixel_height, &space) {
                Ok(png) if png.len() <= limits.max_image_bytes => {
                    info.byte_length = Some(png.len() as u64);
                    (info, Some(png))
                }
                Ok(_) => {
                    refuse(&mut info, Refusal::TooLarge("byte_limit"));
                    (info, None)
                }
                Err(refusal) => {
                    refuse(&mut info, refusal);
                    (info, None)
                }
            }
        }
    }
}

/// How much a picture's own mask lets it paint.
pub(crate) enum ImageOpacity {
    /// It paints everywhere.
    Opaque,
    /// One value for each sample, 0 (paints nothing) to 255 (opaque), first
    /// row at the top. The size is the mask's own, not the picture's.
    Samples {
        width: u32,
        height: u32,
        alpha: Vec<u8>,
    },
    /// The mask cannot be read, or has more than the pixels allowed.
    Unknown,
}

/// Reads a picture's own mask: a stencil (`/ImageMask`), a soft mask, a
/// stencil mask or a colour-key mask.
pub(crate) fn image_opacity(
    document: &Document,
    stream: &Stream,
    _max_pixels: u64,
) -> ImageOpacity {
    if image_has_transparency(document, &stream.dict) {
        ImageOpacity::Unknown
    } else {
        ImageOpacity::Opaque
    }
}

fn positive_u32(object: Option<&Object>) -> Option<u32> {
    object
        .and_then(|object| object.as_i64().ok())
        .filter(|value| *value > 0)
        .and_then(|value| u32::try_from(value).ok())
}

fn decode_image(document: &Document, stream: &Stream, limits: ImageLimits) -> Decoded {
    let dict = &stream.dict;
    let mut decoded = Decoded {
        width: positive_u32(get(document, dict, b"Width", b"W")).unwrap_or(0),
        height: positive_u32(get(document, dict, b"Height", b"H")).unwrap_or(0),
        bits: None,
        color_space: "other",
        filters: Vec::new(),
        has_mask: image_has_transparency(document, dict)
            && !matches!(
                get(document, dict, b"ImageMask", b"IM"),
                Some(Object::Boolean(true))
            ),
        outcome: Err(Refusal::Unreadable("dimensions")),
    };
    let image_mask = matches!(
        get(document, dict, b"ImageMask", b"IM"),
        Some(Object::Boolean(true))
    );
    let filters = match filter_list(document, dict) {
        Ok(filters) => filters,
        Err(refusal) => {
            decoded.outcome = Err(refusal);
            return decoded;
        }
    };
    decoded.filters = filters
        .iter()
        .map(|(name, _, _)| String::from_utf8_lossy(name).into_owned())
        .collect();
    let space = if image_mask {
        Ok(Space::Mask)
    } else {
        get(document, dict, b"ColorSpace", b"CS")
            .ok_or(Refusal::Unreadable("color_space"))
            .and_then(|object| resolve_space(document, object, 0, limits))
    };
    if let Ok(space) = &space {
        decoded.color_space = space.label();
    }
    let bits = if image_mask {
        Some(1)
    } else {
        get(document, dict, b"BitsPerComponent", b"BPC")
            .and_then(|object| object.as_i64().ok())
            .and_then(|value| u8::try_from(value).ok())
    };
    decoded.bits = bits;
    decoded.outcome = (|| {
        if decoded.width == 0 || decoded.height == 0 {
            return Err(Refusal::Unreadable("dimensions"));
        }
        let pixels = u64::from(decoded.width) * u64::from(decoded.height);
        if pixels > limits.max_pixels {
            return Err(Refusal::TooLarge("pixel_limit"));
        }
        if let Some((_, filter, _)) = filters
            .iter()
            .find(|(_, filter, _)| matches!(filter, Filter::Unsupported(_)))
        {
            let Filter::Unsupported(reason) = filter else {
                unreachable!("matched unsupported filter");
            };
            return Err(Refusal::Unreadable(reason));
        }
        let dct_at = filters
            .iter()
            .position(|(_, filter, _)| *filter == Filter::Dct);
        if let Some(position) = dct_at {
            if position + 1 != filters.len() {
                return Err(Refusal::Unreadable("filter_order"));
            }
            if image_mask {
                return Err(Refusal::Unreadable("image_mask"));
            }
            if non_default_decode(document, dict, &space, 8).is_some() {
                return Err(Refusal::Unreadable("decode_array"));
            }
            let cap = limits.max_image_bytes;
            let jpeg = run_filters(&stream.content, &filters[..position], cap, false)?;
            if jpeg.len() > limits.max_image_bytes {
                return Err(Refusal::TooLarge("byte_limit"));
            }
            let (width, height) =
                jpeg_dimensions(&jpeg).ok_or(Refusal::Unreadable("corrupt_data"))?;
            decoded.width = width;
            if height > 0 {
                decoded.height = height;
            }
            let pixels = u64::from(decoded.width) * u64::from(decoded.height);
            if pixels > limits.max_pixels {
                return Err(Refusal::TooLarge("pixel_limit"));
            }
            return Ok(Payload::Jpeg(jpeg));
        }
        let space = space.clone()?;
        let bits = bits.ok_or(Refusal::Unreadable("bits_per_component"))?;
        let allowed = match space {
            Space::Mask => bits == 1,
            Space::Indexed { .. } => matches!(bits, 1 | 2 | 4 | 8),
            _ => matches!(bits, 1 | 2 | 4 | 8 | 16),
        };
        if !allowed {
            return Err(Refusal::Unreadable("bits_per_component"));
        }
        let width = decoded.width as usize;
        let height = decoded.height as usize;
        let row_bytes = width
            .checked_mul(space.components())
            .and_then(|value| value.checked_mul(usize::from(bits)))
            .map(|value| value.div_ceil(8))
            .ok_or(Refusal::TooLarge("byte_limit"))?;
        let expected = row_bytes
            .checked_mul(height)
            .ok_or(Refusal::TooLarge("byte_limit"))?;
        let output = width
            .checked_mul(height)
            .and_then(|value| value.checked_mul(space.output_channels()))
            .ok_or(Refusal::TooLarge("byte_limit"))?;
        if output > limits.max_image_bytes || expected > MAX_IMAGE_BYTES_CEILING * 2 {
            return Err(Refusal::TooLarge("byte_limit"));
        }
        let decode = non_default_decode(document, dict, &Ok(space.clone()), bits);
        let data = if filters.is_empty() {
            stream.content.clone()
        } else {
            let cap = expected
                .saturating_add(height)
                .saturating_add(1024)
                .max(limits.max_image_bytes);
            run_filters(&stream.content, &filters, cap, true)?
        };
        let data = match filters
            .last()
            .and_then(|(_, filter, parms)| (*filter == Filter::Flate).then_some(*parms).flatten())
        {
            Some(parms) => apply_predictor(document, data, parms, height)?,
            None => data,
        };
        if data.len() < expected {
            return Err(Refusal::Unreadable("truncated_data"));
        }
        let mut data = data;
        data.truncate(expected);
        Ok(Payload::Raw {
            space,
            bits,
            decode,
            data,
        })
    })();
    decoded
}

type FilterEntry<'a> = (Vec<u8>, Filter, Option<&'a Dictionary>);

fn filter_list<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
) -> std::result::Result<Vec<FilterEntry<'a>>, Refusal> {
    let Some(filter) = get(document, dict, b"Filter", b"F") else {
        return Ok(Vec::new());
    };
    let names: Vec<Vec<u8>> = match filter {
        Object::Name(name) => vec![name.clone()],
        Object::Array(items) => items
            .iter()
            .map(|item| {
                document
                    .dereference(item)
                    .ok()
                    .and_then(|(_, object)| object.as_name().ok())
                    .map(<[u8]>::to_vec)
                    .ok_or(Refusal::Unreadable("filter"))
            })
            .collect::<std::result::Result<_, _>>()?,
        _ => return Err(Refusal::Unreadable("filter")),
    };
    if names.len() > 8 {
        return Err(Refusal::Unreadable("filter"));
    }
    let parms: Vec<Option<&Dictionary>> = match get(document, dict, b"DecodeParms", b"DP") {
        None => vec![None; names.len()],
        Some(Object::Dictionary(parms)) => {
            let mut list = vec![None; names.len()];
            if let Some(first) = list.first_mut() {
                *first = Some(parms);
            }
            list
        }
        Some(Object::Array(items)) => (0..names.len())
            .map(|index| {
                items
                    .get(index)
                    .and_then(|item| document.dereference(item).ok())
                    .and_then(|(_, object)| object.as_dict().ok())
            })
            .collect(),
        Some(_) => vec![None; names.len()],
    };
    Ok(names
        .into_iter()
        .zip(parms)
        .map(|(name, parms)| {
            let kind = filter_kind(&name);
            (name, kind, parms)
        })
        .collect())
}

/// Runs the filters in order. Each output is limited to `cap` bytes; the
/// last stage of raw samples may stop there (extra data is ignored), any
/// other overflow is `too_large`.
fn run_filters(
    input: &[u8],
    filters: &[FilterEntry<'_>],
    cap: usize,
    last_may_truncate: bool,
) -> std::result::Result<Vec<u8>, Refusal> {
    let mut data: Vec<u8> = input.to_vec();
    for (position, (_, filter, parms)) in filters.iter().enumerate() {
        let last = position + 1 == filters.len();
        if !last
            && *filter == Filter::Flate
            && parms.is_some_and(|parms| predictor_of(parms).unwrap_or(1) > 1)
        {
            return Err(Refusal::Unreadable("predictor"));
        }
        let output = match filter {
            Filter::Flate => inflate(&data, cap)?,
            Filter::AsciiHex => ascii_hex(&data, cap)?,
            Filter::Ascii85 => ascii_85(&data, cap)?,
            Filter::RunLength => run_length(&data, cap)?,
            Filter::Dct | Filter::Unsupported(_) => return Err(Refusal::Unreadable("filter")),
        };
        if output.len() > cap {
            if !(last && last_may_truncate) {
                return Err(Refusal::TooLarge("byte_limit"));
            }
            let mut output = output;
            output.truncate(cap);
            data = output;
        } else {
            data = output;
        }
    }
    Ok(data)
}

fn inflate(input: &[u8], cap: usize) -> std::result::Result<Vec<u8>, Refusal> {
    let mut output = Vec::new();
    let decoder = flate2::read::ZlibDecoder::new(input);
    match decoder.take(cap as u64 + 1).read_to_end(&mut output) {
        Ok(_) => Ok(output),
        // Data that ends early still gives the samples read so far; the
        // length check refuses it if too few.
        Err(_) if !output.is_empty() => Ok(output),
        Err(_) => Err(Refusal::Unreadable("corrupt_data")),
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_pdf_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

fn ascii_hex(input: &[u8], cap: usize) -> std::result::Result<Vec<u8>, Refusal> {
    let mut output = Vec::with_capacity((input.len() / 2).min(cap + 1));
    let mut high: Option<u8> = None;
    for byte in input {
        if *byte == b'>' {
            break;
        }
        if is_pdf_space(*byte) {
            continue;
        }
        let value = hex_value(*byte).ok_or(Refusal::Unreadable("corrupt_data"))?;
        match high.take() {
            Some(high) => {
                output.push((high << 4) | value);
                if output.len() > cap {
                    return Ok(output);
                }
            }
            None => high = Some(value),
        }
    }
    if let Some(high) = high {
        output.push(high << 4);
    }
    Ok(output)
}

fn ascii_85(input: &[u8], cap: usize) -> std::result::Result<Vec<u8>, Refusal> {
    let mut output = Vec::with_capacity((input.len() * 4 / 5).min(cap + 1));
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut bytes = input.iter().copied().peekable();
    if input.starts_with(b"<~") {
        bytes.next();
        bytes.next();
    }
    while let Some(byte) = bytes.next() {
        if is_pdf_space(byte) {
            continue;
        }
        if byte == b'~' {
            break;
        }
        if byte == b'z' {
            if count != 0 {
                return Err(Refusal::Unreadable("corrupt_data"));
            }
            output.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            if !(b'!'..=b'u').contains(&byte) {
                return Err(Refusal::Unreadable("corrupt_data"));
            }
            group[count] = byte - b'!';
            count += 1;
            if count == 5 {
                let value = group
                    .iter()
                    .fold(0u64, |value, digit| value * 85 + u64::from(*digit));
                if value > u64::from(u32::MAX) {
                    return Err(Refusal::Unreadable("corrupt_data"));
                }
                output.extend_from_slice(&(value as u32).to_be_bytes());
                count = 0;
            }
        }
        if output.len() > cap {
            return Ok(output);
        }
    }
    if count == 1 {
        return Err(Refusal::Unreadable("corrupt_data"));
    }
    if count > 1 {
        for slot in group.iter_mut().skip(count) {
            *slot = 84;
        }
        let value = group
            .iter()
            .fold(0u64, |value, digit| value * 85 + u64::from(*digit));
        if value > u64::from(u32::MAX) {
            return Err(Refusal::Unreadable("corrupt_data"));
        }
        output.extend_from_slice(&(value as u32).to_be_bytes()[..count - 1]);
    }
    Ok(output)
}

fn run_length(input: &[u8], cap: usize) -> std::result::Result<Vec<u8>, Refusal> {
    let mut output = Vec::new();
    let mut offset = 0usize;
    while offset < input.len() {
        let length = input[offset];
        offset += 1;
        match length {
            128 => break,
            0..=127 => {
                let count = usize::from(length) + 1;
                let end = (offset + count).min(input.len());
                output.extend_from_slice(&input[offset..end]);
                offset = end;
            }
            _ => {
                let Some(value) = input.get(offset) else {
                    break;
                };
                offset += 1;
                output.extend(std::iter::repeat_n(*value, 257 - usize::from(length)));
            }
        }
        if output.len() > cap {
            return Ok(output);
        }
    }
    Ok(output)
}

fn parm_integer(parms: &Dictionary, key: &[u8]) -> Option<i64> {
    parms.get(key).ok().and_then(|object| object.as_i64().ok())
}

fn predictor_of(parms: &Dictionary) -> Option<i64> {
    parm_integer(parms, b"Predictor")
}

fn apply_predictor(
    _document: &Document,
    data: Vec<u8>,
    parms: &Dictionary,
    rows: usize,
) -> std::result::Result<Vec<u8>, Refusal> {
    let predictor = predictor_of(parms).unwrap_or(1);
    if predictor <= 1 {
        return Ok(data);
    }
    let colors = parm_integer(parms, b"Colors").unwrap_or(1);
    let bits = parm_integer(parms, b"BitsPerComponent").unwrap_or(8);
    let columns = parm_integer(parms, b"Columns").unwrap_or(1);
    if !(1..=32).contains(&colors)
        || !matches!(bits, 1 | 2 | 4 | 8 | 16)
        || !(1..=1_000_000).contains(&columns)
    {
        return Err(Refusal::Unreadable("predictor"));
    }
    let colors = colors as usize;
    let bits = bits as usize;
    let columns = columns as usize;
    let row_bytes = (columns * colors * bits).div_ceil(8);
    let pixel_bytes = (colors * bits).div_ceil(8).max(1);
    if predictor == 2 {
        if bits != 8 {
            return Err(Refusal::Unreadable("predictor"));
        }
        let mut data = data;
        for row in data.chunks_mut(row_bytes) {
            for index in colors..row.len() {
                row[index] = row[index].wrapping_add(row[index - colors]);
            }
        }
        return Ok(data);
    }
    if predictor < 10 {
        return Err(Refusal::Unreadable("predictor"));
    }
    let stride = row_bytes + 1;
    let available = data.len() / stride;
    let count = available.min(rows);
    let mut output = vec![0u8; count * row_bytes];
    let mut previous = vec![0u8; row_bytes];
    for row in 0..count {
        let source = &data[row * stride..(row + 1) * stride];
        let filter = source[0];
        let line = &source[1..];
        let start = row * row_bytes;
        for index in 0..row_bytes {
            let left = if index >= pixel_bytes {
                output[start + index - pixel_bytes]
            } else {
                0
            };
            let up = previous[index];
            let upper_left = if index >= pixel_bytes {
                previous[index - pixel_bytes]
            } else {
                0
            };
            let value = match filter {
                0 => line[index],
                1 => line[index].wrapping_add(left),
                2 => line[index].wrapping_add(up),
                3 => line[index].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => line[index].wrapping_add(paeth(left, up, upper_left)),
                _ => return Err(Refusal::Unreadable("corrupt_data")),
            };
            output[start + index] = value;
        }
        previous.copy_from_slice(&output[start..start + row_bytes]);
    }
    Ok(output)
}

fn paeth(left: u8, up: u8, upper_left: u8) -> u8 {
    let p = i16::from(left) + i16::from(up) - i16::from(upper_left);
    let pa = (p - i16::from(left)).abs();
    let pb = (p - i16::from(up)).abs();
    let pc = (p - i16::from(upper_left)).abs();
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        upper_left
    }
}

fn resolve_space(
    document: &Document,
    object: &Object,
    depth: usize,
    limits: ImageLimits,
) -> std::result::Result<Space, Refusal> {
    if depth > 4 {
        return Err(Refusal::Unreadable("color_space"));
    }
    let object = document
        .dereference(object)
        .map(|(_, object)| object)
        .map_err(|_| Refusal::Unreadable("color_space"))?;
    let name_space = |name: &[u8]| match name {
        b"DeviceGray" | b"G" | b"CalGray" => Ok(Space::Gray),
        b"DeviceRGB" | b"RGB" | b"CalRGB" => Ok(Space::Rgb),
        b"DeviceCMYK" | b"CMYK" => Ok(Space::Cmyk),
        _ => Err(Refusal::Unreadable("color_space")),
    };
    match object {
        Object::Name(name) => name_space(name),
        Object::Array(items) => {
            let family = items
                .first()
                .and_then(|item| document.dereference(item).ok())
                .and_then(|(_, item)| item.as_name().ok())
                .ok_or(Refusal::Unreadable("color_space"))?;
            match family {
                b"CalGray" => Ok(Space::Gray),
                b"CalRGB" => Ok(Space::Rgb),
                b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"G" | b"RGB" | b"CMYK"
                    if items.len() == 1 =>
                {
                    name_space(family)
                }
                b"ICCBased" => {
                    let stream = items
                        .get(1)
                        .and_then(|item| document.dereference(item).ok())
                        .and_then(|(_, item)| item.as_stream().ok())
                        .ok_or(Refusal::Unreadable("color_space"))?;
                    match stream.dict.get(b"N").ok().and_then(|n| n.as_i64().ok()) {
                        Some(1) => Ok(Space::Gray),
                        Some(3) => Ok(Space::Rgb),
                        Some(4) => Ok(Space::Cmyk),
                        _ => match stream.dict.get(b"Alternate") {
                            Ok(alternate) => resolve_space(document, alternate, depth + 1, limits),
                            Err(_) => Err(Refusal::Unreadable("color_space")),
                        },
                    }
                }
                b"Indexed" | b"I" => {
                    let base = items
                        .get(1)
                        .ok_or(Refusal::Unreadable("color_space"))
                        .and_then(|base| resolve_space(document, base, depth + 1, limits))?;
                    if matches!(base, Space::Indexed { .. } | Space::Mask) {
                        return Err(Refusal::Unreadable("color_space"));
                    }
                    let hival = items
                        .get(2)
                        .and_then(|item| document.dereference(item).ok())
                        .and_then(|(_, item)| item.as_i64().ok())
                        .filter(|value| (0..=255).contains(value))
                        .ok_or(Refusal::Unreadable("color_space"))?
                        as usize;
                    let lookup = match items
                        .get(3)
                        .and_then(|item| document.dereference(item).ok())
                        .map(|(_, item)| item)
                    {
                        Some(Object::String(bytes, _)) => bytes.clone(),
                        Some(Object::Stream(stream)) => {
                            let filters = filter_list(document, &stream.dict)?;
                            if filters.iter().any(|(_, filter, _)| {
                                matches!(filter, Filter::Dct | Filter::Unsupported(_))
                            }) {
                                return Err(Refusal::Unreadable("color_space"));
                            }
                            run_filters(&stream.content, &filters, MAX_LOOKUP_BYTES, true)?
                        }
                        _ => return Err(Refusal::Unreadable("color_space")),
                    };
                    let needed = (hival + 1) * base.components();
                    if lookup.len() < needed {
                        return Err(Refusal::Unreadable("color_space"));
                    }
                    Ok(Space::Indexed {
                        base: Box::new(base),
                        hival,
                        lookup: lookup[..needed].to_vec(),
                    })
                }
                _ => Err(Refusal::Unreadable("color_space")),
            }
        }
        _ => Err(Refusal::Unreadable("color_space")),
    }
}

/// The image's `/Decode` array when it differs from the default.
fn non_default_decode(
    document: &Document,
    dict: &Dictionary,
    space: &std::result::Result<Space, Refusal>,
    bits: u8,
) -> Option<Vec<f64>> {
    let array = get(document, dict, b"Decode", b"D")?.as_array().ok()?;
    let values: Vec<f64> = array
        .iter()
        .filter_map(|item| {
            document
                .dereference(item)
                .ok()
                .and_then(|(_, item)| item.as_float().ok())
                .map(f64::from)
        })
        .collect();
    let components = space.as_ref().map(Space::components).unwrap_or(1);
    let default: Vec<f64> = match space {
        Ok(Space::Indexed { .. }) => vec![0.0, f64::from((1u32 << bits.min(16)) - 1)],
        _ => [0.0, 1.0].repeat(components),
    };
    if values.len() < 2 * components {
        return None;
    }
    let values = values[..2 * components].to_vec();
    let same = values
        .iter()
        .zip(&default)
        .all(|(value, default)| (value - default).abs() < 1e-9);
    (!same && values.iter().all(|value| value.is_finite())).then_some(values)
}

/// Unpacks samples into 8-bit gray or RGB pixels.
fn to_pixels(
    space: &Space,
    bits: u8,
    decode: Option<&[f64]>,
    width: usize,
    height: usize,
    data: &[u8],
) -> Vec<u8> {
    let components = space.components();
    let bits = usize::from(bits);
    let row_bytes = (width * components * bits).div_ceil(8);
    let max_value = ((1u32 << bits) - 1) as f64;
    let channels = space.output_channels();
    let mut output = Vec::with_capacity(width * height * channels);
    if bits == 8 && decode.is_none() && matches!(space, Space::Gray | Space::Rgb) {
        output.extend_from_slice(&data[..row_bytes * height]);
        return output;
    }
    let sample = |row: &[u8], index: usize| -> u32 {
        match bits {
            8 => u32::from(row[index]),
            16 => u32::from(u16::from_be_bytes([row[index * 2], row[index * 2 + 1]])),
            _ => {
                let bit = index * bits;
                let byte = row[bit / 8];
                let shift = 8 - bits - (bit % 8);
                u32::from((byte >> shift) & ((1u8 << bits) - 1))
            }
        }
    };
    let level = |value: u32, component: usize| -> f64 {
        let normalized = f64::from(value) / max_value;
        match decode {
            Some(decode) => {
                let low = decode[2 * component];
                let high = decode[2 * component + 1];
                (low + normalized * (high - low)).clamp(0.0, 1.0)
            }
            None => normalized,
        }
    };
    let to_byte = |level: f64| (level * 255.0).round() as u8;
    let cmyk = |c: f64, m: f64, y: f64, k: f64| {
        [
            to_byte((1.0 - c) * (1.0 - k)),
            to_byte((1.0 - m) * (1.0 - k)),
            to_byte((1.0 - y) * (1.0 - k)),
        ]
    };
    for row_index in 0..height {
        let row = &data[row_index * row_bytes..(row_index + 1) * row_bytes];
        for column in 0..width {
            let base_index = column * components;
            match space {
                Space::Mask => {
                    let value = sample(row, base_index);
                    // With the default /Decode [0 1], a 0 sample paints.
                    let paints = match decode {
                        Some(decode) if decode[0] > decode[1] => value == 1,
                        _ => value == 0,
                    };
                    output.push(if paints { 0 } else { 255 });
                }
                Space::Gray => output.push(to_byte(level(sample(row, base_index), 0))),
                Space::Rgb => {
                    for component in 0..3 {
                        output.push(to_byte(level(
                            sample(row, base_index + component),
                            component,
                        )));
                    }
                }
                Space::Cmyk => {
                    let values: Vec<f64> = (0..4)
                        .map(|component| level(sample(row, base_index + component), component))
                        .collect();
                    output.extend_from_slice(&cmyk(values[0], values[1], values[2], values[3]));
                }
                Space::Indexed {
                    base,
                    hival,
                    lookup,
                } => {
                    let raw = sample(row, base_index);
                    let index = match decode {
                        Some(decode) => {
                            (decode[0] + f64::from(raw) * (decode[1] - decode[0]) / max_value)
                                .round()
                                .clamp(0.0, *hival as f64) as usize
                        }
                        None => (raw as usize).min(*hival),
                    };
                    let entry = &lookup[index * base.components()..(index + 1) * base.components()];
                    let value = |component: usize| f64::from(entry[component]) / 255.0;
                    match base.as_ref() {
                        Space::Gray => output.push(entry[0]),
                        Space::Rgb => output.extend_from_slice(&entry[..3]),
                        Space::Cmyk => {
                            output.extend_from_slice(&cmyk(value(0), value(1), value(2), value(3)))
                        }
                        Space::Indexed { .. } | Space::Mask => output.push(0),
                    }
                }
            }
        }
    }
    output
}

fn encode_png(
    pixels: &[u8],
    width: u32,
    height: u32,
    space: &Space,
) -> std::result::Result<Vec<u8>, Refusal> {
    use image::ImageEncoder;
    let color = if space.output_channels() == 1 {
        image::ExtendedColorType::L8
    } else {
        image::ExtendedColorType::Rgb8
    };
    let mut output = Vec::new();
    image::codecs::png::PngEncoder::new(&mut output)
        .write_image(pixels, width, height, color)
        .map_err(|_| Refusal::Unreadable("encode_failed"))?;
    Ok(output)
}

/// Width and height from a JPEG's frame header; the height may be 0 when it
/// is given later by a DNL marker.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut offset = 2usize;
    loop {
        while bytes.get(offset) == Some(&0xFF) {
            offset += 1;
        }
        let marker = *bytes.get(offset)?;
        if offset == 0 || bytes[offset - 1] != 0xFF {
            return None;
        }
        offset += 1;
        match marker {
            0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(offset)?,
            *bytes.get(offset + 1)?,
        ]));
        if length < 2 {
            return None;
        }
        let is_frame = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_frame {
            let segment = bytes.get(offset + 2..offset + length)?;
            if segment.len() < 6 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
            let width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
            return (width > 0).then_some((width, height));
        }
        offset += length;
    }
}
