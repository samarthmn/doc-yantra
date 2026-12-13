//! DK-22: image-core decodes every GIF and TIFF kind the spec lists and refuses
//! the rest with a typed reason. The pictures are squad-made by
//! `tests/failure-list/make-probe-files.py` and committed in
//! `tests/fixtures/office-probes/images/pictures/`; each decodes to a PNG drawn
//! from the same scene (read here with the `image` crate).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;

use image_core::{
    Colour, DecodedPicture, PictureError, PictureKind, PictureLimits, decode_gif, decode_tiff,
    picture_size, sniff,
};

// ---------------------------------------------------------------- allocations

// Notes the largest allocation the current thread asks for while
// `largest_allocation` runs, so a refusal can be shown to come before any
// pixel memory was reserved.
struct Tracking;

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    let _ = TRACKING.try_with(|tracking| {
        if tracking.get() {
            let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(size)));
        }
    });
}

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Tracking = Tracking;

fn largest_allocation<T>(run: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.with(|largest| largest.set(0));
    TRACKING.with(|tracking| tracking.set(true));
    let out = run();
    TRACKING.with(|tracking| tracking.set(false));
    (out, LARGEST.with(|largest| largest.get()))
}

// ---------------------------------------------------------------- pictures

const LIMITS: PictureLimits = PictureLimits {
    max_pixels: 50_000_000,
    max_bytes: 256 << 20,
};

fn picture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/office-probes/images/pictures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

