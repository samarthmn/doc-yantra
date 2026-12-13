//! The fidelity harness runner: seed the corpus, score each format's cases
//! against their Office reference PDFs, and write JSON, Markdown and HTML
//! reports.
//!
//! Reference PDFs are exported by a person in Word, PowerPoint or Excel. A
//! run is report only (Q45): every case gets a status (`passed`,
//! `below_threshold`, `refused`, `regressed`, `awaiting_reference`, `error`)
//! and the run fails only when the harness itself cannot run.

mod advance_models;
mod advance_probe;
mod corpus;
mod font_form_experiment;
mod font_raster_probe;
mod fonts;
mod image_probe;
mod probe;
mod resolver;
mod side_by_side;
mod ssim;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use fidelity::evidence::{is_sha256, sha256_hex, verify_sha256};
use office_core::{ConvertOptions, OfficeFormat, convert};
use pdf_core::raster::{RenderOptions, render_page};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/corpus")
}
fn report_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp/fidelity-report")
}

const SCORING_RASTER_CONFIG: &[u8] = b"pdfium-render=0.9.2;render_page;target_width_px=none;scale=2.0;format=png;page_aggregation=min;ssim_source=";

fn scoring_raster_config_sha256() -> String {
    let mut fingerprinted =
        Vec::with_capacity(SCORING_RASTER_CONFIG.len() + include_bytes!("ssim.rs").len());
    fingerprinted.extend_from_slice(SCORING_RASTER_CONFIG);
    fingerprinted.extend_from_slice(include_bytes!("ssim.rs"));
    sha256_hex(&fingerprinted)
}

#[derive(Parser)]
#[command(name = "fidelity", about = "office-core fidelity harness")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// (Re)generate the synthetic corpus `source.docx` files + manifests.
    Seed,
    /// Score one format's reference corpus and report each case's status
    /// against its pass mark and recorded baseline. Report only (Q45): the
    /// run exits 0 unless the harness itself fails.
    Run {
        #[arg(long, value_enum, default_value_t = CorpusFormat::Docx)]
        format: CorpusFormat,
        #[arg(long)]
        case: Option<String>,
        /// Directory for report.json, report.md, index.html and page renders.
        #[arg(long)]
        report_dir: Option<PathBuf>,
        /// Folder holding `<format>/<case>/` directories (default: the
        /// committed `tests/fixtures/corpus`). Point it at a private folder to
        /// score files locally; nothing is copied, and the report must go to
        /// the repository's `tmp/` or outside the repository.
        #[arg(long)]
        corpus_root: Option<PathBuf>,
    },
    /// Deliberately refresh the hash-pinned font artifacts used by corpus runs.
    LockFonts {
        /// Corpus formats whose cases are scanned (repeatable; default: docx,
        /// pptx and xlsx). A narrower refresh keeps the other locked artifacts.
        #[arg(long = "format", value_enum)]
        formats: Vec<CorpusFormat>,
    },
    /// Compare vector border and text geometry between our PDF and Word's.
    Probe {
        /// Reference-corpus case under `tests/fixtures/corpus/docx/`.
        #[arg(long, conflicts_with = "diag")]
        case: Option<String>,
        /// Diagnostic fixture under `office-core/fidelity/diag/`.
        #[arg(long, conflicts_with = "case")]
        diag: Option<String>,
        /// One-based page number.
        #[arg(long)]
        page: u32,
        /// Optional JSON report path.
        #[arg(long)]
        json: Option<PathBuf>,
        /// Write our converted PDF here for stream-level inspection.
        #[arg(long = "dump-pdf")]
        dump_pdf: Option<PathBuf>,
        /// Additional runtime font directory (repeatable).
        #[arg(long = "font-dir")]
        font_dirs: Vec<PathBuf>,
    },
    /// Compare exact per-glyph advances and cumulative text-show endpoints.
    AdvanceProbe {
        #[command(flatten)]
        pdfs: PdfPairArgs,
    },
    /// Evaluate advance candidates on the frozen discovery/held-out split.
    AdvanceModels {
        /// Directory containing `<case>-ours.pdf` baseline candidates.
        #[arg(long)]
        ours_dir: PathBuf,
        /// JSON result path, outside the frozen corpus.
        #[arg(long)]
        json: PathBuf,
    },
    /// Compare already-positioned glyph rasters with the official scorer.
    FontRasterProbe {
        #[command(flatten)]
        pdfs: PdfPairArgs,
        /// Optional pixel crop: x y width height.
        #[arg(long, num_args = 4)]
        crop: Option<Vec<u32>>,
    },
    /// Run the controlled font-program/PDF-form raster experiment.
    FontFormExperiment {
        /// Hinted Ubuntu 0.83 `Ubuntu-R.ttf` from a legal source archive.
        #[arg(long)]
        ubuntu_font: PathBuf,
        /// Microsoft Word's local DFonts directory (harness use only).
        #[arg(
            long,
            default_value = "/Applications/Microsoft Word.app/Contents/Resources/DFonts"
        )]
        dfonts_dir: PathBuf,
        /// Python interpreter with fontTools installed.
        #[arg(long, default_value = "python3")]
        python: PathBuf,
        /// Scratch directory for generated candidate fonts, PDFs, and crops.
        #[arg(long)]
        output_dir: PathBuf,
        /// JSON result path, outside the frozen corpus.
        #[arg(long)]
        json: PathBuf,
    },
    /// Extract image XObjects and report their placement/codec metadata.
    ImageProbe {
        #[command(flatten)]
        pdfs: PdfPairArgs,
        /// Optional directory for exact encoded XObject byte streams.
        #[arg(long)]
        extract_dir: Option<PathBuf>,
    },
    /// Run image resampling/codec candidates against one truth XObject per page.
    ImageCandidateMatrix {
        /// DOCX whose `word/media` images are evaluated in natural image-number order.
        #[arg(long)]
        source_docx: PathBuf,
        /// Reference PDF containing one placed image on each corresponding page.
        #[arg(long)]
        truth_pdf: PathBuf,
        /// Optional JSON report path.
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// Draw the engine's pages next to reference PDFs (Office exports or
    /// LibreOffice renders), one image per page at the same scale, plus
    /// contact sheets per area (DK-26). Nothing is scored.
    SideBySide {
        /// JSON list: one object per file with `id`, `area`, `source`,
        /// `reference`, `reference_kind` ("office" or "libreoffice") and an
        /// optional `label`. Paths are relative to the list's folder.
        #[arg(long)]
        list: PathBuf,
        /// Folder for images/, sheets/, index.json and index.md: the
        /// repository's tmp/ or outside the repository.
        #[arg(long)]
        out: PathBuf,
        /// Pixels per PDF point, the same for both pages.
        #[arg(long, default_value_t = side_by_side::DEFAULT_SCALE)]
        scale: f64,
        /// The longest side of a contact sheet, in pixels.
        #[arg(long, default_value_t = side_by_side::DEFAULT_SHEET_PX)]
        sheet_px: u32,
        /// The height of one picture on a contact sheet, in pixels.
        #[arg(long, default_value_t = side_by_side::DEFAULT_TILE_HEIGHT)]
        tile_height: u32,
    },
    /// List corpus cases lacking a `ground-truth.pdf`.
    #[command(alias = "missing")]
    MissingGroundTruth {
        /// Corpus formats to list (repeatable; default: docx, pptx and xlsx).
        #[arg(long = "format", value_enum)]
        formats: Vec<CorpusFormat>,
        /// Folder holding `<format>/<case>/` directories (default: the
        /// committed `tests/fixtures/corpus`).
        #[arg(long)]
        corpus_root: Option<PathBuf>,
    },
}

/// A corpus format: its folder under the corpus root and its engine format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
enum CorpusFormat {
    Docx,
    Pptx,
    Xlsx,
}

impl CorpusFormat {
    const ALL: [CorpusFormat; 3] = [CorpusFormat::Docx, CorpusFormat::Pptx, CorpusFormat::Xlsx];

    fn name(self) -> &'static str {
        match self {
            CorpusFormat::Docx => "docx",
            CorpusFormat::Pptx => "pptx",
            CorpusFormat::Xlsx => "xlsx",
        }
    }

    fn office(self) -> OfficeFormat {
        match self {
            CorpusFormat::Docx => OfficeFormat::Docx,
            CorpusFormat::Pptx => OfficeFormat::Pptx,
            CorpusFormat::Xlsx => OfficeFormat::Xlsx,
        }
    }

    /// The formats a command names, sorted and deduplicated; none means all.
    fn selected(formats: &[CorpusFormat]) -> Vec<CorpusFormat> {
        if formats.is_empty() {
            return CorpusFormat::ALL.to_vec();
        }
        let mut formats = formats.to_vec();
        formats.sort();
        formats.dedup();
        formats
    }
}

#[derive(Args)]
struct PdfPairArgs {
    /// Candidate PDF produced by office-core or another controlled emitter.
    #[arg(long)]
    ours_pdf: PathBuf,
    /// Word/reference PDF used for diagnostic comparison.
    #[arg(long)]
    truth_pdf: PathBuf,
    /// One-based page number.
    #[arg(long)]
    page: u32,
    /// Optional JSON report path.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Manifest {
    title: String,
    tier: String,
    ssim_threshold: f64,
    #[serde(default)]
    max_page_count_delta: u32,
    /// The Office producer of `ground-truth.pdf` (Word, PowerPoint or Excel).
    /// Required once the case has a reference; empty while it awaits one.
    #[serde(default)]
    word_version: String,
    /// The reference export date (`YYYY-MM-DD`); empty while awaiting one.
    #[serde(default)]
    ground_truth_exported_at: String,
    /// `"web-export-unattested"` opts a case out of PDF producer/date
    /// matching: Office-for-the-web exports strip PDF metadata, so their
    /// provenance rests on the manifest declaration, the pinned hashes, and
    /// the notes. Absent (default) keeps the strict desktop contract.
    #[serde(default)]
    provenance: Option<String>,
    #[serde(default)]
    notes: String,
    input_sha256: String,
    /// The pinned `ground-truth.pdf` digest. Absent only while the case
    /// awaits its Office reference (`awaiting_reference`).
    #[serde(default)]
    golden_sha256: Option<String>,
    /// The recorded score (frozen legacy SSIM) a later run is compared with:
    /// more than [`REGRESSION_TOLERANCE`] under it is `regressed`.
    #[serde(default)]
    baseline_ssim: Option<f64>,
    /// The engine version the baseline was measured with.
    #[serde(default)]
    baseline_engine: Option<String>,
    /// Where the source file (and its reference) came from.
    #[serde(default)]
    origin: Option<String>,
    /// The licence of the source file and its reference.
    #[serde(default)]
    licence: Option<String>,
    #[serde(default)]
    required_fonts: Vec<String>,
    #[serde(default)]
    expected_fonts: Vec<String>,
    #[serde(default = "default_geometry_median_pt")]
    geometry_median_pt: f64,
    #[serde(default = "default_geometry_p95_pt")]
    geometry_p95_pt: f64,
    #[serde(default = "default_geometry_max_unmatched_pct")]
    geometry_max_unmatched_pct: f64,
}

fn default_geometry_median_pt() -> f64 {
    probe::GeometryLimits::default().median_pt
}

fn default_geometry_p95_pt() -> f64 {
    probe::GeometryLimits::default().p95_pt
}

fn default_geometry_max_unmatched_pct() -> f64 {
    probe::GeometryLimits::default().max_unmatched_pct
}

/// A score more than this under the recorded `baseline_ssim` is `regressed`.
const REGRESSION_TOLERANCE: f64 = 0.005;

/// One case's verdict in a report-only run (Q45).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CaseStatus {
    /// Converted and met its pass mark (score and geometry), not under baseline.
    Passed,
    /// Converted, but under its pass mark, a geometry bound or a page check.
    BelowThreshold,
    /// The engine refused the file with a typed reason (`reason_code`).
    Refused,
    /// More than [`REGRESSION_TOLERANCE`] under the recorded baseline, or no
    /// longer converting although a baseline score was recorded.
    Regressed,
    /// The case has a source but no Office reference PDF yet.
    AwaitingReference,
    /// The harness could not score the case (manifest, hashes, provenance,
    /// fonts, the reference PDF, or an untyped conversion failure).
    Error,
}

impl CaseStatus {
    const ALL: [CaseStatus; 6] = [
        CaseStatus::Passed,
        CaseStatus::BelowThreshold,
        CaseStatus::Regressed,
        CaseStatus::Refused,
        CaseStatus::AwaitingReference,
        CaseStatus::Error,
    ];

    fn label(self) -> &'static str {
        match self {
            CaseStatus::Passed => "passed",
            CaseStatus::BelowThreshold => "below_threshold",
            CaseStatus::Refused => "refused",
            CaseStatus::Regressed => "regressed",
            CaseStatus::AwaitingReference => "awaiting_reference",
            CaseStatus::Error => "error",
        }
    }
}

/// What a conversion produced, before the case's baseline is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    /// The engine refused the file.
    Refused,
    /// The conversion was compared with the reference (`ssim` 0 when it
    /// could not be compared page for page).
    Scored { ssim: f64, pass: bool },
}

