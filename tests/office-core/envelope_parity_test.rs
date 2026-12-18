use std::path::{Path, PathBuf};

use office_core::profile::Warning;
use office_core::testkit::{one_shape_pptx, preset_sp};
use office_core::{
    ConvertOptions, DocProfile, OfficeError, OfficeFormat, UnsupportedCode, convert, profile,
};

fn collect_files(root: &Path, wanted: &str, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(root)
        .unwrap_or_else(|error| panic!("read {}: {error}", root.display()))
        .map(|entry| entry.expect("read directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_files(&path, wanted, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == wanted)
        {
            files.push(path);
        }
    }
}

fn mapped_reason_code(error: &OfficeError) -> UnsupportedCode {
    mapped_reason_code_for(OfficeFormat::Docx, error)
}

fn mapped_reason_code_for(format: OfficeFormat, error: &OfficeError) -> UnsupportedCode {
    DocProfile::from_error(format, error)
        .reasons
        .first()
        .expect("production error mapping must emit one reason")
        .code
}

fn profiled_verdict(bytes: &[u8]) -> DocProfile {
    profiled_verdict_for(bytes, OfficeFormat::Docx)
}

fn profiled_verdict_for(bytes: &[u8], format: OfficeFormat) -> DocProfile {
    match profile(bytes, format) {
        Ok(profile) => profile,
        Err(error) => DocProfile::from_error(format, &error),
    }
}

/// The `effect_omitted` warnings of a profile or a conversion, as sorted
/// `detail` strings.
fn effect_details<'a>(warnings: impl Iterator<Item = &'a Warning>) -> Vec<String> {
    let mut details: Vec<String> = warnings
        .filter(|warning| warning.code == "effect_omitted")
        .map(|warning| warning.detail.clone())
        .collect();
    details.sort();
    details
}

#[test]
fn production_error_mapping_covers_every_office_error_variant() {
    for (error, expected) in [
        (
            OfficeError::Unsupported {
                code: UnsupportedCode::MissingGlyph,
                detail: "unsupported".into(),
            },
            UnsupportedCode::MissingGlyph,
        ),
        (
            OfficeError::Invalid("invalid".into()),
            UnsupportedCode::InvalidFile,
        ),
        (
            OfficeError::Font("font".into()),
            UnsupportedCode::UnknownElement,
        ),
        (
            OfficeError::Internal("internal".into()),
            UnsupportedCode::InvalidFile,
        ),
    ] {
        assert_eq!(mapped_reason_code(&error), expected, "{error:?}");
    }
}

#[test]
fn invalid_container_profile_and_convert_use_the_same_mapped_reason() {
    let bytes = b"not a DOCX package";
    let predicted = profiled_verdict(bytes);
    let converted = convert(bytes, OfficeFormat::Docx, &ConvertOptions::default())
        .expect_err("invalid bytes must not convert");

    assert!(!predicted.supported);
    assert_eq!(predicted.reasons[0].code, mapped_reason_code(&converted));
}

#[test]
fn profile_and_convert_agree_for_every_committed_docx_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    collect_files(&root.join("tests/fixtures/corpus/docx"), "docx", &mut files);
    collect_files(&root.join("tests/fixtures/samples"), "docx", &mut files);
    files.sort();
    assert!(!files.is_empty(), "DOCX parity sweep found no fixtures");

    for path in files {
        let bytes =
            std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let predicted = profiled_verdict(&bytes);
        let converted = convert(&bytes, OfficeFormat::Docx, &ConvertOptions::default());

        assert_eq!(
            predicted.supported,
            converted.is_ok(),
            "profile/convert support mismatch for {}: reasons={:?}, convert={:?}",
            path.display(),
            predicted.reasons,
            converted.as_ref().err()
        );
        if let Err(error) = converted {
            let first = predicted.reasons.first().unwrap_or_else(|| {
                panic!(
                    "{} conversion failed with {error:?} but profile had no reason",
                    path.display(),
                )
            });
            assert_eq!(
                first.code,
                mapped_reason_code(&error),
                "first profile reason differs from mapped convert code for {}: reasons={:?}, convert_error={error:?}",
                path.display(),
                predicted.reasons
            );
        }
    }
}