/// A reference PNG as RGB samples plus its alpha, if it has an alpha channel.
struct Reference {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

fn reference(name: &str) -> Reference {
    let decoded = image::load_from_memory_with_format(&picture(name), image::ImageFormat::Png)
        .unwrap_or_else(|err| panic!("decode {name}: {err}"));
    let has_alpha = decoded.color().has_alpha();
    let rgba = decoded.to_rgba8();
    Reference {
        width: rgba.width(),
        height: rgba.height(),
        rgb: rgba
            .pixels()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect(),
        alpha: has_alpha.then(|| rgba.pixels().map(|pixel| pixel[3]).collect()),
    }
}

fn rgb(picture: &DecodedPicture) -> Vec<u8> {
    match &picture.colour {
        Colour::Gray8(gray) => gray.iter().flat_map(|&v| [v, v, v]).collect(),
        Colour::Rgb8(rgb) => rgb.clone(),
    }
}

/// How closely a decoded picture must match its reference.
#[derive(Clone, Copy, Debug)]
enum Match {
    /// Every sample equal (lossless compression).
    Exact,
    /// Colour within this many levels where alpha is not zero, alpha equal
    /// (premultiplied alpha loses a little colour precision).
    Colour(u8),
    /// JPEG: the mean difference per sample at most this.
    Mean(f64),
}

fn assert_matches(name: &str, decoded: &DecodedPicture, expected: &Reference, how: Match) {
    assert_eq!(
        (decoded.width, decoded.height),
        (expected.width, expected.height),
        "{name}: size"
    );
    let got = rgb(decoded);
    assert_eq!(got.len(), expected.rgb.len(), "{name}: sample count");
    assert_eq!(
        decoded.alpha.is_some(),
        expected.alpha.is_some(),
        "{name}: alpha mask present"
    );
    if let (Some(alpha), Some(want)) = (&decoded.alpha, &expected.alpha) {
        assert_eq!(alpha, want, "{name}: alpha");
    }
    match how {
        Match::Exact => assert!(got == expected.rgb, "{name}: samples differ"),
        Match::Colour(tolerance) => {
            let alpha = expected.alpha.as_ref().expect("reference alpha");
            for (i, (a, b)) in got.iter().zip(&expected.rgb).enumerate() {
                if alpha[i / 3] != 0 {
                    assert!(
                        a.abs_diff(*b) <= tolerance,
                        "{name}: sample {i} is {a}, want {b}"
                    );
                }
            }
        }
        Match::Mean(limit) => {
            let total: u64 = got
                .iter()
                .zip(&expected.rgb)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            let mean = total as f64 / got.len() as f64;
            assert!(mean <= limit, "{name}: mean difference {mean:.2} > {limit}");
        }
    }
}

fn decoded(name: &str) -> DecodedPicture {
    let bytes = picture(name);
    let result = if name.ends_with(".gif") {
        decode_gif(&bytes, &LIMITS)
    } else {
        decode_tiff(&bytes, &LIMITS)
    };
    result.unwrap_or_else(|err| panic!("{name}: {err:?}"))
}

fn is_gray(picture: &DecodedPicture) -> bool {
    matches!(picture.colour, Colour::Gray8(_))
}

// ---------------------------------------------------------------- Step 1: every listed kind decodes

/// The reference each colour kind decodes to, and whether it comes back grey.
fn colour_reference(colour: &str) -> (&'static str, bool) {
    match colour {
        "bilevel" => ("ref-bilevel.png", true),
        "gray" | "gray16" => ("ref-gray.png", true),
        "palette" | "palette4" => ("ref-palette.png", false),
        "rgb" | "ycbcr" => ("ref-rgb.png", false),
        "rgba" => ("ref-rgba.png", false),
        "gray-alpha" => ("ref-gray-alpha.png", true),
        "cmyk" => ("ref-cmyk.png", false),
        other => panic!("no reference for {other}"),
    }
}

#[test]
fn every_listed_tiff_compression_and_colour_decodes_to_its_reference() {
    let mut failures = Vec::new();
    for compression in ["none", "lzw", "deflate", "packbits"] {
        for colour in [
            "bilevel", "gray", "gray16", "palette", "rgb", "rgba", "cmyk",
        ] {
            let name = format!("tiff-{compression}-{colour}.tiff");
            let (reference_name, gray) = colour_reference(colour);
            match decode_tiff(&picture(&name), &LIMITS) {
                Ok(decoded) => {
                    assert_eq!(is_gray(&decoded), gray, "{name}: grey or colour");
                    assert_matches(&name, &decoded, &reference(reference_name), Match::Exact);
                }
                Err(err) => failures.push(format!("{name}: {err:?}")),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "kinds that did not decode:\n{}",
        failures.join("\n")
    );
}

#[test]
fn tiff_jpeg_decodes_grey_rgb_cmyk_and_ycbcr() {
    for (colour, gray) in [
        ("gray", true),
        ("rgb", false),
        ("cmyk", false),
        ("ycbcr", false),
    ] {
        let name = format!("tiff-jpeg-{colour}.tiff");
        let decoded = decoded(&name);
        assert_eq!(is_gray(&decoded), gray, "{name}: grey or colour");
        let (reference_name, _) = colour_reference(colour);
        assert_matches(
            &name,
            &decoded,
            &reference(reference_name),
            Match::Mean(5.0),
        );
    }
    // Scanners store YCbCr with the colour at half resolution in each direction.
    let name = "tiff-jpeg-ycbcr-subsampled.tiff";
    assert_matches(
        name,
        &decoded(name),
        &reference("ref-rgb.png"),
        Match::Mean(8.0),
    );
}

#[test]
fn tiff_group4_fax_decodes_black_and_white_either_way_round() {
    for name in ["tiff-g4-bilevel.tiff", "tiff-g4-bilevel-white-is-zero.tiff"] {
        let decoded = decoded(name);
        assert!(is_gray(&decoded), "{name}: grey");
        assert_matches(name, &decoded, &reference("ref-bilevel.png"), Match::Exact);
    }
}

#[test]
fn tiff_predictor_small_palettes_and_alpha_variants_decode() {
    for (name, reference_name, how) in [
        ("tiff-lzw-rgb-predictor.tiff", "ref-rgb.png", Match::Exact),
        ("tiff-none-palette4.tiff", "ref-palette.png", Match::Exact),
        (
            "tiff-lzw-gray-alpha.tiff",
            "ref-gray-alpha.png",
            Match::Exact,
        ),
        (
            "tiff-deflate-rgba-premultiplied.tiff",
            "ref-rgba.png",
            Match::Colour(2),
        ),
    ] {
        assert_matches(name, &decoded(name), &reference(reference_name), how);
    }
}

#[test]
fn multipage_tiff_gives_page_one() {
    // Page 2 is solid red; page 1 is the scene png.png shows.
    for name in ["tif-multipage.tiff", "tif-lzw.tiff"] {
        assert_matches(name, &decoded(name), &reference("png.png"), Match::Exact);
    }
}

#[test]
fn gif_plain_transparent_and_animated_decode() {
    for (name, reference_name) in [
        ("gif.gif", "ref-gif.png"),
        ("gif-transparent.gif", "ref-gif-transparent.png"),
        ("gif-animated.gif", "ref-gif-animated.png"),
    ] {
        let decoded = decoded(name);
        assert!(!is_gray(&decoded), "{name}: colour");
        assert_matches(name, &decoded, &reference(reference_name), Match::Exact);
    }
    // The transparent background really is clear, and the shapes opaque.
    let transparent = decoded("gif-transparent.gif");
    let alpha = transparent.alpha.expect("alpha mask");
    assert_eq!(alpha[0], 0);
    assert_eq!(alpha[(40 * 240 + 50) as usize], 255);
}

#[test]
fn sniff_reads_the_signature_not_the_name() {
    let cases: [(&[u8], Option<PictureKind>); 9] = [
        (b"\x89PNG\r\n\x1a\nrest", Some(PictureKind::Png)),
        (b"\xff\xd8\xff\xe0rest", Some(PictureKind::Jpeg)),
        (b"GIF87a....", Some(PictureKind::Gif)),
        (b"GIF89a....", Some(PictureKind::Gif)),
        (b"II*\0....", Some(PictureKind::Tiff)),
        (b"MM\0*....", Some(PictureKind::Tiff)),
        (b"II+\0\x08\0\0\0", Some(PictureKind::Tiff)),
        (b"RIFF\0\0\0\0WEBPVP8 ", Some(PictureKind::WebP)),
        (b"\0\0\0\x0cjP  ", None),
    ];
    for (bytes, kind) in cases {
        assert_eq!(sniff(bytes), kind, "{bytes:?}");
    }
    assert_eq!(sniff(&picture("png.png")), Some(PictureKind::Png));
    assert_eq!(sniff(&picture("tif-lzw.tiff")), Some(PictureKind::Tiff));
    assert_eq!(sniff(&picture("gif.gif")), Some(PictureKind::Gif));
    assert_eq!(sniff(b""), None);
}

#[test]
fn picture_size_reads_the_header_only() {
    assert_eq!(picture_size(&picture("tif-multipage.tiff")), Ok((240, 160)));
    assert_eq!(picture_size(&picture("tiff-lzw-rgb.tiff")), Ok((64, 40)));
    assert_eq!(picture_size(&picture("gif-animated.gif")), Ok((240, 160)));
    let (size, largest) = largest_allocation(|| picture_size(&picture("tiff-over-limit.tiff")));
    assert_eq!(size, Ok((10_000, 5_001)));
    assert!(largest < 1 << 20, "picture_size reserved {largest} bytes");
    assert_eq!(
        picture_size(&picture("gif-over-limit.gif")),
        Ok((10_000, 5_001))
    );
    assert!(matches!(
        picture_size(&picture("png.png")),
        Err(PictureError::Unsupported(_))
    ));
    assert!(matches!(
        picture_size(b"II*\0\xff\xff\xff\xff"),
        Err(PictureError::Broken(_))
    ));
}

// ---------------------------------------------------------------- Step 2: refusals

#[test]
fn over_limit_headers_are_refused_before_pixel_memory_is_reserved() {
    for name in ["tiff-over-limit.tiff", "gif-over-limit.gif"] {
        let bytes = picture(name);
        let (result, largest) = largest_allocation(|| {
            if name.ends_with(".gif") {
                decode_gif(&bytes, &LIMITS)
            } else {
                decode_tiff(&bytes, &LIMITS)
            }
        });
        assert_eq!(
            result.err(),
            Some(PictureError::TooManyPixels {
                width: 10_000,
                height: 5_001
            }),
            "{name}"
        );
        // 10,000 x 5,001 pixels would need 50 MB even as one byte each.
        assert!(largest < 1 << 20, "{name}: reserved {largest} bytes");
    }
}

#[test]
fn pictures_over_the_caller_limits_are_refused() {
    let small_pixels = PictureLimits {
        max_pixels: 64 * 40 - 1,
        ..LIMITS
    };
    assert_eq!(
        decode_tiff(&picture("tiff-lzw-rgb.tiff"), &small_pixels).err(),
        Some(PictureError::TooManyPixels {
            width: 64,
            height: 40
        })
    );
    let small_memory = PictureLimits {
        max_bytes: 4096,
        ..LIMITS
    };
    for name in ["tiff-lzw-rgb.tiff", "tiff-jpeg-rgb.tiff"] {
        assert_eq!(
            decode_tiff(&picture(name), &small_memory).err(),
            Some(PictureError::TooLarge),
            "{name}"
        );
    }
    assert_eq!(
        decode_gif(&picture("gif.gif"), &small_memory).err(),
        Some(PictureError::TooLarge)
    );
}

#[test]
fn kinds_outside_the_list_are_refused_naming_the_kind() {
    for (name, kind) in [
        ("tiff-tiled.tiff", "tiled TIFF"),
        ("tiff-float.tiff", "floating-point"),
        ("tiff-old-jpeg.tiff", "old-style JPEG"),
        ("tiff-bigtiff.tiff", "BigTIFF"),
        ("tiff-group3.tiff", "Group 3"),
    ] {
        match decode_tiff(&picture(name), &LIMITS) {
            Err(PictureError::Unsupported(detail)) => {
                assert!(
                    detail.contains(kind),
                    "{name}: {detail:?} does not name {kind:?}"
                )
            }
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn broken_bytes_are_refused_as_broken() {
    for name in ["tiff-truncated.tiff", "gif-truncated.gif"] {
        let bytes = picture(name);
        let result = if name.ends_with(".gif") {
            decode_gif(&bytes, &LIMITS)
        } else {
            decode_tiff(&bytes, &LIMITS)
        };
        assert!(
            matches!(result, Err(PictureError::Broken(_))),
            "{name}: {result:?}"
        );
    }
    for bytes in [
        &b""[..],
        b"II*\0unsupported tiff",
        b"MM\0*\0\0\0\x08\0\0",
        b"II*\0\x08\0\0\0\x01\0\0\x01\x03\0\x01\0\0\0\x40\0\0\0\0\0\0\0",
    ] {
        let result = decode_tiff(bytes, &LIMITS);
        assert!(
            matches!(result, Err(PictureError::Broken(_))),
            "{bytes:?}: {result:?}"
        );
    }
    for bytes in [
        &b""[..],
        b"GIF89a",
        b"GIF89a\x40\0\x28\0\0\0\0;",
        b"not a gif",
    ] {
        let result = decode_gif(bytes, &LIMITS);
        assert!(
            matches!(result, Err(PictureError::Broken(_))),
            "{bytes:?}: {result:?}"
        );
    }
    // The bytes decide the type: a GIF handed to the TIFF decoder is not a TIFF.
    assert!(matches!(
        decode_tiff(&picture("gif.gif"), &LIMITS),
        Err(PictureError::Broken(_))
    ));
    assert!(matches!(
        decode_gif(&picture("tif-lzw.tiff"), &LIMITS),
        Err(PictureError::Broken(_))
    ));
}

// ---------------------------------------------------------------- hand-built pictures

/// Stands for the offset of the strip data in [`tiff`].
const DATA: u32 = u32::MAX;
/// A type that removes the tag in [`gray_tiff`].
const DROP: u16 = 0;

/// A little-endian one-page TIFF with one strip: the entries (tag, type,
/// values; SHORT or LONG) and the strip data after them.
fn tiff(entries: &[(u16, u16, Vec<u32>)], data: &[u8]) -> Vec<u8> {
    let mut entries = entries.to_vec();
    entries.sort_by_key(|entry| entry.0);
    let encode = |kind: u16, value: u32| -> Vec<u8> {
        if kind == 3 {
            (value as u16).to_le_bytes().to_vec()
        } else {
            value.to_le_bytes().to_vec()
        }
    };
    let values_at = 8 + 2 + 12 * entries.len() + 4;
    let out_of_line: usize = entries
        .iter()
        .map(|(_, kind, values)| if *kind == 3 { 2 } else { 4 } * values.len())
        .filter(|&len| len > 4)
        .sum();
    let data_at = (values_at + out_of_line) as u32;
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend((entries.len() as u16).to_le_bytes());
    let mut extra = Vec::new();
    for (tag, kind, values) in &entries {
        let encoded: Vec<u8> = values
            .iter()
            .flat_map(|&value| encode(*kind, if value == DATA { data_at } else { value }))
            .collect();
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend((values.len() as u32).to_le_bytes());
        if encoded.len() <= 4 {
            let mut field = encoded;
            field.resize(4, 0);
            out.extend(field);
        } else {
            out.extend(((values_at + extra.len()) as u32).to_le_bytes());
            extra.extend(encoded);
        }
    }
    out.extend(0u32.to_le_bytes());
    out.extend(extra);
    out.extend(data);
    out
}

/// A 4 x 2 grey TIFF, 8 bits, uncompressed, with `changes` replacing or
/// adding entries (type [`DROP`] removes one).
fn gray_tiff(changes: &[(u16, u16, &[u32])], data: &[u8]) -> Vec<u8> {
    let mut entries: Vec<(u16, u16, Vec<u32>)> = vec![
        (256, 3, vec![4]),
        (257, 3, vec![2]),
        (258, 3, vec![8]),
        (259, 3, vec![1]),
        (262, 3, vec![1]),
        (273, 4, vec![DATA]),
        (277, 3, vec![1]),
        (278, 3, vec![2]),
        (279, 4, vec![data.len() as u32]),
    ];
    for &(tag, kind, values) in changes {
        entries.retain(|entry| entry.0 != tag);
        if kind != DROP {
            entries.push((tag, kind, values.to_vec()));
        }
    }
    tiff(&entries, data)
}

const EIGHT: [u8; 8] = [0, 32, 64, 96, 128, 160, 192, 255];

#[test]
fn hand_built_tiffs_outside_the_list_are_refused_naming_the_kind() {
    let rgb = [
        (262, 3, &[2][..]),
        (277, 3, &[3][..]),
        (258, 3, &[8, 8, 8][..]),
    ];
    let with = |extra: &[(u16, u16, &[u32])]| {
        let mut changes = rgb.to_vec();
        changes.extend_from_slice(extra);
        gray_tiff(&changes, &[0; 24])
    };
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (with(&[(284, 3, &[2])]), "separate colour planes"),
        (gray_tiff(&[(339, 3, &[2])], &EIGHT), "signed integer"),
        (gray_tiff(&[(266, 3, &[2])], &EIGHT), "FillOrder 2"),
        (
            with(&[(277, 3, &[4]), (258, 3, &[8, 8, 8, 8]), (338, 3, &[0])]),
            "unspecified extra channel",
        ),
        (with(&[(258, 3, &[8, 8, 16])]), "mixed bits per sample"),
        (with(&[(262, 3, &[8])]), "L*a*b*"),
        (with(&[(262, 3, &[6])]), "YCbCr TIFF without JPEG"),
        (gray_tiff(&[(262, 3, &[4])], &EIGHT), "transparency mask"),
        (
            gray_tiff(&[(259, 3, &[4])], &EIGHT),
            "Group 4 fax TIFF that is not black and white",
        ),
        (
            gray_tiff(&[(259, 3, &[7]), (262, 3, &[3])], &EIGHT),
            "JPEG-compressed",
        ),
        (
            gray_tiff(&[(259, 3, &[5]), (258, 3, &[4]), (317, 3, &[2])], &EIGHT),
            "horizontal predictor on 4-bit",
        ),
        (
            gray_tiff(&[(317, 3, &[2])], &EIGHT),
            "predictor on data that is not LZW or Deflate",
        ),
        (gray_tiff(&[(258, 3, &[32])], &[0; 32]), "32-bit"),
        (with(&[(258, 3, &[4, 4, 4])]), "RGB TIFF with 4-bit"),
        (
            gray_tiff(
                &[
                    (262, 3, &[5]),
                    (277, 3, &[4]),
                    (258, 3, &[8, 8, 8, 8]),
                    (332, 3, &[2]),
                ],
                &[0; 32],
            ),
            "inks other than CMYK",
        ),
        (gray_tiff(&[(259, 3, &[34712])], &EIGHT), "JPEG 2000"),
        (gray_tiff(&[(259, 3, &[2])], &EIGHT), "modified Huffman"),
    ];
    for (bytes, kind) in cases {
        match decode_tiff(&bytes, &LIMITS) {
            Err(PictureError::Unsupported(detail)) => {
                assert!(detail.contains(kind), "{detail:?} does not name {kind:?}")
            }
            other => panic!("{kind}: {other:?}"),
        }
    }
}

#[test]
fn hand_built_broken_tiffs_are_refused_as_broken() {
    let mut twice = gray_tiff(&[], &EIGHT);
    // Make the second entry (257) claim to be the first (256).
    twice[8 + 2 + 12] = 0x00;
    twice[8 + 2 + 12 + 1] = 0x01;
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (twice, "appears twice"),
        (
            gray_tiff(&[(320, 3, &[0; 3])], &EIGHT)[..136].to_vec(),
            "points outside the file",
        ),
        (
            gray_tiff(&[(273, 4, &[100_000])], &EIGHT),
            "lies outside the file",
        ),
        (
            gray_tiff(&[(278, 3, &[1])], &EIGHT),
            "strips where its height needs 2",
        ),
        (
            gray_tiff(&[(262, DROP, &[])], &EIGHT),
            "no photometric interpretation",
        ),
        (gray_tiff(&[(257, DROP, &[])], &EIGHT), "no height"),
        (
            gray_tiff(
                &[(262, 3, &[3]), (320, 3, &[0, 65535, 0, 65535, 0, 65535])],
                &EIGHT,
            ),
            "beyond its colour map",
        ),
    ];
    for (bytes, why) in cases {
        match decode_tiff(&bytes, &LIMITS) {
            Err(PictureError::Broken(detail)) => {
                assert!(detail.contains(why), "{detail:?} does not say {why:?}")
            }
            other => panic!("{why}: {other:?}"),
        }
    }
}

#[test]
fn tag_value_counts_are_capped_before_memory_is_reserved() {
    // Each tag lists 1,048,576 values inside the file; reading them all would
    // reserve 8 MiB. A single-value tag holds one value, a per-sample tag one
    // per sample, and a strip table one per strip the page's height needs.
    let many = |value: u32| vec![value; 1 << 20];
    let width = many(4);
    let bits = many(8);
    let offsets = many(DATA);
    let counts = many(EIGHT.len() as u32);
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (gray_tiff(&[(256, 4, &width)], &EIGHT), "tag 256"),
        (gray_tiff(&[(258, 3, &bits)], &EIGHT), "tag 258"),
        (
            gray_tiff(&[(273, 4, &offsets), (279, 4, &counts)], &EIGHT),
            "tag 273",
        ),
    ];
    for (bytes, tag) in &cases {
        let (result, largest) = largest_allocation(|| decode_tiff(bytes, &LIMITS));
        assert!(
            largest < 1 << 20,
            "{tag}: reserved {largest} bytes ({result:?})"
        );
        match result {
            Err(PictureError::Broken(detail)) => {
                assert!(detail.contains(tag), "{detail:?} does not name {tag}")
            }
            other => panic!("{tag}: {other:?}"),
        }
    }
    let (size, largest) = largest_allocation(|| picture_size(&cases[0].0));
    assert!(
        matches!(&size, Err(PictureError::Broken(detail)) if detail.contains("tag 256")),
        "{size:?}"
    );
    assert!(largest < 1 << 20, "picture_size reserved {largest} bytes");
}

#[test]
fn a_jpeg_strip_larger_than_the_tiff_says_is_refused_before_it_is_decoded() {
    // A baseline frame header claiming 16,000 x 16,000 RGB pixels, inside a
    // 16 x 16 TIFF: decoding it would reserve 768 MB.
    let mut jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x3E, 0x80, 0x3E, 0x80, 0x03,
    ];
    jpeg.extend([
        0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
    ]);
    let bytes = gray_tiff(
        &[
            (256, 3, &[16]),
            (257, 3, &[16]),
            (258, 3, &[8, 8, 8]),
            (259, 3, &[7]),
            (262, 3, &[2]),
            (277, 3, &[3]),
            (278, 3, &[16]),
        ],
        &jpeg,
    );
    let (result, largest) = largest_allocation(|| decode_tiff(&bytes, &LIMITS));
    match result {
        Err(PictureError::Broken(detail)) => assert!(detail.contains("16000 x 16000"), "{detail}"),
        other => panic!("{other:?}"),
    }
    assert!(largest < 1 << 20, "reserved {largest} bytes");
}

#[test]
fn hand_built_low_bit_grey_palettes_and_16_bit_colour_convert() {
    // 2-bit grey: 0, 1, 2, 3 scale to 0, 85, 170, 255.
    let two = gray_tiff(&[(258, 3, &[2])], &[0b0001_1011, 0b1110_0100]);
    let decoded = decode_tiff(&two, &LIMITS).expect("2-bit grey");
    assert_eq!(
        decoded.colour,
        Colour::Gray8(vec![0, 85, 170, 255, 255, 170, 85, 0])
    );
    // White is zero: the tiff crate turns the values over.
    let white = decode_tiff(&gray_tiff(&[(262, 3, &[0])], &EIGHT), &LIMITS).expect("white is zero");
    assert_eq!(white.colour, Colour::Gray8(EIGHT.map(|v| 255 - v).to_vec()));
    // A 1-bit palette with an old-style map of 8-bit values.
    let palette = gray_tiff(
        &[
            (258, 3, &[1]),
            (262, 3, &[3]),
            (320, 3, &[200, 10, 100, 20, 50, 30]),
        ],
        &[0b1010_0000, 0b0101_0000],
    );
    let decoded = decode_tiff(&palette, &LIMITS).expect("1-bit palette");
    let (one, zero) = ([10, 20, 30], [200, 100, 50]);
    let want: Vec<u8> = [one, zero, one, zero, zero, one, zero, one].concat();
    assert_eq!(decoded.colour, Colour::Rgb8(want));
    // 16-bit RGB keeps each sample's high byte.
    let samples: Vec<u8> = (0u16..24).flat_map(|i| (i * 2731).to_le_bytes()).collect();
    let rgb16 = gray_tiff(
        &[
            (258, 3, &[16, 16, 16]),
            (262, 3, &[2]),
            (277, 3, &[3]),
            (278, 3, &[2]),
        ],
        &samples,
    );
    let decoded = decode_tiff(&rgb16, &LIMITS).expect("16-bit RGB");
    assert_eq!(
        decoded.colour,
        Colour::Rgb8((0u16..24).map(|i| ((i * 2731) >> 8) as u8).collect())
    );
    assert_eq!(decoded.alpha, None);
}

#[test]
fn a_gif_pixel_beyond_its_colour_table_is_broken() {
    // Screen 2 x 1 with a 2-colour table; the frame's second pixel is colour 3.
    let mut gif = b"GIF89a\x02\x00\x01\x00\x80\x00\x00".to_vec();
    gif.extend([0, 0, 0, 255, 255, 255]);
    gif.extend(b",\x00\x00\x00\x00\x02\x00\x01\x00\x00");
    gif.extend([0x02, 0x02, 0xC4, 0x0A, 0x00, b';']);
    match decode_gif(&gif, &LIMITS) {
        Err(PictureError::Broken(detail)) => {
            assert!(detail.contains("beyond its colour table"), "{detail}")
        }
        other => panic!("{other:?}"),
    }
}