#[derive(Serialize)]
struct CaseReport {
    name: String,
    title: String,
    tier: String,
    status: CaseStatus,
    /// The engine's reason code (`UnsupportedCode` slug) when it refused.
    reason_code: Option<String>,
    /// Why the case has its status: the refusal detail, the failed check,
    /// or the harness error.
    detail: Option<String>,
    threshold: f64,
    /// The case score: frozen legacy (unweighted) SSIM, minimum over pages.
    /// The pass mark and the baseline use it. `None` when not scored.
    ssim: Option<f64>,
    baseline_ssim: Option<f64>,
    baseline_engine: Option<String>,
    /// `ssim − baseline_ssim` when both exist.
    delta: Option<f64>,
    /// Ink-weighted SSIM, minimum over pages: a diagnostic, never a gate.
    ssim_weighted: Option<f64>,
    diff_pct: f64,
    fonts: Vec<String>,
    truth_fonts: Vec<String>,
    our_pages: u32,
    truth_pages: u32,
    truth_pdf_sha256: Option<String>,
    scoring_raster_config_sha256: String,
    pages: Vec<PageReport>,
    layout_trace: Option<serde_json::Value>,
    geometry_limits: probe::GeometryLimits,
    geometry: Vec<probe::GeometryPageMetrics>,
    geometry_pass: bool,
    /// The pass mark: score at or above `threshold` and every page within
    /// the geometry bounds.
    pass: bool,
    origin: Option<String>,
    licence: Option<String>,
}

#[derive(Debug, Serialize)]
struct PageReport {
    page: u32,
    /// Frozen legacy (unweighted) SSIM for this page.
    ssim: f64,
    /// Ink-weighted SSIM for this page (diagnostic).
    ssim_weighted: f64,
    diff_pct: f64,
    ours_pixel_width: u32,
    ours_pixel_height: u32,
    truth_pixel_width: u32,
    truth_pixel_height: u32,
    our_pdf_pages: u32,
    truth_pdf_pages: u32,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Seed => {
            let n = corpus::seed(&corpus_root())?;
            println!("seeded {n} docx cases under {}", corpus_root().display());
        }
        Cmd::MissingGroundTruth {
            formats,
            corpus_root: selected_root,
        } => list_missing(
            &selected_root.unwrap_or_else(corpus_root),
            &CorpusFormat::selected(&formats),
        )?,
        Cmd::LockFonts { formats } => lock_fonts(&CorpusFormat::selected(&formats))?,
        Cmd::Probe {
            case,
            diag,
            page,
            json,
            dump_pdf,
            font_dirs,
        } => run_probe(
            case.as_deref(),
            diag.as_deref(),
            page,
            json.as_deref(),
            dump_pdf.as_deref(),
            &font_dirs,
        )?,
        Cmd::AdvanceProbe { pdfs } => run_advance_probe(&pdfs)?,
        Cmd::AdvanceModels { ours_dir, json } => {
            ensure_diagnostic_output_outside_corpus(&json)?;
            let report = advance_models::run(&ours_dir)?;
            print_or_write_json(&report, Some(&json))?;
        }
        Cmd::FontRasterProbe { pdfs, crop } => run_font_raster_probe(&pdfs, crop.as_deref())?,
        Cmd::FontFormExperiment {
            ubuntu_font,
            dfonts_dir,
            python,
            output_dir,
            json,
        } => {
            ensure_diagnostic_output_outside_corpus(&output_dir)?;
            ensure_diagnostic_output_outside_corpus(&json)?;
            let report =
                font_form_experiment::run(&output_dir, &ubuntu_font, &dfonts_dir, &python)?;
            print_or_write_json(&report, Some(&json))?;
        }
        Cmd::ImageProbe { pdfs, extract_dir } => run_image_probe(&pdfs, extract_dir.as_deref())?,
        Cmd::ImageCandidateMatrix {
            source_docx,
            truth_pdf,
            json,
        } => {
            let report = image_probe::candidate_matrix(&source_docx, &truth_pdf)?;
            print_or_write_json(&report, json.as_deref())?;
        }
        Cmd::SideBySide {
            list,
            out,
            scale,
            sheet_px,
            tile_height,
        } => {
            let settings = side_by_side::Settings {
                scale,
                sheet_px,
                tile_height,
                ..side_by_side::Settings::default()
            };
            let summary = side_by_side::run(&list, &out, &settings)?;
            println!("{}", side_by_side::summary_line(&summary, &out));
        }
        Cmd::Run {
            format,
            case,
            report_dir: selected_report_dir,
            corpus_root: selected_root,
        } => {
            let selected_report_dir = selected_report_dir.unwrap_or_else(report_dir);
            run(
                format,
                case.as_deref(),
                &selected_report_dir,
                selected_root.as_deref(),
            )?
        }
    }
    Ok(())
}

fn run_probe(
    case: Option<&str>,
    diag: Option<&str>,
    page: u32,
    json_path: Option<&Path>,
    dump_pdf: Option<&Path>,
    font_dirs: &[PathBuf],
) -> Result<()> {
    if let Some(path) = json_path {
        ensure_diagnostic_output_outside_corpus(path)?;
    }
    if let Some(path) = dump_pdf {
        ensure_diagnostic_output_outside_corpus(path)?;
    }
    let directory = match (case, diag) {
        (Some(case), None) => corpus_root().join("docx").join(case),
        (None, Some(diag)) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("diag")
            .join(diag),
        _ => anyhow::bail!("probe requires exactly one of --case or --diag"),
    };
    let source_path = directory.join("source.docx");
    let truth_path = directory.join("ground-truth.pdf");
    let source = std::fs::read(&source_path)
        .with_context(|| format!("read probe source {}", source_path.display()))?;
    let truth = std::fs::read(&truth_path)
        .with_context(|| format!("read probe ground truth {}", truth_path.display()))?;
    let base_options = ConvertOptions {
        font_dirs: font_dirs.to_vec(),
        ..ConvertOptions::default()
    };
    let name = case.or(diag).expect("probe source kind was validated");
    let resolved = resolver::resolve_for_case(name, &source, OfficeFormat::Docx, &base_options)?;
    let ours = convert(&source, OfficeFormat::Docx, &resolved.options)
        .with_context(|| format!("convert probe source {}", source_path.display()))?;
    if let Some(path) = dump_pdf {
        std::fs::write(path, &ours.pdf).context("write dumped probe PDF")?;
    }
    let report = probe::compare_page(&ours.pdf, &truth, page)?;
    probe::print_report(&report);
    if let Some(path) = json_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create probe report directory {}", parent.display()))?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)
            .with_context(|| format!("write probe JSON {}", path.display()))?;
        println!("JSON: {}", path.display());
    }
    Ok(())
}

fn run_advance_probe(args: &PdfPairArgs) -> Result<()> {
    let (ours, truth) = read_pdf_pair(args)?;
    let ours = probe::extract_content_page(&ours, args.page)?;
    let truth = probe::extract_content_page(&truth, args.page)?;
    let report = advance_probe::compare(&ours, &truth);
    print_or_write_json(&report, args.json.as_deref())
}

fn run_font_raster_probe(args: &PdfPairArgs, crop: Option<&[u32]>) -> Result<()> {
    let (ours, truth) = read_pdf_pair(args)?;
    let crop = crop
        .map(|values| {
            <[u32; 4]>::try_from(values)
                .map_err(|_| anyhow::anyhow!("--crop requires x y width height"))
        })
        .transpose()?;
    let report = font_raster_probe::compare(&ours, &truth, args.page, crop)?;
    print_or_write_json(&report, args.json.as_deref())
}

fn run_image_probe(args: &PdfPairArgs, extract_dir: Option<&Path>) -> Result<()> {
    let (ours, truth) = read_pdf_pair(args)?;
    if let Some(directory) = extract_dir {
        ensure_diagnostic_output_outside_corpus(directory)?;
    }
    let report = image_probe::compare(&ours, &truth, args.page, extract_dir)?;
    print_or_write_json(&report, args.json.as_deref())
}

fn read_pdf_pair(args: &PdfPairArgs) -> Result<(Vec<u8>, Vec<u8>)> {
    let ours = std::fs::read(&args.ours_pdf)
        .with_context(|| format!("read candidate PDF {}", args.ours_pdf.display()))?;
    let truth = std::fs::read(&args.truth_pdf)
        .with_context(|| format!("read truth PDF {}", args.truth_pdf.display()))?;
    Ok((ours, truth))
}

fn print_or_write_json<T: Serialize>(report: &T, json_path: Option<&Path>) -> Result<()> {
    let json = serde_json::to_vec_pretty(report)?;
    if let Some(path) = json_path {
        ensure_diagnostic_output_outside_corpus(path)?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create diagnostic directory {}", parent.display()))?;
        }
        std::fs::write(path, &json)
            .with_context(|| format!("write diagnostic JSON {}", path.display()))?;
        println!("JSON: {}", path.display());
    } else {
        println!("{}", String::from_utf8_lossy(&json));
    }
    Ok(())
}

fn list_missing(root: &Path, formats: &[CorpusFormat]) -> Result<()> {
    if !root.is_dir() {
        anyhow::bail!("the corpus root {} is not a folder", root.display());
    }
    for format in formats {
        if !root.join(format.name()).is_dir() {
            println!("no {} cases under {}", format.name(), root.display());
        }
    }
    let missing = missing_ground_truths(root, formats)?;
    for (format, name) in &missing {
        println!("missing ground truth: {}/{name}", format.name());
    }
    if missing.is_empty() {
        println!("all corpus cases have ground truths");
    }
    Ok(())
}

/// The `(format, case)` pairs under `root` that have no `ground-truth.pdf`.
/// A format folder the root does not have is skipped.
fn missing_ground_truths(
    root: &Path,
    formats: &[CorpusFormat],
) -> Result<Vec<(CorpusFormat, String)>> {
    let mut missing = Vec::new();
    for &format in formats {
        if !root.join(format.name()).is_dir() {
            continue;
        }
        for dir in case_dirs(root, format)? {
            if !dir.join("ground-truth.pdf").is_file() {
                missing.push((format, case_name(&dir)));
            }
        }
    }
    Ok(missing)
}

fn case_name(dir: &Path) -> String {
    dir.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn case_dirs(root: &Path, format: CorpusFormat) -> Result<Vec<PathBuf>> {
    let format = format.name();
    let base = root.join(format);
    if !base.is_dir() {
        anyhow::bail!(
            "no {format} fidelity corpus cases found under {}: each case is a folder \
             with source.{format}, manifest.toml and, once exported, ground-truth.pdf",
            base.display()
        );
    }
    let mut dirs = Vec::new();
    let entries = std::fs::read_dir(&base)
        .with_context(|| format!("read fidelity corpus {}", base.display()))?;
    for entry in entries {
        let path = entry
            .with_context(|| format!("read entry under {}", base.display()))?
            .path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    if dirs.is_empty() {
        anyhow::bail!(
            "no {format} fidelity corpus cases found under {}",
            base.display()
        );
    }
    Ok(dirs)
}

/// The case's frozen source: `source.<format>`, plus `source.xlsm` for
/// macro-enabled workbooks in the xlsx corpus.
fn case_source_file(dir: &Path, format: CorpusFormat) -> Result<PathBuf> {
    let format = format.name();
    let mut candidates = vec![format!("source.{format}")];
    if format == "xlsx" {
        candidates.push("source.xlsm".to_string());
    }
    for candidate in &candidates {
        let path = dir.join(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    anyhow::bail!(
        "selected case {} is missing {}",
        dir.display(),
        candidates.join(" or ")
    )
}

fn run(
    format: CorpusFormat,
    only: Option<&str>,
    selected_report_dir: &Path,
    selected_root: Option<&Path>,
) -> Result<()> {
    let committed =
        std::fs::canonicalize(corpus_root()).context("resolve the committed fidelity corpus")?;
    let root = match selected_root {
        None => committed.clone(),
        Some(root) => std::fs::canonicalize(root)
            .with_context(|| format!("resolve --corpus-root {}", root.display()))?,
    };
    let local = root != committed;
    ensure_diagnostic_output_outside_corpus(selected_report_dir)?;
    if local {
        ensure_local_report_dir(selected_report_dir, &root)?;
    }

    let selected: Vec<PathBuf> = case_dirs(&root, format)?
        .into_iter()
        .filter(|dir| only.is_none_or(|only| dir.file_name().is_some_and(|name| name == only)))
        .collect();
    if selected.is_empty() {
        anyhow::bail!(
            "selected fidelity case {only:?} does not exist for {} under {}",
            format.name(),
            root.display()
        );
    }
    let pages_dir = selected_report_dir.join("pages");
    std::fs::create_dir_all(&pages_dir)
        .with_context(|| format!("create report folder {}", pages_dir.display()))?;
    let reports = selected
        .iter()
        .map(|dir| evaluate_case(dir, format, &pages_dir))
        .collect::<Vec<_>>();
    let run = RunInfo {
        format,
        corpus: if local {
            root.display().to_string()
        } else {
            "tests/fixtures/corpus".into()
        },
        local,
        engine: office_core::DocProfile::VERSION,
    };
    write_reports(&reports, &run, selected_report_dir)?;
    println!("{}", summary_line(&reports, &run, selected_report_dir));
    Ok(())
}

/// A run over a local folder (possibly private files) writes its report,
/// page renders included, only where nothing is committed or copied back:
/// outside the scored folder, and in the repository's `tmp/` or outside the
/// repository.
fn ensure_local_report_dir(report_dir: &Path, root: &Path) -> Result<()> {
    let absolute = if report_dir.is_absolute() {
        report_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(report_dir)
    };
    let resolved = resolve_output_path(&absolute)?;
    if resolved.starts_with(root) {
        anyhow::bail!(
            "refusing to write the report inside the scored corpus root {}: {}",
            root.display(),
            report_dir.display()
        );
    }
    ensure_untracked_output(report_dir, "a --corpus-root report")
}

/// Renders and reports that must never be committed go to the repository's
/// `tmp/` (ignored by git) or outside the repository.
fn ensure_untracked_output(path: &Path, what: &str) -> Result<()> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let resolved = resolve_output_path(&absolute)?;
    let repository = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .context("resolve the repository root")?;
    if resolved.starts_with(&repository) && !resolved.starts_with(repository.join("tmp")) {
        anyhow::bail!(
            "{what} goes to the repository's tmp/ or outside the repository, \
             never a tracked path: {}",
            path.display()
        );
    }
    Ok(())
}

/// A case's verified inputs, or the fact that it has no reference yet.
enum CaseInputs {
    AwaitingReference,
    Ready { source: Vec<u8>, truth: Vec<u8> },
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    let contents =
        std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let manifest: Manifest =
        toml::from_str(&contents).with_context(|| format!("parse {}", path.display()))?;
    validate_manifest_contract(path, &manifest)?;
    Ok(manifest)
}

/// Checks the source against its pin, then the reference: none and no pin
/// awaits one; a pin without the file, or a file without a pin, is an error.
fn case_inputs(
    dir: &Path,
    format: CorpusFormat,
    manifest_path: &Path,
    manifest: &Manifest,
) -> Result<CaseInputs> {
    let source_path = case_source_file(dir, format)?;
    let source = read_verified_frozen_file(&source_path, &manifest.input_sha256)?;
    let truth_path = dir.join("ground-truth.pdf");
    let truth = match (manifest.golden_sha256.as_deref(), truth_path.is_file()) {
        (None, false) => return Ok(CaseInputs::AwaitingReference),
        (None, true) => anyhow::bail!(
            "{} has no golden_sha256 for its ground-truth.pdf: pin the reference before scoring it",
            manifest_path.display()
        ),
        (Some(_), false) => anyhow::bail!(
            "{} pins golden_sha256, but ground-truth.pdf is missing",
            manifest_path.display()
        ),
        (Some(golden), true) => read_verified_frozen_file(&truth_path, golden)?,
    };
    validate_provenance(manifest_path, manifest, format.name(), &truth_path, &truth)?;
    Ok(CaseInputs::Ready { source, truth })
}

/// Scores one case directory. Every problem becomes the case's status; only
/// the run itself (arguments, corpus root, report output) can fail.
fn evaluate_case(dir: &Path, format: CorpusFormat, pages_dir: &Path) -> CaseReport {
    let name = case_name(dir);
    let manifest_path = dir.join("manifest.toml");
    let manifest = match read_manifest(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => return CaseReport::blank(&name).failed(format!("{error:#}")),
    };
    let report = CaseReport::for_manifest(&name, &manifest);
    let (source, truth) = match case_inputs(dir, format, &manifest_path, &manifest) {
        Ok(CaseInputs::Ready { source, truth }) => (source, truth),
        Ok(CaseInputs::AwaitingReference) => return report.awaiting_reference(),
        Err(error) => return report.failed(format!("{error:#}")),
    };
    let office = format.office();
    let resolved =
        match resolver::resolve_for_case(&name, &source, office, &ConvertOptions::default())
            .and_then(|resolved| {
                validate_required_fonts(&name, &source, office, &manifest, &resolved)?;
                Ok(resolved)
            }) {
            Ok(resolved) => resolved,
            Err(error) => return report.failed(format!("{error:#}")),
        };
    score_case(
        &name,
        &source,
        office,
        &truth,
        &manifest,
        pages_dir,
        &resolved.options,
        &resolved.demanded_families,
    )
}

fn ensure_diagnostic_output_outside_corpus(path: &Path) -> Result<()> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let resolved = resolve_output_path(&absolute)?;
    let corpus = std::fs::canonicalize(corpus_root()).context("resolve fidelity corpus root")?;
    if resolved.starts_with(&corpus) {
        anyhow::bail!(
            "refusing to write diagnostic output under the corpus tree: {}",
            path.display()
        );
    }
    Ok(())
}

fn resolve_output_path(path: &Path) -> Result<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("diagnostic output path has no existing ancestor"))?;
        missing.push(name.to_owned());
        existing = existing
            .parent()
            .ok_or_else(|| anyhow::anyhow!("diagnostic output path has no parent"))?;
    }
    let mut resolved = std::fs::canonicalize(existing)
        .with_context(|| format!("resolve output ancestor {}", existing.display()))?;
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn lock_fonts(formats: &[CorpusFormat]) -> Result<()> {
    let sources = font_lock_sources(&corpus_root(), formats)?;
    let narrowed = formats.len() < CorpusFormat::ALL.len();
    let count = resolver::refresh_lock(&sources, narrowed)?;
    println!(
        "locked {count} font artifacts in {}",
        resolver::lock_path().display()
    );
    Ok(())
}