/// DK-20: every committed PowerPoint file gets the same verdict, first reason
/// and `effect_omitted` warnings from `profile()` and `convert()`.
#[test]
fn profile_and_convert_agree_for_every_committed_pptx_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    collect_files(&root.join("tests/fixtures/corpus/pptx"), "pptx", &mut files);
    collect_files(&root.join("tests/fixtures/samples"), "pptx", &mut files);
    collect_files(
        &root.join("tests/fixtures/office-probes"),
        "pptx",
        &mut files,
    );
    files.sort();
    assert!(!files.is_empty(), "PPTX parity sweep found no fixtures");

    for path in files {
        let bytes =
            std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let predicted = profiled_verdict_for(&bytes, OfficeFormat::Pptx);
        let converted = convert(&bytes, OfficeFormat::Pptx, &ConvertOptions::default());

        assert_eq!(
            predicted.supported,
            converted.is_ok(),
            "profile/convert support mismatch for {}: reasons={:?}, convert={:?}",
            path.display(),
            predicted.reasons,
            converted.as_ref().err()
        );
        match converted {
            Ok(output) => assert_eq!(
                effect_details(predicted.warnings.iter()),
                effect_details(output.warnings.iter()),
                "effect_omitted warnings differ for {}",
                path.display()
            ),
            Err(error) => {
                let first = predicted.reasons.first().unwrap_or_else(|| {
                    panic!(
                        "{} conversion failed with {error:?} but profile had no reason",
                        path.display(),
                    )
                });
                assert_eq!(
                    first.code,
                    mapped_reason_code_for(OfficeFormat::Pptx, &error),
                    "first profile reason differs from mapped convert code for {}: reasons={:?}, convert_error={error:?}",
                    path.display(),
                    predicted.reasons
                );
            }
        }
    }
}

/// DK-20: a soft effect is left out with the same `effect_omitted` warning
/// from `profile()` and `convert()`, whether the shape or its theme style
/// asks for it, on shapes and on pictures.
#[test]
fn effect_omitted_is_the_same_warning_in_profile_and_convert() {
    let shadow = r#"<a:solidFill><a:srgbClr val="4472C4"/></a:solidFill><a:effectLst><a:outerShdw blurRad="40000" dist="23000" dir="5400000"><a:srgbClr val="000000"/></a:outerShdw></a:effectLst>"#;
    let style = r#"<p:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="1"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="3"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style>"#;
    let picture = r#"<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture 3"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm><a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom><a:effectLst><a:glow rad="63500"><a:srgbClr val="FFC000"/></a:glow></a:effectLst></p:spPr></p:pic>"#;
    let area = (1_270_000, 1_270_000, 1_270_000, 1_270_000);
    for (case, shapes) in [
        (
            "shape effect",
            preset_sp(2, "ellipse", area, shadow, "", "Hi"),
        ),
        ("theme effect", preset_sp(2, "rect", area, "", style, "")),
        ("picture effect", picture.to_string()),
    ] {
        let bytes = one_shape_pptx(&shapes);
        let predicted = profile(&bytes, OfficeFormat::Pptx).expect("profile");
        assert!(predicted.supported, "{case}: {:?}", predicted.reasons);
        let output = convert(&bytes, OfficeFormat::Pptx, &ConvertOptions::default())
            .unwrap_or_else(|error| panic!("{case}: {error:?}"));
        let profiled = effect_details(predicted.warnings.iter());
        assert_eq!(profiled.len(), 1, "{case}: {profiled:?}");
        assert_eq!(profiled, effect_details(output.warnings.iter()), "{case}");
    }
}