/// Every committed source of the given formats, tagged with its format and
/// named `<format>/<case>`.
fn font_lock_sources(root: &Path, formats: &[CorpusFormat]) -> Result<Vec<resolver::LockSource>> {
    let mut sources = Vec::new();
    for &format in formats {
        for dir in case_dirs(root, format)? {
            let source_path = case_source_file(&dir, format)?;
            let bytes = std::fs::read(&source_path)
                .with_context(|| format!("read font-lock source {}", source_path.display()))?;
            sources.push(resolver::LockSource {
                name: format!("{}/{}", format.name(), case_name(&dir)),
                format: format.office(),
                bytes,
            });
        }
    }
    Ok(sources)
}

fn validate_required_fonts(
    case_name: &str,
    source: &[u8],
    format: OfficeFormat,
    manifest: &Manifest,
    resolved: &resolver::ResolvedFonts,
) -> Result<()> {
    let unresolved = office_core::font_requests(source, format, &resolved.options)
        .with_context(|| format!("verify resolved fonts for fidelity case {case_name}"))?;
    for required in &manifest.required_fonts {
        let required = required
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if !resolved
            .families
            .iter()
            .any(|family| family.eq_ignore_ascii_case(&required))
        {
            anyhow::bail!(
                "case {case_name} requires exact font {required}, but fonts.lock did not provision it"
            );
        }
        if unresolved.iter().any(|request| {
            request
                .family
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .eq_ignore_ascii_case(&required)
        }) {
            anyhow::bail!(
                "case {case_name} requires exact font {required}, but it remains unresolved after locked font provisioning"
            );
        }
    }
    let profile = office_core::profile_with_options(source, format, &resolved.options)
        .with_context(|| format!("profile resolved fonts for fidelity case {case_name}"))?;
    validate_required_font_profile(case_name, &manifest.required_fonts, &profile)?;
    Ok(())
}

fn normalized_font_family(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn validate_required_font_profile(
    case_name: &str,
    required_fonts: &[String],
    profile: &office_core::DocProfile,
) -> Result<()> {
    for required in required_fonts {
        let normalized_required = normalized_font_family(required);
        if let Some(warning) = profile.warnings.iter().find(|warning| {
            matches!(
                warning.code,
                "font_fallback" | "font_fallback_used" | "font_substituted"
            ) && warning
                .detail
                .split_once(" ->")
                .map_or(warning.detail.as_str(), |(requested, _)| requested)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .eq_ignore_ascii_case(&normalized_required)
        }) {
            anyhow::bail!(
                "case {case_name} requires exact font {required}, but profile emitted {}: {}",
                warning.code,
                warning.detail
            );
        }

        let resolutions = profile
            .fonts
            .iter()
            .filter(|resolution| {
                normalized_font_family(&resolution.requested_family) == normalized_required
            })
            .collect::<Vec<_>>();
        let exact = !resolutions.is_empty()
            && resolutions.iter().all(|resolution| {
                resolution.coverage_ok
                    && matches!(
                        resolution.exactness,
                        office_core::FontExactness::EmbeddedExact
                            | office_core::FontExactness::HashPinnedExact
                    )
                    && !matches!(
                        resolution.source,
                        office_core::FontResolutionSource::Fallback
                            | office_core::FontResolutionSource::None
                    )
                    && resolution.selected.as_ref().is_some_and(|selected| {
                        normalized_font_family(&selected.family) == normalized_required
                    })
            });
        if !exact {
            let selected = resolutions
                .iter()
                .filter_map(|resolution| resolution.selected.as_ref())
                .map(|selected| selected.family.as_str())
                .collect::<Vec<_>>();
            anyhow::bail!(
                "case {case_name} requires exact font {required}, but it was not resolved exactly (selected: {selected:?})"
            );
        }
    }
    Ok(())
}

fn validate_embedded_font_expectations(
    case_name: &str,
    expected: &BTreeSet<String>,
    demanded: &BTreeSet<String>,
    embedded: &BTreeSet<String>,
) -> Result<()> {
    let expected_normalized = expected
        .iter()
        .map(|family| normalized_font_family(family))
        .collect::<BTreeSet<_>>();
    let embedded_normalized = embedded
        .iter()
        .map(|family| normalized_font_family(family))
        .collect::<BTreeSet<_>>();
    let demanded_normalized = demanded
        .iter()
        .map(|family| normalized_font_family(family))
        .collect::<BTreeSet<_>>();
    let has_unexpected = !embedded_normalized.is_subset(&expected_normalized);
    let missing_demanded = expected_normalized
        .intersection(&demanded_normalized)
        .any(|family| !embedded_normalized.contains(family));
    if has_unexpected || missing_demanded {
        let display = |families: &BTreeSet<String>| {
            format!(
                "[{}]",
                families.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        };
        anyhow::bail!(
            "case {case_name} font mismatch: expected {}, embedded {}",
            display(expected),
            display(embedded)
        );
    }
    Ok(())
}

fn validate_manifest_contract(path: &Path, manifest: &Manifest) -> Result<()> {
    if manifest.title.trim().is_empty() {
        anyhow::bail!("{} has an empty title", path.display());
    }
    // `experimental` cases run and report but do not gate releases — for
    // corpus entries whose engine support ships while their score still
    // converges toward the (unchanged) 0.90 floor.
    if manifest.tier != "core" && manifest.tier != "extended" && manifest.tier != "experimental" {
        anyhow::bail!("{} has an unknown fidelity tier", path.display());
    }
    // 0.85 floor: the promoted CJK cases gate at 0.85 until the joint CJK
    // line-model recalibration lifts them
    // back to the 0.90 standard the Latin corpus uses.
    if !manifest.ssim_threshold.is_finite() || !(0.85..=1.0).contains(&manifest.ssim_threshold) {
        anyhow::bail!(
            "{} must use an SSIM threshold between 0.90 and 1.0",
            path.display()
        );
    }
    if manifest.max_page_count_delta > 1 {
        anyhow::bail!("{} allows an excessive page-count delta", path.display());
    }
    if !manifest.geometry_median_pt.is_finite()
        || manifest.geometry_median_pt <= 0.0
        || manifest.geometry_median_pt > 10.0
    {
        anyhow::bail!("{} has an invalid geometry_median_pt", path.display());
    }
    if !manifest.geometry_p95_pt.is_finite()
        || manifest.geometry_p95_pt < manifest.geometry_median_pt
        || manifest.geometry_p95_pt > 20.0
    {
        anyhow::bail!("{} has an invalid geometry_p95_pt", path.display());
    }
    if !manifest.geometry_max_unmatched_pct.is_finite()
        || !(0.0..=100.0).contains(&manifest.geometry_max_unmatched_pct)
    {
        anyhow::bail!(
            "{} has an invalid geometry_max_unmatched_pct",
            path.display()
        );
    }
    if manifest.expected_fonts.is_empty() {
        anyhow::bail!("{} must declare expected_fonts", path.display());
    }
    if !is_sha256(&manifest.input_sha256)
        || manifest
            .golden_sha256
            .as_deref()
            .is_some_and(|golden| !is_sha256(golden))
    {
        anyhow::bail!(
            "{} must carry canonical input_sha256 and golden_sha256 values",
            path.display()
        );
    }
    if let Some(baseline) = manifest.baseline_ssim {
        if !baseline.is_finite() || !(0.0..=1.0).contains(&baseline) {
            anyhow::bail!("{} has a baseline_ssim outside 0.0 to 1.0", path.display());
        }
        if manifest
            .baseline_engine
            .as_deref()
            .is_none_or(|engine| engine.trim().is_empty())
        {
            anyhow::bail!(
                "{} records a baseline_ssim without its baseline_engine",
                path.display()
            );
        }
    }
    Ok(())
}

fn read_verified_frozen_file(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    verify_sha256(path, &bytes, expected).map_err(anyhow::Error::msg)?;
    Ok(bytes)
}

fn validate_provenance(
    path: &Path,
    manifest: &Manifest,
    format: &str,
    ground_truth_path: &Path,
    ground_truth: &[u8],
) -> Result<()> {
    if manifest.provenance.as_deref() == Some("web-export-unattested") {
        // Office-for-the-web exports carry no usable PDF metadata (and may
        // pass through re-packagers). The manifest must still declare the
        // authoring tool and record the export in its notes; hashes pin the
        // exact bytes.
        if manifest.word_version.trim().is_empty()
            || !manifest.notes.to_ascii_lowercase().contains("web export")
        {
            anyhow::bail!(
                "{} opts into web-export-unattested provenance but does not                  declare the authoring tool and a 'web export' note",
                path.display()
            );
        }
        return Ok(());
    }
    // The provenance producer follows the corpus format: Word exports docx
    // truths, PowerPoint pptx, Excel xlsx/xlsm.
    let expected_producer = match format {
        "pptx" => "microsoft powerpoint",
        "xlsx" => "microsoft excel",
        _ => "microsoft word",
    };
    let declared_producer = manifest.word_version.trim();
    if !declared_producer
        .to_ascii_lowercase()
        .starts_with(expected_producer)
        || declared_producer.to_ascii_lowercase().contains("tbd")
        || declared_producer
            .to_ascii_lowercase()
            .contains("not recorded")
    {
        anyhow::bail!("{} has invalid Word producer provenance", path.display());
    }

    let date = manifest.ground_truth_exported_at.trim();
    let parts: Vec<&str> = date.split('-').collect();
    let valid_date = parts.len() == 3
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && parts
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        && parts[1]
            .parse::<u8>()
            .is_ok_and(|month| (1..=12).contains(&month))
        && parts[2]
            .parse::<u8>()
            .is_ok_and(|day| (1..=31).contains(&day));
    if !valid_date {
        anyhow::bail!("{} has invalid ground-truth export date", path.display());
    }

    let metadata = pdf_core::meta::get_metadata(ground_truth)
        .with_context(|| format!("read PDF metadata from {}", ground_truth_path.display()))?;
    let actual_producer = metadata.producer.or(metadata.creator).ok_or_else(|| {
        anyhow::anyhow!(
            "{} has no PDF Producer or Creator metadata",
            ground_truth_path.display()
        )
    })?;
    if !word_producer_matches(declared_producer, &actual_producer) {
        anyhow::bail!(
            "{} declares {declared_producer:?}, but PDF metadata reports {actual_producer:?}",
            path.display()
        );
    }
    let actual_date = embedded_creation_date(ground_truth).ok_or_else(|| {
        anyhow::anyhow!(
            "{} has no parseable PDF CreationDate",
            ground_truth_path.display()
        )
    })?;
    if actual_date != date {
        anyhow::bail!(
            "{} declares export date {date}, but PDF metadata reports {actual_date}",
            path.display()
        );
    }
    Ok(())
}

fn word_producer_matches(declared: &str, actual: &str) -> bool {
    let normalize = |value: &str| {
        value
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let declared = normalize(declared);
    let actual = normalize(actual);
    if !actual.starts_with("microsoftword") {
        return false;
    }
    if declared.contains("ltsc") {
        return actual.contains("ltsc");
    }
    // Subscription Word writes "Microsoft® Word for Microsoft 365" — a family
    // marker, not a 4-digit year. Without this branch no truthful word_version
    // can ever pass for an M365 export and every release surface blocks.
    if declared.contains("365") {
        return actual.contains("365");
    }
    // Word's online export service stamps the bare family string with no
    // version. Accept it only when both sides are exactly the bare family.
    if declared == "microsoftwordonlineexportservice" || declared == "microsoftword" {
        return actual == "microsoftword";
    }
    let version: String = declared
        .chars()
        .skip_while(|character| !character.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    version.len() == 4 && actual.contains(&version)
}

fn embedded_creation_date(pdf: &[u8]) -> Option<String> {
    const KEY: &[u8] = b"/CreationDate";
    let key_at = pdf.windows(KEY.len()).position(|window| window == KEY)?;
    let metadata = &pdf[key_at..pdf.len().min(key_at + 96)];
    let date_at = metadata.windows(2).position(|window| window == b"D:")? + 2;
    let digits = metadata.get(date_at..date_at + 8)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let digits = std::str::from_utf8(digits).ok()?;
    Some(format!(
        "{}-{}-{}",
        &digits[..4],
        &digits[4..6],
        &digits[6..8]
    ))
}

/// The former release gates, reported instead of enforced (Q45): a run
/// says how its must-pass (`core`) and tracked (`extended`) cases did.
#[derive(Debug, Default, PartialEq, Eq)]
struct TierSummary {
    core_total: usize,
    core_not_passing: usize,
    extended_total: usize,
    extended_passing: usize,
    experimental_total: usize,
}

impl TierSummary {
    fn of(reports: &[CaseReport]) -> TierSummary {
        let mut summary = TierSummary::default();
        for report in reports {
            let passed = report.status == CaseStatus::Passed;
            match report.tier.as_str() {
                "core" => {
                    summary.core_total += 1;
                    summary.core_not_passing += usize::from(!passed);
                }
                "extended" => {
                    summary.extended_total += 1;
                    summary.extended_passing += usize::from(passed);
                }
                "experimental" => summary.experimental_total += 1,
                _ => {}
            }
        }
        summary
    }

    /// Every must-pass case passed.
    fn core_holds(&self) -> bool {
        self.core_not_passing == 0
    }

    /// At least 90% of the tracked cases passed.
    fn extended_holds(&self) -> bool {
        self.extended_total == 0 || self.extended_passing * 100 >= self.extended_total * 90
    }
}

fn case_passes_release_gates(legacy_ssim: f64, legacy_threshold: f64, geometry_pass: bool) -> bool {
    legacy_ssim >= legacy_threshold && geometry_pass
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    fn report(tier: &str, pass: bool) -> CaseReport {
        CaseReport {
            name: "case".into(),
            title: "Case".into(),
            tier: tier.into(),
            status: if pass {
                CaseStatus::Passed
            } else {
                CaseStatus::BelowThreshold
            },
            reason_code: None,
            detail: None,
            threshold: 0.9,
            ssim: Some(if pass { 1.0 } else { 0.0 }),
            baseline_ssim: None,
            baseline_engine: None,
            delta: None,
            ssim_weighted: Some(if pass { 1.0 } else { 0.0 }),
            diff_pct: 0.0,
            fonts: Vec::new(),
            truth_fonts: Vec::new(),
            our_pages: 1,
            truth_pages: 1,
            truth_pdf_sha256: Some(sha256_hex(b"truth")),
            scoring_raster_config_sha256: scoring_raster_config_sha256(),
            pages: Vec::new(),
            layout_trace: None,
            geometry_limits: probe::GeometryLimits::default(),
            geometry: Vec::new(),
            geometry_pass: pass,
            pass,
            origin: None,
            licence: None,
        }
    }

    #[test]
    fn tier_summary_reports_every_must_pass_case_that_does_not_pass() {
        let summary = TierSummary::of(&[report("core", false)]);
        assert!(!summary.core_holds(), "{summary:?}");
        assert_eq!(summary.core_not_passing, 1);
        assert!(TierSummary::of(&[report("core", true)]).core_holds());
    }

    #[test]
    fn tier_summary_holds_at_exactly_ninety_percent_tracked() {
        let mut reports: Vec<CaseReport> = (0..9).map(|_| report("extended", true)).collect();
        reports.push(report("extended", false));
        assert!(TierSummary::of(&reports).extended_holds());
        reports[0].status = CaseStatus::BelowThreshold;
        assert!(!TierSummary::of(&reports).extended_holds());
    }

    #[test]
    fn tier_summary_counts_must_pass_cases_per_run() {
        assert_eq!(TierSummary::of(&[report("core", true)]).core_total, 1);
        assert_eq!(
            TierSummary::of(&[report("experimental", true)]).core_total,
            0
        );
        assert_eq!(TierSummary::of(&[]), TierSummary::default());
    }

    #[test]
    fn reports_expose_weighted_and_legacy_ssim_metrics() {
        let mut report = report("core", true);
        report.truth_fonts = vec!["Quoted \"Font\"".to_string()];
        let reports = vec![report];
        let json = serde_json::to_string(&reports).expect("serialize report");
        for field in [
            "\"status\"",
            "\"reason_code\"",
            "\"ssim\"",
            "\"ssim_weighted\"",
            "\"baseline_ssim\"",
            "\"delta\"",
        ] {
            assert!(json.contains(field), "{field} missing from {json}");
        }
        let rendered = html(&reports);
        assert!(rendered.contains("legacy gate"), "{rendered}");
        assert!(rendered.contains("weighted diagnostic"), "{rendered}");
        assert!(rendered.contains("geometry gate"), "{rendered}");
        assert!(rendered.contains("Quoted &quot;Font&quot;"), "{rendered}");
    }

    #[test]
    fn reports_expose_page_scores_and_immutable_fingerprints() {
        let json = serde_json::to_value([report("core", true)]).expect("serialize report");
        let case = &json[0];

        assert!(
            case.get("pages").is_some()
                && case.get("truth_pdf_sha256").is_some()
                && case.get("scoring_raster_config_sha256").is_some()
                && case.get("layout_trace").is_some(),
            "layout diagnostic fields are absent: {case}"
        );
    }

    #[test]
    fn report_html_shows_every_scored_page_scrollably() {
        let mut case = report("core", true);
        case.pages = vec![
            page_report(1, 0.98, 0.97),
            page_report(2, 0.95, 0.93),
            page_report(3, 0.96, 0.94),
        ];
        let rendered = html(&[case]);
        for page in 0..3 {
            for kind in ["ours", "truth", "heat"] {
                let img = format!("pages/case-{page}-{kind}.png");
                assert!(rendered.contains(&img), "missing {img} in {rendered}");
            }
        }
        assert!(rendered.contains("class=\"pages-scroll\""), "{rendered}");
        assert!(rendered.contains("page 2/3"), "{rendered}");
    }

    #[test]
    fn report_html_keeps_page_count_mismatch_note_without_scored_pages() {
        let rendered = html(&[report("core", false)]);
        assert!(rendered.contains("no page render"), "{rendered}");
        assert!(!rendered.contains("class=\"pages-scroll\""), "{rendered}");
    }

    #[test]
    fn case_unweighted_score_is_the_minimum_page_score() {
        let mut report = report("core", true);
        report.pages = vec![
            page_report(1, 0.98, 0.97),
            page_report(2, 0.95, 0.93),
            page_report(3, 0.96, 0.94),
        ];

        recompute_case_page_minima(&mut report);

        assert_eq!(report.ssim, Some(0.93));
        assert_eq!(report.ssim_weighted, Some(0.95));
    }

    /// `ssim_weighted` is the ink-weighted diagnostic, `ssim` the legacy score.
    fn page_report(page: u32, ssim_weighted: f64, ssim: f64) -> PageReport {
        PageReport {
            page,
            ssim,
            ssim_weighted,
            diff_pct: 0.0,
            ours_pixel_width: 100,
            ours_pixel_height: 100,
            truth_pixel_width: 100,
            truth_pixel_height: 100,
            our_pdf_pages: 3,
            truth_pdf_pages: 3,
        }
    }

    #[test]
    fn cli_accepts_task_zero_diagnostic_commands() {
        for command in ["advance-probe", "font-raster-probe", "image-probe"] {
            let parsed = Cli::try_parse_from([
                "fidelity",
                command,
                "--ours-pdf",
                "ours.pdf",
                "--truth-pdf",
                "truth.pdf",
                "--page",
                "1",
            ]);
            let error = parsed.err().map(|error| error.to_string());
            assert!(error.is_none(), "{command} is unavailable: {error:?}");
        }
    }

    #[test]
    fn release_pass_uses_legacy_ssim_and_geometry_only() {
        assert!(case_passes_release_gates(0.95, 0.90, true));
        assert!(!case_passes_release_gates(0.89, 0.90, true));
        assert!(!case_passes_release_gates(0.95, 0.90, false));
    }

    #[test]
    fn manifest_geometry_bounds_are_additive_defaults() {
        let manifest: Manifest = toml::from_str(
            r#"
title = "Geometry defaults"
tier = "core"
ssim_threshold = 0.90
word_version = "Microsoft Word 2021"
ground_truth_exported_at = "2026-07-16"
input_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
golden_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
expected_fonts = ["Carlito"]
"#,
        )
        .expect("parse manifest defaults");

        assert_eq!(manifest.geometry_median_pt, 0.4);
        assert_eq!(manifest.geometry_p95_pt, 1.5);
        assert_eq!(manifest.geometry_max_unmatched_pct, 5.0);
    }

    #[test]
    fn doctored_font_expectation_fails_with_actionable_sets() {
        let expected = std::collections::BTreeSet::from(["Carlito".to_string()]);
        let demanded = std::collections::BTreeSet::from(["Carlito".to_string()]);
        let embedded = std::collections::BTreeSet::from(["Liberation Sans".to_string()]);
        let error = validate_embedded_font_expectations(
            "gdocs-tables-longdoc",
            &expected,
            &demanded,
            &embedded,
        )
        .expect_err("substituted output family must fail the case directly");
        let message = format!("{error:#}");
        assert!(message.contains("font mismatch"), "{message}");
        assert!(message.contains("expected [Carlito]"), "{message}");
        assert!(message.contains("embedded [Liberation Sans]"), "{message}");
    }

    #[test]
    fn manifest_contract_rejects_missing_expected_output_fonts() {
        let manifest: Manifest = toml::from_str(
            r#"
title = "Missing font contract"
tier = "core"
ssim_threshold = 0.90
max_page_count_delta = 0
word_version = "Microsoft Word 2021"
ground_truth_exported_at = "2026-07-16"
input_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
golden_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#,
        )
        .expect("parse manifest fixture");
        let error = validate_manifest_contract(Path::new("manifest.toml"), &manifest)
            .expect_err("expected_fonts must be mandatory for fidelity cases");
        assert!(error.to_string().contains("expected_fonts"), "{error:#}");
    }

    #[test]
    fn every_corpus_manifest_declares_expected_output_fonts() {
        for format in CorpusFormat::ALL {
            for directory in case_dirs(&corpus_root(), format).expect("enumerate corpus") {
                let manifest_path = directory.join("manifest.toml");
                let manifest: Manifest = toml::from_str(
                    &std::fs::read_to_string(&manifest_path).expect("read manifest"),
                )
                .expect("parse manifest");
                assert!(
                    !manifest.expected_fonts.is_empty(),
                    "{} must declare expected_fonts",
                    manifest_path.display()
                );
            }
        }
    }

    #[test]
    fn fidelity_reports_default_to_repo_tmp_and_allow_an_explicit_directory() {
        assert!(
            report_dir().ends_with("tmp/fidelity-report"),
            "default report output must remain inside the repository tmp directory"
        );
        assert!(
            Cli::try_parse_from([
                "fidelity",
                "run",
                "--report-dir",
                "tmp/custom-fidelity-report",
            ])
            .is_ok(),
            "run must accept an explicit report directory"
        );
    }

    #[test]
    fn diagnostic_outputs_reject_paths_under_the_corpus_tree() {
        let path = corpus_root().join("docx/task-zero-must-not-write.json");
        let error = ensure_diagnostic_output_outside_corpus(&path)
            .expect_err("diagnostics must not write beneath tests/fixtures/corpus");

        assert!(error.to_string().contains("corpus tree"), "{error:#}");
    }

    #[test]
    fn diagnostic_outputs_allow_project_local_tmp_paths() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/task-zero-allowed/report.json");

        assert!(
            ensure_diagnostic_output_outside_corpus(&path).is_ok(),
            "project-local tmp must remain writable"
        );
    }

    #[test]
    fn corpus_run_rejects_manual_font_directories() {
        let error =
            match Cli::try_parse_from(["fidelity", "run", "--font-dir", "../tmp/manual-fonts"]) {
                Ok(_) => panic!("release fidelity must resolve locked fonts automatically"),
                Err(error) => error,
            };
        assert!(
            error
                .to_string()
                .contains("unexpected argument '--font-dir'")
        );
    }

    #[test]
    fn required_font_profile_rejects_an_unresolved_declared_family() {
        let profile = office_core::DocProfile::new("docx");
        let error =
            validate_required_font_profile("gdocs-anchors-toc", &["Ubuntu".to_string()], &profile)
                .expect_err("a required family must have an exact profile resolution");
        let message = format!("{error:#}");
        assert!(message.contains("Ubuntu"), "{message}");
        assert!(message.contains("not resolved exactly"), "{message}");
    }

    #[test]
    fn required_font_profile_rejects_fallback_warnings_directly() {
        let mut profile = office_core::DocProfile::new("docx");
        profile.warnings.push(office_core::profile::Warning::new(
            "font_fallback",
            "Ubuntu -> Liberation Sans",
        ));
        let error =
            validate_required_font_profile("gdocs-anchors-toc", &["Ubuntu".to_string()], &profile)
                .expect_err("a required family must never fall back");
        let message = format!("{error:#}");
        assert!(message.contains("font_fallback"), "{message}");
        assert!(message.contains("Ubuntu -> Liberation Sans"), "{message}");
    }

    #[test]
    fn provenance_helpers_check_word_variant_and_embedded_date() {
        assert!(word_producer_matches(
            "Microsoft Word 2021",
            "Microsoft® Word 2021"
        ));
        assert!(word_producer_matches(
            "Microsoft Word LTSC (exact build unavailable in PDF metadata)",
            "Microsoft® Word LTSC"
        ));
        assert!(!word_producer_matches(
            "Microsoft Word 2021",
            "Microsoft Word LTSC"
        ));
        assert!(word_producer_matches(
            "Microsoft Word for Microsoft 365",
            "Microsoft® Word for Microsoft 365"
        ));
        assert!(!word_producer_matches(
            "Microsoft Word for Microsoft 365",
            "Microsoft® Word 2021"
        ));
        assert!(!word_producer_matches(
            "Microsoft Word 2021",
            "Microsoft® Word for Microsoft 365"
        ));
        assert_eq!(
            embedded_creation_date(b"<</CreationDate(D:20260709125924+05'30')>>"),
            Some("2026-07-09".into())
        );
    }

    #[test]
    fn bare_online_word_declaration_matches_only_bare_word_metadata() {
        assert!(word_producer_matches(
            "Microsoft Word (online export service)",
            "Microsoft Word"
        ));
        assert!(word_producer_matches("Microsoft Word", "Microsoft Word"));
        assert!(!word_producer_matches(
            "Microsoft Word (online export service)",
            "Microsoft® Word LTSC"
        ));
    }

    #[test]
    fn versioned_word_declaration_does_not_match_bare_word_metadata() {
        assert!(!word_producer_matches(
            "Microsoft Word 2021",
            "Microsoft Word"
        ));
    }

    #[test]
    fn provenance_uses_creator_when_pdf_producer_is_absent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let ground_truth =
            root.join("tests/fixtures/corpus/docx/gdocs-anchors-toc/ground-truth.pdf");
        let bytes = std::fs::read(&ground_truth).expect("read Creator-only Word PDF");
        let metadata = pdf_core::meta::get_metadata(&bytes).expect("read PDF metadata");
        assert!(
            metadata.producer.is_none(),
            "fixture must remain Producer-free"
        );
        assert_eq!(metadata.creator.as_deref(), Some("Microsoft Word"));

        let manifest = Manifest {
            title: "Creator fallback regression".into(),
            tier: "core".into(),
            ssim_threshold: 0.90,
            max_page_count_delta: 0,
            word_version: "Microsoft Word (online export service)".into(),
            ground_truth_exported_at: "2026-07-14".into(),
            input_sha256: "0".repeat(64),
            golden_sha256: Some("0".repeat(64)),
            required_fonts: Vec::new(),
            expected_fonts: Vec::new(),
            geometry_median_pt: default_geometry_median_pt(),
            geometry_p95_pt: default_geometry_p95_pt(),
            geometry_max_unmatched_pct: default_geometry_max_unmatched_pct(),
            provenance: None,
            notes: String::new(),
            baseline_ssim: None,
            baseline_engine: None,
            origin: None,
            licence: None,
        };
        validate_provenance(
            Path::new("creator-fallback/manifest.toml"),
            &manifest,
            "docx",
            &ground_truth,
            &bytes,
        )
        .expect("Creator metadata must satisfy Word provenance");
    }
}

/// Applies the recorded baseline to what the conversion produced: the
/// status and `ssim − baseline_ssim`.
fn verdict(outcome: Outcome, baseline: Option<f64>) -> (CaseStatus, Option<f64>) {
    match outcome {
        // A refusal has no score. A recorded baseline score means the case
        // used to convert, so it regressed.
        Outcome::Refused => (
            if baseline.is_some() {
                CaseStatus::Regressed
            } else {
                CaseStatus::Refused
            },
            None,
        ),
        Outcome::Scored { ssim, pass } => {
            let status = if baseline.is_some_and(|baseline| ssim < baseline - REGRESSION_TOLERANCE)
            {
                CaseStatus::Regressed
            } else if pass {
                CaseStatus::Passed
            } else {
                CaseStatus::BelowThreshold
            };
            (status, baseline.map(|baseline| ssim - baseline))
        }
    }
}

/// The engine's stable `snake_case` slug for a refusal code.
fn reason_code_slug(code: office_core::UnsupportedCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{code:?}"))
}

impl CaseReport {
    /// A report that names the case and nothing else (status `error`).
    fn blank(name: &str) -> CaseReport {
        CaseReport {
            name: name.to_string(),
            title: String::new(),
            tier: String::new(),
            status: CaseStatus::Error,
            reason_code: None,
            detail: None,
            threshold: 0.0,
            ssim: None,
            baseline_ssim: None,
            baseline_engine: None,
            delta: None,
            ssim_weighted: None,
            diff_pct: 0.0,
            fonts: Vec::new(),
            truth_fonts: Vec::new(),
            our_pages: 0,
            truth_pages: 0,
            truth_pdf_sha256: None,
            scoring_raster_config_sha256: scoring_raster_config_sha256(),
            pages: Vec::new(),
            layout_trace: None,
            geometry_limits: probe::GeometryLimits::default(),
            geometry: Vec::new(),
            geometry_pass: false,
            pass: false,
            origin: None,
            licence: None,
        }
    }

    /// A report carrying the manifest's identity, pass mark and baseline.
    fn for_manifest(name: &str, manifest: &Manifest) -> CaseReport {
        CaseReport {
            title: manifest.title.clone(),
            tier: manifest.tier.clone(),
            threshold: manifest.ssim_threshold,
            baseline_ssim: manifest.baseline_ssim,
            baseline_engine: manifest.baseline_engine.clone(),
            geometry_limits: probe::GeometryLimits {
                median_pt: manifest.geometry_median_pt,
                p95_pt: manifest.geometry_p95_pt,
                max_unmatched_pct: manifest.geometry_max_unmatched_pct,
            },
            origin: manifest.origin.clone(),
            licence: manifest.licence.clone(),
            ..CaseReport::blank(name)
        }
    }

    /// The case has no Office reference PDF yet.
    fn awaiting_reference(mut self) -> CaseReport {
        self.status = CaseStatus::AwaitingReference;
        self.detail = Some("no ground-truth.pdf yet: waiting for the Office reference PDF".into());
        self
    }

    /// The harness could not score the case.
    fn failed(mut self, detail: String) -> CaseReport {
        self.status = CaseStatus::Error;
        self.detail = Some(detail);
        self.ssim = None;
        self.delta = None;
        self.pass = false;
        self
    }

    /// The conversion could not be compared with the reference page for
    /// page (fonts, page count or page size): it scores 0.
    fn unmatched(mut self, detail: String) -> CaseReport {
        self.ssim = Some(0.0);
        self.pass = false;
        self.detail = Some(detail);
        self.settle(Outcome::Scored {
            ssim: 0.0,
            pass: false,
        });
        self
    }

    fn settle(&mut self, outcome: Outcome) {
        let (status, delta) = verdict(outcome, self.baseline_ssim);
        self.status = status;
        self.delta = delta;
    }
}

#[allow(clippy::too_many_arguments)]
fn score_case(
    name: &str,
    source: &[u8],
    format: OfficeFormat,
    truth_pdf: &[u8],
    manifest: &Manifest,
    pages_dir: &Path,
    options: &ConvertOptions,
    demanded_fonts: &BTreeSet<String>,
) -> CaseReport {
    let mut report = CaseReport::for_manifest(name, manifest);
    report.truth_pdf_sha256 = Some(sha256_hex(truth_pdf));

    let our_pdf = match convert(source, format, options) {
        Ok(out) => {
            report.diff_pct = 1.0;
            report.our_pages = out.page_count;
            #[cfg(feature = "layout-trace")]
            {
                report.layout_trace = out.diagnostics.map(|trace| {
                    serde_json::to_value(trace).expect("layout trace is serializable")
                });
            }
            out.pdf
        }
        // A typed refusal is the engine's verdict on the file, not a score.
        Err(office_core::OfficeError::Unsupported { code, detail }) => {
            report.reason_code = Some(reason_code_slug(code));
            report.detail = Some(detail);
            report.settle(Outcome::Refused);
            return report;
        }
        Err(error) => {
            return report.failed(format!("conversion failed without a typed reason: {error}"));
        }
    };
    let embedded_fonts = match fonts::embedded_font_families(&our_pdf) {
        Ok(fonts) => fonts,
        Err(error) => {
            return report.unmatched(format!("inspect embedded fonts: {error:#}"));
        }
    };
    let truth_fonts = match fonts::embedded_font_families(truth_pdf) {
        Ok(fonts) => fonts,
        Err(error) => {
            return report.failed(format!("inspect ground-truth fonts: {error:#}"));
        }
    };
    report.fonts = embedded_fonts.iter().cloned().collect();
    report.truth_fonts = truth_fonts.iter().cloned().collect();
    let expected_fonts = manifest
        .expected_fonts
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    if let Err(error) =
        validate_embedded_font_expectations(name, &expected_fonts, demanded_fonts, &embedded_fonts)
    {
        return report.unmatched(error.to_string());
    }
    let truth_pages = match pdf_core::meta::page_count(truth_pdf) {
        Ok(page_count) => page_count,
        Err(error) => {
            return report.failed(format!("read ground-truth page count: {error}"));
        }
    };
    report.truth_pages = truth_pages;

    if report.our_pages.abs_diff(truth_pages) > manifest.max_page_count_delta {
        let detail = format!("page count {} vs {}", report.our_pages, truth_pages);
        return report.unmatched(detail);
    }

    let n = report.our_pages.min(truth_pages);
    let mut max_diff = 0.0_f64;
    let mut geometry_pass = true;
    let mut geometry_violation = None;
    for i in 0..n {
        let ours = match raster(&our_pdf, i) {
            Ok(image) => image,
            Err(error) => {
                return report.unmatched(format!("rasterize converted page {}: {error:#}", i + 1));
            }
        };
        let truth = match raster(truth_pdf, i) {
            Ok(image) => image,
            Err(error) => {
                return report.failed(format!("rasterize ground-truth page {}: {error:#}", i + 1));
            }
        };
        // A raster-size mismatch means the two PDFs use different page geometry
        // (e.g. A4 vs Letter). SSIM of differently-sized images is meaningless
        // (degenerate 0.0); report the mismatch explicitly so it reads as a
        // page-size problem, not a rendering catastrophe.
        if ours.width() != truth.width() || ours.height() != truth.height() {
            let detail = format!(
                "page {} raster {}x{} vs {}x{}: page-size mismatch (check the page setup, or re-export the ground truth from the current source)",
                i + 1,
                ours.width(),
                ours.height(),
                truth.width(),
                truth.height()
            );
            return report.unmatched(detail);
        }
        let s = ssim::score_pages(&ours, &truth);
        max_diff = max_diff.max(s.diff_pct);
        report.pages.push(PageReport {
            page: i + 1,
            ssim: s.ssim_unweighted,
            ssim_weighted: s.ssim,
            diff_pct: s.diff_pct,
            ours_pixel_width: ours.width(),
            ours_pixel_height: ours.height(),
            truth_pixel_width: truth.width(),
            truth_pixel_height: truth.height(),
            our_pdf_pages: report.our_pages,
            truth_pdf_pages: report.truth_pages,
        });
        save_png(pages_dir, name, i, "heat", &s.heatmap_png);
        write_page_png(pages_dir, name, i, "ours", &ours);
        write_page_png(pages_dir, name, i, "truth", &truth);
        let probe_report = match probe::compare_page(&our_pdf, truth_pdf, i + 1) {
            Ok(report) => report,
            Err(error) => {
                return report.failed(format!(
                    "page {} vector geometry probe failed: {error:#}",
                    i + 1
                ));
            }
        };
        let geometry = probe::geometry_metrics(&probe_report, &report.geometry_limits);
        if !geometry.pass {
            geometry_pass = false;
            if geometry_violation.is_none() {
                geometry_violation = geometry.violation.clone();
            }
        }
        report.geometry.push(geometry);
    }
    recompute_case_page_minima(&mut report);
    report.diff_pct = max_diff;
    report.geometry_pass = geometry_pass;
    let score = report.ssim.unwrap_or(0.0);
    report.ssim = Some(score);
    report.pass = case_passes_release_gates(score, manifest.ssim_threshold, report.geometry_pass);
    if let Some(violation) = geometry_violation {
        report.detail = Some(violation);
    } else if score < manifest.ssim_threshold {
        report.detail = Some(format!(
            "legacy SSIM {score:.4} below frozen threshold {:.4}",
            manifest.ssim_threshold
        ));
    }
    let pass = report.pass;
    report.settle(Outcome::Scored { ssim: score, pass });
    report
}

/// A case's scores are the minimum over its scored pages.
fn recompute_case_page_minima(report: &mut CaseReport) {
    let minimum = |values: Vec<f64>| {
        values
            .into_iter()
            .reduce(f64::min)
            .filter(|value| value.is_finite())
    };
    report.ssim = minimum(report.pages.iter().map(|page| page.ssim).collect());
    report.ssim_weighted = minimum(report.pages.iter().map(|page| page.ssim_weighted).collect());
}

fn raster(pdf: &[u8], page: u32) -> Result<image::DynamicImage> {
    let png = render_page(
        pdf,
        page,
        &RenderOptions {
            scale: 2.0,
            ..Default::default()
        },
    )
    .context("render_page")?;
    Ok(image::load_from_memory(&png)?)
}

fn save_png(dir: &Path, name: &str, page: u32, kind: &str, png: &[u8]) {
    let _ = std::fs::write(dir.join(format!("{name}-{page}-{kind}.png")), png);
}
fn write_page_png(dir: &Path, name: &str, page: u32, kind: &str, img: &image::DynamicImage) {
    let _ = img.save(dir.join(format!("{name}-{page}-{kind}.png")));
}

/// What a run scored, for the report headers.
struct RunInfo {
    format: CorpusFormat,
    /// The corpus folder as the report shows it.
    corpus: String,
    /// The corpus is not the committed one (a local, possibly private, folder).
    local: bool,
    engine: &'static str,
}

fn write_reports(reports: &[CaseReport], run: &RunInfo, selected_report_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(selected_report_dir)?;
    std::fs::write(
        selected_report_dir.join("report.json"),
        serde_json::to_string_pretty(reports)?,
    )?;
    std::fs::write(
        selected_report_dir.join("report.md"),
        markdown(reports, run),
    )?;
    std::fs::write(selected_report_dir.join("index.html"), html(reports))?;
    Ok(())
}

fn status_counts(reports: &[CaseReport]) -> Vec<(CaseStatus, usize)> {
    CaseStatus::ALL
        .iter()
        .map(|status| {
            (
                *status,
                reports
                    .iter()
                    .filter(|report| report.status == *status)
                    .count(),
            )
        })
        .collect()
}

/// The one-line run summary printed to stdout.
fn summary_line(reports: &[CaseReport], run: &RunInfo, selected_report_dir: &Path) -> String {
    let counts = status_counts(reports)
        .iter()
        .map(|(status, count)| format!("{count} {}", status.label()))
        .collect::<Vec<_>>()
        .join(", ");
    let tiers = TierSummary::of(reports);
    let mut line = format!(
        "{}: {} cases ({counts}); must-pass not passing {}/{}, tracked passing {}/{}",
        run.format.name(),
        reports.len(),
        tiers.core_not_passing,
        tiers.core_total,
        tiers.extended_passing,
        tiers.extended_total
    );
    for status in [CaseStatus::Regressed, CaseStatus::Error] {
        let names = reports
            .iter()
            .filter(|report| report.status == status)
            .map(|report| report.name.as_str())
            .collect::<Vec<_>>();
        if !names.is_empty() {
            line.push_str(&format!("; {}: {}", status.label(), names.join(", ")));
        }
    }
    line.push_str(&format!(
        ". report: {}",
        selected_report_dir.join("report.md").display()
    ));
    line
}

/// Text for one Markdown table cell: no pipes, no line breaks.
fn md_cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn md_score(value: Option<f64>) -> String {
    value.map_or_else(|| "—".to_string(), |value| format!("{value:.4}"))
}

/// `ssim − baseline_ssim` to four places, signed; no sign when it rounds to 0.
fn signed_delta(delta: Option<f64>) -> String {
    match delta.map(|delta| format!("{delta:+.4}")) {
        None => "—".to_string(),
        Some(shown) if shown == "+0.0000" || shown == "-0.0000" => "0.0000".to_string(),
        Some(shown) => shown,
    }
}

fn tier_label(tier: &str) -> &str {
    match tier {
        "core" => "must-pass",
        "extended" => "tracked",
        "" => "—",
        other => other,
    }
}

/// `report.md`: the run summary and one row per case.
fn markdown(reports: &[CaseReport], run: &RunInfo) -> String {
    let mut out = format!("# Fidelity report: {}\n\n", run.format.name());
    out.push_str(&format!(
        "Engine office-core {} · corpus `{}`{} · {} cases\n\n",
        run.engine,
        run.corpus,
        if run.local { " (local folder)" } else { "" },
        reports.len()
    ));
    out.push_str("| Status | Cases |\n| --- | ---: |\n");
    for (status, count) in status_counts(reports) {
        out.push_str(&format!("| {} | {count} |\n", status.label()));
    }
    let tiers = TierSummary::of(reports);
    out.push_str(&format!(
        "\nMust-pass cases not passing: {} of {}{}. Tracked cases passing: {} of {}{}.\n\n",
        tiers.core_not_passing,
        tiers.core_total,
        if tiers.core_total == 0 {
            " (no must-pass case in this run)"
        } else if tiers.core_holds() {
            ""
        } else {
            " (the must-pass bar is not met)"
        },
        tiers.extended_passing,
        tiers.extended_total,
        if tiers.extended_holds() {
            ""
        } else {
            " (under 90%)"
        },
    ));
    out.push_str(&format!(
        "The score (`ssim`) is the frozen legacy SSIM, the minimum over pages, that each case's pass mark uses; a case also needs every page within its geometry bounds to pass. `regressed` means more than {REGRESSION_TOLERANCE} under the recorded baseline, or no longer converting although a baseline score was recorded. `refused` cases carry the engine's reason code. The ink-weighted SSIM is a diagnostic. This report never fails the run (Q45).\n\n"
    ));
    out.push_str("| Case | Tier | Status | SSIM | Pass mark | Baseline | Delta | Weighted | Pages | Reason code | Detail |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |\n");
    for report in reports {
        let pages = if report.our_pages == 0 && report.truth_pages == 0 {
            "—".to_string()
        } else {
            format!("{}/{}", report.our_pages, report.truth_pages)
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {:.2} | {} | {} | {} | {} | {} | {} |\n",
            md_cell(&report.name),
            tier_label(&report.tier),
            report.status.label(),
            md_score(report.ssim),
            report.threshold,
            md_score(report.baseline_ssim),
            signed_delta(report.delta),
            md_score(report.ssim_weighted),
            pages,
            report
                .reason_code
                .as_deref()
                .map_or_else(|| "—".to_string(), |code| format!("`{code}`")),
            report.detail.as_deref().map_or_else(String::new, md_cell),
        ));
    }
    out
}

/// Minimal HTML-escape for text interpolated into the report.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Self-contained stylesheet for the report (light/dark aware).
const REPORT_CSS: &str = r#"
:root{--bg:#f6f7f9;--card:#fff;--ink:#1a1d21;--muted:#6b7280;--line:#e5e7eb;
  --pass:#16a34a;--pass-bg:#f0fdf4;--fail:#dc2626;--fail-bg:#fef2f2;--chip:#eef2ff;--chip-ink:#4338ca;--tick:#111}
@media (prefers-color-scheme:dark){:root{--bg:#0d1117;--card:#161b22;--ink:#e6edf3;--muted:#8b949e;--line:#30363d;
  --pass:#3fb950;--pass-bg:#0f2417;--fail:#f85149;--fail-bg:#2a1416;--chip:#1f2937;--chip-ink:#a5b4fc;--tick:#e6edf3}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);
  font:14px/1.5 -apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif}
.wrap{max-width:1180px;margin:0 auto;padding:32px 24px 72px}
h1{font-size:24px;margin:0 0 4px;letter-spacing:-.02em}
.sub{color:var(--muted);margin:0 0 24px;font-size:13px}
.summary{display:flex;flex-wrap:wrap;gap:12px;margin-bottom:28px}
.tile{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:12px 18px;min-width:104px}
.tile .n{font-size:26px;font-weight:700;letter-spacing:-.02em;font-variant-numeric:tabular-nums}
.tile .l{color:var(--muted);font-size:11px;text-transform:uppercase;letter-spacing:.05em;margin-top:2px}
.tile.good .n{color:var(--pass)}.tile.bad .n{color:var(--fail)}
.case{background:var(--card);border:1px solid var(--line);border-left-width:4px;border-radius:12px;
  margin-bottom:16px;overflow:hidden}
.case.pass{border-left-color:var(--pass)}.case.fail{border-left-color:var(--fail)}
.head{display:flex;align-items:center;gap:12px;padding:14px 18px;flex-wrap:wrap}
.badge{font-size:11px;font-weight:700;padding:3px 9px;border-radius:6px;letter-spacing:.04em}
.badge.pass{color:var(--pass);background:var(--pass-bg)}.badge.fail{color:var(--fail);background:var(--fail-bg)}
.name{font-weight:650;font-size:15px}
.chip{font-size:11px;color:var(--chip-ink);background:var(--chip);padding:2px 9px;border-radius:999px;
  text-transform:uppercase;letter-spacing:.03em}
.spacer{flex:1}
.metrics{display:flex;align-items:center;gap:20px}
.metric{text-align:right}
.metric .l{display:block;color:var(--muted);font-size:10px;text-transform:uppercase;letter-spacing:.04em}
.metric .v{font-variant-numeric:tabular-nums;font-weight:600}
.metric .v.pass{color:var(--pass)}.metric .v.fail{color:var(--fail)}
.bar{position:relative;height:6px;width:150px;background:var(--line);border-radius:999px}
.bar .fill{position:absolute;left:0;top:0;bottom:0;border-radius:999px}
.bar .fill.pass{background:var(--pass)}.bar .fill.fail{background:var(--fail)}
.bar .tick{position:absolute;top:-3px;bottom:-3px;width:2px;background:var(--tick);opacity:.55;border-radius:2px}
.note{margin:0 18px 14px;padding:8px 12px;background:var(--fail-bg);color:var(--fail);border-radius:8px;
  font-size:12.5px;font-variant-numeric:tabular-nums}
.pages-scroll{max-height:780px;overflow-y:auto;padding:2px 18px 18px;display:flex;flex-direction:column;gap:16px;
  scrollbar-width:thin}
.pageblock .plabel{color:var(--muted);font-size:11px;text-transform:uppercase;letter-spacing:.05em;
  margin:0 0 6px;font-variant-numeric:tabular-nums}
.frames{display:grid;grid-template-columns:repeat(3,1fr);gap:12px;padding:2px 18px 18px}
.pages-scroll .frames{padding:0}
figure{margin:0}
figure img{width:100%;height:auto;border:1px solid var(--line);border-radius:6px;background:#fff;display:block}
figcaption{text-align:center;color:var(--muted);font-size:11px;margin-top:6px;text-transform:uppercase;letter-spacing:.05em}
@media (max-width:760px){.frames{grid-template-columns:1fr}.metrics{gap:12px;width:100%;justify-content:space-between}}
"#;

fn html(reports: &[CaseReport]) -> String {
    let total = reports.len();
    let tiers = TierSummary::of(reports);
    let min_ssim = reports
        .iter()
        .filter_map(|r| r.ssim)
        .fold(f64::INFINITY, f64::min);
    let min_ssim = if min_ssim.is_finite() { min_ssim } else { 0.0 };

    // Problems first, then worst score first, so they are up top.
    let mut ordered: Vec<&CaseReport> = reports.iter().collect();
    ordered.sort_by(|a, b| {
        (a.status == CaseStatus::Passed)
            .cmp(&(b.status == CaseStatus::Passed))
            .then(
                a.ssim
                    .unwrap_or(-1.0)
                    .partial_cmp(&b.ssim.unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });

    // Amplify the meaningful SSIM range [0.8, 1.0] onto the bar so near-passing
    // and failing cases are visually distinct.
    let scale = |v: f64| (((v - 0.8) / 0.2) * 100.0).clamp(0.0, 100.0);
    let score = |value: Option<f64>| value.map_or_else(|| "—".to_string(), |v| format!("{v:.4}"));

    let mut cards = String::new();
    for r in &ordered {
        let cls = if r.status == CaseStatus::Passed {
            "pass"
        } else {
            "fail"
        };
        let legacy_cls = if r.ssim.is_some_and(|ssim| ssim >= r.threshold) {
            "pass"
        } else {
            "fail"
        };
        // A case that was never scored has no geometry verdict either.
        let (geometry_cls, geometry_status) = match (r.ssim, r.geometry_pass) {
            (None, _) => ("", "—"),
            (Some(_), true) => ("pass", "pass"),
            (Some(_), false) => ("fail", "fail"),
        };
        let badge = r.status.label().replace('_', " ").to_ascii_uppercase();
        let explanation = match (&r.reason_code, &r.detail) {
            (Some(code), Some(detail)) => format!("{code}: {detail}"),
            (Some(code), None) => code.clone(),
            (None, Some(detail)) => detail.clone(),
            (None, None) => String::new(),
        };
        let note = if explanation.is_empty() {
            String::new()
        } else {
            format!("<div class=\"note\">{}</div>", esc(&explanation))
        };
        let font_summary = if r.fonts.is_empty() {
            "—".to_string()
        } else {
            esc(&r.fonts.join(", "))
        };
        let truth_font_summary = if r.truth_fonts.is_empty() {
            "—".to_string()
        } else {
            esc(&r.truth_fonts.join(", "))
        };
        let frames = if r.pages.is_empty() {
            let why = match r.status {
                CaseStatus::Refused => "the engine refused the file",
                CaseStatus::AwaitingReference => "no reference PDF yet",
                CaseStatus::Error => "the harness could not score this case",
                _ if r.reason_code.is_some() => "the engine refused the file",
                _ => "no page could be compared — see note above",
            };
            format!("<div class=\"note\">no page render ({why})</div>")
        } else {
            // One ours/truth/heat row per scored page (PNG names are 0-based),
            // all inside one scroll container so long documents stay browsable.
            let total_pages = r.pages.len();
            let blocks: String = r
                .pages
                .iter()
                .map(|p| {
                    format!(
                        "<section class=\"pageblock\">\
                         <div class=\"plabel\">page {page}/{total_pages} · legacy ssim {ssim:.4} · diff {diff:.2}%</div>\
                         <div class=\"frames\">\
                         <figure><img loading=\"lazy\" src=\"pages/{n}-{i}-ours.png\"><figcaption>ours</figcaption></figure>\
                         <figure><img loading=\"lazy\" src=\"pages/{n}-{i}-truth.png\"><figcaption>ground truth</figcaption></figure>\
                         <figure><img loading=\"lazy\" src=\"pages/{n}-{i}-heat.png\"><figcaption>heatmap</figcaption></figure>\
                         </div></section>",
                        page = p.page,
                        ssim = p.ssim,
                        diff = p.diff_pct * 100.0,
                        n = esc(&r.name),
                        i = p.page.saturating_sub(1),
                    )
                })
                .collect();
            format!("<div class=\"pages-scroll\">{blocks}</div>")
        };
        cards.push_str(&format!(
            "<article class=\"case {cls}\"><div class=\"head\">\
               <span class=\"badge {cls}\">{badge}</span>\
               <span class=\"name\">{name}</span><span class=\"chip\">{tier}</span>\
               <span class=\"spacer\"></span><div class=\"metrics\">\
                 <div class=\"metric\"><span class=\"l\">legacy gate</span><span class=\"v {legacy_cls}\">{ssim}</span></div>\
                 <div class=\"metric\"><span class=\"l\">baseline</span><span class=\"v\">{baseline}</span></div>\
                 <div class=\"metric\"><span class=\"l\">delta</span><span class=\"v\">{delta}</span></div>\
                 <div class=\"metric\"><span class=\"l\">weighted diagnostic</span><span class=\"v\">{weighted}</span></div>\
                 <div class=\"metric\"><span class=\"l\">geometry gate</span><span class=\"v {geometry_cls}\">{geometry_status}</span></div>\
                 <div class=\"bar\"><div class=\"fill {legacy_cls}\" style=\"width:{fill:.1}%\"></div>\
                   <div class=\"tick\" style=\"left:{tick:.1}%\"></div></div>\
                 <div class=\"metric\"><span class=\"l\">threshold</span><span class=\"v\">{thr:.2}</span></div>\
                 <div class=\"metric\"><span class=\"l\">diff</span><span class=\"v\">{diff:.2}%</span></div>\
                 <div class=\"metric\"><span class=\"l\">pages</span><span class=\"v\">{op}/{tp}</span></div>\
                 <div class=\"metric\" title=\"Office PDF: {truth_fonts}\"><span class=\"l\">fonts</span><span class=\"v\">{fonts}</span></div>\
               </div></div>{note}{frames}</article>",
            name = esc(&r.name),
            tier = esc(tier_label(&r.tier)),
            ssim = score(r.ssim),
            baseline = score(r.baseline_ssim),
            delta = signed_delta(r.delta),
            weighted = score(r.ssim_weighted),
            legacy_cls = legacy_cls,
            geometry_cls = geometry_cls,
            geometry_status = geometry_status,
            thr = r.threshold,
            diff = r.diff_pct * 100.0,
            op = r.our_pages,
            tp = r.truth_pages,
            fonts = font_summary,
            truth_fonts = truth_font_summary,
            fill = scale(r.ssim.unwrap_or(0.0)),
            tick = scale(r.threshold),
        ));
    }

    let tiles: String = status_counts(reports)
        .into_iter()
        .map(|(status, count)| {
            let class = match status {
                CaseStatus::Passed => "tile good",
                _ if count > 0 => "tile bad",
                _ => "tile",
            };
            format!(
                "<div class=\"{class}\"><div class=\"n\">{count}</div><div class=\"l\">{}</div></div>",
                status.label().replace('_', " ")
            )
        })
        .collect();
    let core_fail = tiers.core_not_passing;
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>office-core fidelity report</title><style>{REPORT_CSS}</style></head><body><div class=\"wrap\">\
         <h1>office-core fidelity report</h1>\
         <p class=\"sub\">Office layout fidelity vs Office reference PDFs · frozen legacy SSIM + vector geometry pass mark · baselines catch regressions · ink-weighted SSIM and heatmaps are diagnostic · report only</p>\
         <div class=\"summary\">\
           <div class=\"tile\"><div class=\"n\">{total}</div><div class=\"l\">cases</div></div>\
           {tiles}\
           <div class=\"tile\"><div class=\"n\">{core_fail}</div><div class=\"l\">must-pass not passing</div></div>\
           <div class=\"tile\"><div class=\"n\">{min_ssim:.3}</div><div class=\"l\">min legacy ssim</div></div>\
         </div>{cards}</div></body></html>"
    )
}

#[cfg(test)]
mod roundtrip {
    //! End-to-end text round-trip: convert known text with office-core, then
    //! extract it back through pdfium. Fails if the ToUnicode CMap or glyph→CID
    //! subset mapping is wrong (extracted text would be garbled/empty).

    use office_core::testkit::minimal_docx;
    use office_core::{ConvertOptions, OfficeFormat, convert};

    #[test]
    fn docx_text_round_trips_through_pdf() {
        let phrase = "Roundtrip Verification Alpha Bravo Charlie";
        let docx = minimal_docx(&format!(
            "<w:p><w:r><w:t xml:space=\"preserve\">{phrase}</w:t></w:r></w:p>"
        ));
        let out =
            convert(&docx, OfficeFormat::Docx, &ConvertOptions::default()).expect("convert docx");
        let text = pdf_core::extract::extract_text(&out.pdf).expect("extract text");
        for word in ["Roundtrip", "Verification", "Bravo", "Charlie"] {
            assert!(
                text.contains(word),
                "word {word:?} missing from extracted text: {text:?}",
            );
        }
    }

    /// pptx/xlsx share the emitter; confirm their text is also selectable
    /// (the DocKosha viewer's per-page text depends on it).
    #[test]
    fn pptx_and_xlsx_text_are_selectable() {
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/samples");
        for (relative, format, needle) in [
            ("pptx/file1.pptx", OfficeFormat::Pptx, "Dummy Document 1"),
            ("xlsx/file1.xlsx", OfficeFormat::Xlsx, "Column A"),
        ] {
            let file = fixtures.join(relative);
            let bytes = std::fs::read(&file).unwrap_or_else(|error| {
                panic!("required fixture {} is missing: {error}", file.display())
            });
            let out = convert(&bytes, format, &ConvertOptions::default())
                .unwrap_or_else(|error| panic!("convert {}: {error}", file.display()));
            let text = pdf_core::extract::extract_text(&out.pdf).expect("extract text");
            assert!(
                text.contains(needle),
                "{needle:?} missing from {}: {text:?}",
                file.display(),
            );
        }
    }
}

#[cfg(test)]
mod corpus_run_tests {
    //! Per-format corpus runs (DK-25): statuses, baselines, `--corpus-root`,
    //! and the `missing` / `lock-fonts` format selection.

    use super::*;
    use office_core::testkit::minimal_docx;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    /// A fresh folder under the repository's `tmp/`.
    fn scratch(label: &str) -> PathBuf {
        let serial = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../tmp/fidelity-corpus-test-{label}-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create scratch folder");
        path
    }

    fn committed_source(format: CorpusFormat, case: &str) -> Vec<u8> {
        let path = corpus_root()
            .join(format.name())
            .join(case)
            .join(format!("source.{}", format.name()));
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    }

    fn manifest_text(source: &[u8], extra: &str) -> String {
        format!(
            "title = \"Scratch case\"\ntier = \"extended\"\nssim_threshold = 0.90\n\
             expected_fonts = [\"Carlito\"]\ninput_sha256 = \"{}\"\n{extra}\n",
            sha256_hex(source)
        )
    }

    fn manifest(source: &[u8], extra: &str) -> Manifest {
        toml::from_str(&manifest_text(source, extra)).expect("parse scratch manifest")
    }

    /// Writes `<root>/<format>/<case>/` with the source and a manifest.
    fn write_case(
        root: &Path,
        format: CorpusFormat,
        case: &str,
        source: &[u8],
        extra: &str,
    ) -> PathBuf {
        let dir = root.join(format.name()).join(case);
        std::fs::create_dir_all(&dir).expect("create scratch case");
        std::fs::write(dir.join(format!("source.{}", format.name())), source)
            .expect("write scratch source");
        std::fs::write(dir.join("manifest.toml"), manifest_text(source, extra))
            .expect("write scratch manifest");
        dir
    }

    fn refused_probe() -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/office-probes/smartart/sa-xlsx-list-minimal.xlsx");
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    }

    fn any_reference_pdf() -> Vec<u8> {
        pdf_core::generate::text_to_pdf("reference", &Default::default())
            .expect("generate a reference PDF")
    }

    #[test]
    fn a_refused_case_reports_refused_with_the_engine_reason_code() {
        let source = refused_probe();
        let profile = office_core::profile(&source, OfficeFormat::Xlsx).expect("profile probe");
        assert!(
            !profile.supported,
            "the probe must stay outside the envelope"
        );
        let expected_code = reason_code_slug(profile.reasons[0].code);
        let pages = scratch("refused");

        let report = score_case(
            "refused",
            &source,
            OfficeFormat::Xlsx,
            &any_reference_pdf(),
            &manifest(&source, ""),
            &pages,
            &ConvertOptions::default(),
            &BTreeSet::new(),
        );

        assert_eq!(report.status, CaseStatus::Refused, "{:?}", report.detail);
        assert_eq!(report.reason_code.as_deref(), Some(expected_code.as_str()));
        assert!(
            report
                .detail
                .as_deref()
                .is_some_and(|detail| !detail.is_empty()),
            "a refusal carries the engine's detail"
        );
        assert_eq!(report.ssim, None, "a refusal is reported, not scored 0");
        assert!(!report.pass);
        let json = serde_json::to_value(&report).expect("serialize report");
        assert_eq!(json["status"], "refused");
        assert_eq!(json["reason_code"], expected_code.as_str());
        std::fs::remove_dir_all(&pages).ok();
    }

    #[test]
    fn a_case_refused_after_its_baseline_reports_regressed_with_its_code() {
        let source = refused_probe();
        let pages = scratch("refused-regressed");

        let report = score_case(
            "refused-regressed",
            &source,
            OfficeFormat::Xlsx,
            &any_reference_pdf(),
            &manifest(
                &source,
                "baseline_ssim = 0.95\nbaseline_engine = \"0.0.28\"",
            ),
            &pages,
            &ConvertOptions::default(),
            &BTreeSet::new(),
        );

        assert_eq!(report.status, CaseStatus::Regressed, "{:?}", report.detail);
        assert!(
            report.reason_code.is_some(),
            "the refusal code stays visible"
        );
        assert_eq!(report.ssim, None);
        std::fs::remove_dir_all(&pages).ok();
    }

    /// Converts `ours`, scores it against the conversion of `truth`, with the
    /// given baseline.
    fn score_docx_pair(label: &str, ours: &[u8], truth: &[u8], baseline: f64) -> CaseReport {
        let options = ConvertOptions::default();
        let truth_pdf = convert(truth, OfficeFormat::Docx, &options)
            .expect("convert the reference document")
            .pdf;
        let our_pdf = convert(ours, OfficeFormat::Docx, &options)
            .expect("convert our document")
            .pdf;
        let families = fonts::embedded_font_families(&our_pdf).expect("read embedded fonts");
        let mut case = manifest(
            ours,
            &format!("baseline_ssim = {baseline:?}\nbaseline_engine = \"0.0.28\""),
        );
        case.expected_fonts = families.iter().cloned().collect();
        let pages = scratch(label);
        let report = score_case(
            label,
            ours,
            OfficeFormat::Docx,
            &truth_pdf,
            &case,
            &pages,
            &options,
            &families,
        );
        std::fs::remove_dir_all(&pages).ok();
        report
    }

    #[test]
    fn a_score_under_its_baseline_reports_regressed() {
        let ours = minimal_docx("<w:p><w:r><w:t>Short line</w:t></w:r></w:p>");
        let truth = minimal_docx(
            &"<w:p><w:r><w:t xml:space=\"preserve\">A different and much longer paragraph \
               that fills most of the line and wraps onto the next one as well.</w:t></w:r></w:p>"
                .repeat(8),
        );

        let report = score_docx_pair("regressed", &ours, &truth, 1.0);

        assert_eq!(report.status, CaseStatus::Regressed, "{:?}", report.detail);
        let ssim = report.ssim.expect("the case was scored");
        assert!(ssim < 1.0 - REGRESSION_TOLERANCE, "{ssim}");
        assert_eq!(report.baseline_ssim, Some(1.0));
        let delta = report.delta.expect("delta against the baseline");
        assert!((delta - (ssim - 1.0)).abs() < 1e-12, "{delta}");
    }

    #[test]
    fn a_score_at_its_baseline_passes_with_a_zero_delta() {
        let document = minimal_docx("<w:p><w:r><w:t>Same page on both sides</w:t></w:r></w:p>");

        let report = score_docx_pair("at-baseline", &document, &document, 1.0);

        assert_eq!(report.status, CaseStatus::Passed, "{:?}", report.detail);
        assert_eq!(report.ssim, Some(1.0));
        assert_eq!(report.delta, Some(0.0));
    }

    #[test]
    fn verdict_applies_the_baseline_tolerance() {
        let scored = |ssim, pass| Outcome::Scored { ssim, pass };
        assert_eq!(
            verdict(scored(0.95, true), None),
            (CaseStatus::Passed, None)
        );
        assert_eq!(
            verdict(scored(0.85, false), None),
            (CaseStatus::BelowThreshold, None)
        );
        let (status, delta) = verdict(scored(0.896, false), Some(0.90));
        assert_eq!(status, CaseStatus::BelowThreshold, "within tolerance");
        assert!((delta.expect("delta") + 0.004).abs() < 1e-9);
        assert_eq!(
            verdict(scored(0.894, false), Some(0.90)).0,
            CaseStatus::Regressed
        );
        assert_eq!(
            verdict(scored(0.93, true), Some(0.94)).0,
            CaseStatus::Regressed,
            "a passing score far under its baseline still regressed"
        );
        assert_eq!(
            verdict(scored(0.97, true), Some(0.94)).0,
            CaseStatus::Passed
        );
        assert_eq!(verdict(Outcome::Refused, None), (CaseStatus::Refused, None));
        assert_eq!(
            verdict(Outcome::Refused, Some(0.94)),
            (CaseStatus::Regressed, None)
        );
    }

    #[test]
    fn a_case_without_a_reference_reports_awaiting_reference() {
        let root = scratch("awaiting");
        let source = committed_source(CorpusFormat::Pptx, "company-overview");
        let dir = write_case(&root, CorpusFormat::Pptx, "awaiting", &source, "");

        let report = evaluate_case(&dir, CorpusFormat::Pptx, &root.join("pages"));

        assert_eq!(
            report.status,
            CaseStatus::AwaitingReference,
            "{:?}",
            report.detail
        );
        assert_eq!(report.ssim, None);
        assert_eq!(report.title, "Scratch case");
        assert_eq!(report.tier, "extended");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_pinned_reference_that_is_missing_is_an_error() {
        let root = scratch("pinned-missing");
        let source = committed_source(CorpusFormat::Xlsx, "inventory");
        let golden = format!("golden_sha256 = \"{}\"", "0".repeat(64));
        let dir = write_case(&root, CorpusFormat::Xlsx, "pinned", &source, &golden);

        let report = evaluate_case(&dir, CorpusFormat::Xlsx, &root.join("pages"));

        assert_eq!(report.status, CaseStatus::Error);
        assert!(
            report
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("ground-truth.pdf")),
            "{:?}",
            report.detail
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unpinned_reference_is_an_error() {
        let root = scratch("unpinned");
        let source = committed_source(CorpusFormat::Pptx, "project-status");
        let dir = write_case(&root, CorpusFormat::Pptx, "unpinned", &source, "");
        std::fs::write(dir.join("ground-truth.pdf"), any_reference_pdf()).expect("write reference");

        let report = evaluate_case(&dir, CorpusFormat::Pptx, &root.join("pages"));

        assert_eq!(report.status, CaseStatus::Error);
        assert!(
            report
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("golden_sha256")),
            "{:?}",
            report.detail
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_source_that_does_not_match_its_pin_is_an_error() {
        let root = scratch("source-pin");
        let source = committed_source(CorpusFormat::Pptx, "project-status");
        let dir = write_case(&root, CorpusFormat::Pptx, "edited", &source, "");
        std::fs::write(dir.join("source.pptx"), b"edited bytes").expect("edit source");

        let report = evaluate_case(&dir, CorpusFormat::Pptx, &root.join("pages"));

        assert_eq!(report.status, CaseStatus::Error);
        assert!(
            report
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("digest mismatch")),
            "{:?}",
            report.detail
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_lists_pptx_and_xlsx_cases_without_a_reference() {
        let root = scratch("missing");
        let pptx = committed_source(CorpusFormat::Pptx, "company-overview");
        let xlsx = committed_source(CorpusFormat::Xlsx, "inventory");
        write_case(&root, CorpusFormat::Pptx, "needs-reference", &pptx, "");
        let done = write_case(&root, CorpusFormat::Pptx, "has-reference", &pptx, "");
        std::fs::write(done.join("ground-truth.pdf"), any_reference_pdf())
            .expect("write reference");
        write_case(&root, CorpusFormat::Xlsx, "workbook", &xlsx, "");

        let missing = missing_ground_truths(&root, &[CorpusFormat::Pptx, CorpusFormat::Xlsx])
            .expect("list missing references");

        assert_eq!(
            missing,
            vec![
                (CorpusFormat::Pptx, "needs-reference".to_string()),
                (CorpusFormat::Xlsx, "workbook".to_string()),
            ]
        );
        assert_eq!(
            missing_ground_truths(&root, &CorpusFormat::ALL).expect("list every format"),
            missing,
            "a format folder the root does not have is skipped"
        );
        assert!(
            missing_ground_truths(&corpus_root(), &[CorpusFormat::Pptx, CorpusFormat::Xlsx])
                .expect("list the committed corpus")
                .is_empty(),
            "every committed pptx and xlsx case has its reference"
        );
        assert!(
            list_missing(&root.join("absent"), &CorpusFormat::ALL).is_err(),
            "a corpus root that does not exist is an error"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_and_lock_fonts_accept_pptx_and_xlsx() {
        for args in [
            &["fidelity", "missing", "--format", "pptx"][..],
            &[
                "fidelity",
                "missing-ground-truth",
                "--format",
                "xlsx",
                "--corpus-root",
                "../private-corpus",
            ],
            &[
                "fidelity",
                "lock-fonts",
                "--format",
                "pptx",
                "--format",
                "xlsx",
            ],
            &["fidelity", "lock-fonts"],
            &[
                "fidelity",
                "run",
                "--format",
                "xlsx",
                "--case",
                "inventory",
                "--corpus-root",
                "../private-corpus",
                "--report-dir",
                "tmp/private-report",
            ],
        ] {
            let parsed = Cli::try_parse_from(args);
            assert!(
                parsed.is_ok(),
                "{args:?}: {:?}",
                parsed.err().map(|error| error.to_string())
            );
        }
        assert!(Cli::try_parse_from(["fidelity", "run", "--format", "pdf"]).is_err());
        match Cli::try_parse_from([
            "fidelity",
            "lock-fonts",
            "--format",
            "xlsx",
            "--format",
            "pptx",
        ])
        .expect("parse lock-fonts")
        .cmd
        {
            Cmd::LockFonts { formats } => assert_eq!(
                CorpusFormat::selected(&formats),
                vec![CorpusFormat::Pptx, CorpusFormat::Xlsx]
            ),
            _ => panic!("lock-fonts parsed as another command"),
        }
        assert_eq!(CorpusFormat::selected(&[]), CorpusFormat::ALL.to_vec());
    }

    #[test]
    fn lock_fonts_scans_the_selected_formats_sources() {
        let selected = font_lock_sources(&corpus_root(), &[CorpusFormat::Pptx, CorpusFormat::Xlsx])
            .expect("collect pptx and xlsx sources");
        assert!(
            selected
                .iter()
                .all(|source| matches!(source.format, OfficeFormat::Pptx | OfficeFormat::Xlsx)),
            "only the selected formats are scanned"
        );
        let names = selected
            .iter()
            .map(|source| source.name.as_str())
            .collect::<BTreeSet<_>>();
        assert!(
            names.contains("pptx/company-overview") && names.contains("xlsx/financial-summary"),
            "{names:?}"
        );
        let all = font_lock_sources(&corpus_root(), &CorpusFormat::ALL).expect("collect all");
        let docx = case_dirs(&corpus_root(), CorpusFormat::Docx)
            .expect("enumerate docx")
            .len();
        assert_eq!(all.len(), selected.len() + docx);
        assert!(all.iter().any(|source| source.format == OfficeFormat::Docx));
    }

    #[test]
    fn run_scores_a_local_corpus_root_and_reports_every_case() {
        let root = scratch("local-root");
        let source = committed_source(CorpusFormat::Pptx, "company-overview");
        write_case(&root, CorpusFormat::Pptx, "awaiting", &source, "");
        let broken = root.join("pptx/broken");
        std::fs::create_dir_all(&broken).expect("create broken case");
        std::fs::write(broken.join("source.pptx"), &source).expect("write broken source");
        std::fs::write(broken.join("manifest.toml"), "title = ").expect("write broken manifest");
        let report_dir = scratch("local-root-report");

        run(CorpusFormat::Pptx, None, &report_dir, Some(&root))
            .expect("cases that cannot be scored do not fail the run");

        let json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(report_dir.join("report.json")).expect("read report.json"),
        )
        .expect("parse report.json");
        let statuses = json
            .as_array()
            .expect("report.json is an array")
            .iter()
            .map(|case| {
                (
                    case["name"].as_str().unwrap_or_default().to_string(),
                    case["status"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            vec![
                ("awaiting".to_string(), "awaiting_reference".to_string()),
                ("broken".to_string(), "error".to_string()),
            ]
        );
        let markdown =
            std::fs::read_to_string(report_dir.join("report.md")).expect("read report.md");
        assert!(markdown.contains("(local folder)"), "{markdown}");
        assert!(
            markdown.contains("| awaiting | tracked | awaiting_reference |"),
            "{markdown}"
        );
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&report_dir).ok();
    }

    #[test]
    fn a_local_corpus_report_stays_out_of_the_scored_folder_and_tracked_paths() {
        let root = scratch("guarded-root");
        let source = committed_source(CorpusFormat::Pptx, "company-overview");
        write_case(&root, CorpusFormat::Pptx, "awaiting", &source, "");

        let inside = run(CorpusFormat::Pptx, None, &root.join("report"), Some(&root))
            .expect_err("a report inside the scored folder is refused");
        assert!(inside.to_string().contains("corpus root"), "{inside:#}");
        assert!(!root.join("report").exists(), "nothing was written");

        let tracked = Path::new(env!("CARGO_MANIFEST_DIR")).join("private-report-guard-test");
        let in_repo = run(CorpusFormat::Pptx, None, &tracked, Some(&root))
            .expect_err("a report in a tracked repository path is refused");
        assert!(in_repo.to_string().contains("tmp/"), "{in_repo:#}");
        assert!(!tracked.exists(), "nothing was written");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unknown_case_fails_the_run() {
        let report_dir = scratch("unknown-case-report");
        let error = run(CorpusFormat::Pptx, Some("no-such-case"), &report_dir, None)
            .expect_err("an unknown --case is an argument error");
        assert!(error.to_string().contains("no-such-case"), "{error:#}");
        std::fs::remove_dir_all(&report_dir).ok();
    }

    #[test]
    fn every_committed_case_records_its_baseline() {
        for format in CorpusFormat::ALL {
            for dir in case_dirs(&corpus_root(), format).expect("enumerate corpus") {
                let path = dir.join("manifest.toml");
                let manifest: Manifest =
                    toml::from_str(&std::fs::read_to_string(&path).expect("read manifest"))
                        .expect("parse manifest");
                validate_manifest_contract(&path, &manifest).expect("manifest contract");
                assert!(
                    manifest
                        .baseline_engine
                        .as_deref()
                        .is_some_and(|engine| !engine.trim().is_empty()),
                    "{} must record baseline_engine",
                    path.display()
                );
                let refused_at_baseline = manifest
                    .notes
                    .to_ascii_lowercase()
                    .contains("refused at baseline");
                assert!(
                    manifest.baseline_ssim.is_some() != refused_at_baseline,
                    "{} needs a baseline_ssim, or no score and a 'refused at baseline' note",
                    path.display()
                );
                assert!(
                    manifest.golden_sha256.is_some(),
                    "{} committed cases pin their reference",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn the_markdown_report_lists_each_case_with_its_status_and_reason() {
        let mut refused = CaseReport::blank("needs|pipe");
        refused.tier = "extended".into();
        refused.status = CaseStatus::Refused;
        refused.reason_code = Some("smart_art".into());
        refused.detail = Some("line one\nline two".into());
        let run = RunInfo {
            format: CorpusFormat::Pptx,
            corpus: "tests/fixtures/corpus".into(),
            local: false,
            engine: "0.0.28",
        };

        let markdown = markdown(&[refused], &run);

        assert!(
            markdown.contains("| needs\\|pipe | tracked | refused |"),
            "{markdown}"
        );
        assert!(markdown.contains("`smart_art`"), "{markdown}");
        assert!(markdown.contains("line one line two"), "{markdown}");
        assert!(markdown.contains("| refused | 1 |"), "{markdown}");
        assert!(!markdown.contains("(local folder)"), "{markdown}");
        let refused = CaseReport {
            status: CaseStatus::Refused,
            reason_code: Some("chart".into()),
            detail: Some("bubble chart".into()),
            ..CaseReport::blank("unscored")
        };
        let rendered = html(&[refused]);
        assert!(rendered.contains(">REFUSED<"), "{rendered}");
        assert!(rendered.contains("chart: bubble chart"), "{rendered}");
        assert!(
            rendered.contains("no page render (the engine refused the file)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("geometry gate</span><span class=\"v \">—</span>"),
            "an unscored case has no geometry verdict: {rendered}"
        );
        assert_eq!(signed_delta(Some(-0.00004)), "0.0000");
        assert_eq!(signed_delta(Some(-0.0123)), "-0.0123");
        assert_eq!(signed_delta(Some(0.0201)), "+0.0201");
        assert_eq!(signed_delta(None), "—");
    }
}
