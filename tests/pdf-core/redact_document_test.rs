//! What a redaction does to the document around its pages: tags, scripts, form
//! data, hidden pages and unused objects go; links, form fields, notes and
//! layers stay; and the file is numbered anew.

#[path = "support/redacted_pages.rs"]
mod redacted_pages;

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, Object, ObjectId};
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::{MAX_REDACTION_WARNINGS, RedactOutput, RedactionObjectKind};
use redacted_pages::{area, codes, letters, redact};

/// Shows the name that the tests redact, with text on both sides.
const NAME_LINE: &str = "BT /F1 12 Tf 60 700 Td (Buyer: ) Tj (Priya Sharma) Tj ( pays.) Tj ET";
const NAME: &str = "Priya Sharma";
/// The same name in pieces, as programs write it.
const PIECES: &str = "BT /F1 12 Tf 60 700 Td [(Pri) 12 (ya Sha) -9 (rma)] TJ ET";
const OTHER_LINE: &str = "BT /F1 12 Tf 60 700 Td (Another page) Tj ET";

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// The object numbers of a [`File`]: 1 is the catalog, 2 the page tree, 5 the
/// font. Page `n` is `10 + 2n` and its content the number after it. Objects of
/// a test start at 50, or at 200 after many pages.
#[derive(Default)]
struct File {
    /// Entries of the catalog.
    catalog: String,
    trailer: String,
    pages: Vec<Page>,
    /// The page tree lists its pages a second time.
    twice: bool,
    objects: Vec<(u32, String)>,
}

#[derive(Clone, Default)]
struct Page {
    content: String,
    /// Entries of the page and of its resources.
    entries: String,
    resources: String,
    /// Font entries beside F1.
    fonts: String,
}

impl File {
    /// One page for each content.
    fn new(contents: &[&str]) -> Self {
        let pages = contents.iter().map(|content| Page {
            content: content.to_string(),
            ..Page::default()
        });
        Self {
            pages: pages.collect(),
            ..Self::default()
        }
    }

    fn listed_twice(mut self) -> Self {
        self.twice = true;
        self
    }

    fn catalog(mut self, entries: &str) -> Self {
        self.catalog += entries;
        self
    }

    fn page(mut self, index: usize, entries: &str) -> Self {
        self.pages[index].entries += entries;
        self
    }

    fn resources(mut self, index: usize, entries: &str) -> Self {
        self.pages[index].resources += entries;
        self
    }

    fn fonts(mut self, index: usize, entries: &str) -> Self {
        self.pages[index].fonts += entries;
        self
    }

    fn object(mut self, number: u32, body: impl Into<String>) -> Self {
        self.objects.push((number, body.into()));
        self
    }

    fn build(&self) -> Vec<u8> {
        let mut objects = self.objects.clone();
        let mut kids = String::new();
        for (index, page) in (0u32..).zip(&self.pages) {
            let id = 10 + 2 * index;
            kids += &format!("{id} 0 R ");
            objects.push((
                id,
                format!(
                    "<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 800]/Contents {} 0 R \
                     /Resources<</Font<</F1 5 0 R{}>>{}>>{}>>",
                    id + 1,
                    page.fonts,
                    page.resources,
                    page.entries
                ),
            ));
            objects.push((id + 1, stream("", &page.content)));
        }
        let mut count = self.pages.len();
        if self.twice {
            kids = kids.repeat(2);
            count *= 2;
        }
        objects.extend([
            (1, format!("<</Type/Catalog/Pages 2 0 R {}>>", self.catalog)),
            (2, format!("<</Type/Pages/Kids[{kids}]/Count {count}>>")),
            (
                5,
                "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>"
                    .to_string(),
            ),
        ]);
        objects.sort();

        let mut bytes = b"%PDF-1.7\n".to_vec();
        let mut table = String::new();
        for (number, body) in &objects {
            table += &format!("{number} 1\n{:010} 00000 n \n", bytes.len());
            bytes.extend(format!("{number} 0 obj\n{body}\nendobj\n").bytes());
        }
        let start = bytes.len();
        let size = objects.last().map_or(1, |(number, _)| number + 1);
        bytes.extend(
            format!(
                "xref\n0 1\n0000000000 65535 f \n{table}trailer\n\
                 <</Size {size}/Root 1 0 R {}>>\nstartxref\n{start}\n%%EOF\n",
                self.trailer
            )
            .bytes(),
        );
        bytes
    }

    /// The file with the name on its first page redacted.
    #[track_caller]
    fn redacted(&self) -> RedactOutput {
        redact(&self.build(), &[name_area()])
    }
}

fn stream(entries: &str, data: &str) -> String {
    format!(
        "<<{entries}/Length {}>>\nstream\n{data}\nendstream",
        data.len()
    )
}

fn form(entries: &str, data: &str) -> String {
    form_with("", entries, data)
}

fn form_with(resources: &str, entries: &str, data: &str) -> String {
    let entries = format!(
        "/Type/XObject/Subtype/Form/BBox[0 0 600 800]\
         /Resources<</Font<</F1 5 0 R>>{resources}>>{entries}"
    );
    stream(&entries, data)
}

fn name_area() -> pdf_core::redact_types::RedactArea {
    area(98.0, 696.0, 168.0, 712.0)
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// Everything in a file as text, streams decoded.
fn everything(pdf: &[u8]) -> String {
    let document = Document::load_mem(pdf).expect("load the result");
    let mut text = format!("{:?}", document.trailer);
    for (id, object) in &document.objects {
        text += &format!("\n{id:?} {object:?}");
        if let Object::Stream(stream) = object {
            text += &format!("{:?}", stream.dict);
            let data = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            text += &String::from_utf8_lossy(&data);
        }
    }
    text
}

#[track_caller]
fn assert_gone(output: &RedactOutput, words: &[&str]) {
    let text = everything(&output.pdf);
    for word in words {
        assert!(!text.contains(word), "{word:?} is still there");
    }
}

fn load(output: &RedactOutput) -> Document {
    Document::load_mem(&output.pdf).expect("load the result")
}

fn page_ids(document: &Document) -> Vec<ObjectId> {
    document.get_pages().into_values().collect()
}

fn follow<'a>(document: &'a Document, object: &'a Object) -> &'a Object {
    document.dereference(object).expect("follow a reference").1
}

fn annotations(document: &Document, page: usize) -> Vec<&Dictionary> {
    let page = document
        .get_dictionary(page_ids(document)[page])
        .expect("page");
    let Ok(annots) = page.get(b"Annots") else {
        return Vec::new();
    };
    let annots = follow(document, annots).as_array().expect("annotations");
    annots
        .iter()
        .map(|annot| follow(document, annot).as_dict().expect("annotation"))
        .collect()
}

#[track_caller]
fn refusal(pdf: &[u8]) -> String {
    match redact_pure(pdf, &[name_area()]) {
        Err(error) => error.to_string(),
        Ok(output) => panic!("not refused: {:?}", codes(&output)),
    }
}

// ---------------------------------------------------------------------------
// What always goes
// ---------------------------------------------------------------------------

#[test]
fn tagged_files_are_redacted_and_lose_their_tags() {
    let content = format!(
        "/P <</MCID 0>> BDC {NAME_LINE} EMC /P <</MCID 1>> BDC \
         BT /F1 12 Tf 60 600 Td (Kept) Tj ET EMC /X1 Do"
    );
    let output = File::new(&[&content, "/P <</MCID 0>> BDC (x) pop EMC"])
        .catalog("/StructTreeRoot 50 0 R/MarkInfo<</Marked true>>/Lang(en-GB)")
        .page(0, "/StructParents 0/Tabs/S/Annots[54 0 R]")
        .page(1, "/StructParents 1")
        .resources(0, "/XObject<</X1 53 0 R>>")
        .object(50, "<</Type/StructTreeRoot/K 51 0 R/ParentTree 52 0 R>>")
        .object(
            51,
            "<</Type/StructElem/S/P/P 50 0 R/Pg 10 0 R/K 0\
             /T(OFFER TO PRIYA SHARMA)/ActualText(Priya Sharma)/Alt(Priya Sharma)>>",
        )
        .object(52, "<</Nums[0[51 0 R]]>>")
        .object(53, form("/StructParents 2", "0 0 1 rg 60 100 50 50 re f"))
        .object(
            54,
            "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/StructParent 3\
             /A<</S/URI/URI(https://example.test/)>>>>",
        )
        .redacted();

    assert_eq!(codes(&output), ["tags_removed"]);
    assert_gone(
        &output,
        &["StructTreeRoot", "MarkInfo", "StructParent", "PRIYA", NAME],
    );
    assert_eq!(letters(&output.pdf), "Buyer: pays.Kept");
    let document = load(&output);
    assert_eq!(annotations(&document, 0).len(), 1, "the link stays");
    assert!(document.catalog().expect("catalog").has(b"Lang"));
}

#[test]
fn scripts_go_wherever_they_run() {
    let script = "<</S/JavaScript/JS(var buyer='PRIYA SHARMA';)>>";
    let link =
        |action: &str| format!("<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/A {action}/F 4>>");
    let web = "<</S/URI/URI(https://example.test/)>>";
    let cases = [
        File::new(&[NAME_LINE]).catalog("/Names<</JavaScript<</Names[(start)50 0 R]>>>>"),
        File::new(&[NAME_LINE]).catalog("/OpenAction 50 0 R"),
        File::new(&[NAME_LINE]).catalog(&format!("/AA<</WC {script}>>")),
        File::new(&[NAME_LINE]).page(0, &format!("/AA<</O {script}>>")),
        File::new(&[NAME_LINE])
            .page(0, "/Annots[51 0 R]")
            .object(51, link("50 0 R")),
        // At the end of a chain, in a list, and beside a rendition.
        File::new(&[NAME_LINE]).page(0, "/Annots[51 0 R]").object(
            51,
            link(&format!(
                "<</S/URI/URI(https://example.test/)/Next[{web} <</S/Named/N/NextPage/Next 50 0 R>>]>>"
            )),
        ),
        File::new(&[NAME_LINE])
            .page(0, "/Annots[51 0 R]")
            .object(51, link("<</S/Rendition/OP 0/JS(var buyer='PRIYA SHARMA';)>>")),
        File::new(&[NAME_LINE])
            .page(0, "/Annots[51 0 R]")
            .catalog("/AcroForm<</Fields[51 0 R]/CO[51 0 R]>>")
            .object(
                51,
                format!(
                    "<</Type/Annot/Subtype/Widget/FT/Tx/T(total)/V(12)/Rect[60 300 200 320]\
                     /AA<</C {script}/K 50 0 R>>>>"
                ),
            ),
    ];
    for (index, file) in cases.into_iter().enumerate() {
        let output = file.object(50, script).redacted();
        assert_eq!(codes(&output), ["scripts_removed"], "case {index}");
        assert_gone(&output, &["JavaScript", "PRIYA", "/JS", "/AA"]);
    }

    let output = File::new(&[NAME_LINE])
        .page(0, "/Annots[51 0 R]")
        .object(51, link(web))
        .redacted();
    assert!(codes(&output).is_empty(), "{:?}", codes(&output));
    assert!(everything(&output.pdf).contains("https://example.test/"));
}

/// A font that no copy of F1 can be, so it stays as it is.
const OTHER_FONT: &str = "<</Type/Font/Subtype/Type1/BaseFont/Times-Roman>>";

#[test]
fn a_font_named_like_an_entry_with_scripts_stays() {
    let output = File::new(&[NAME_LINE, &OTHER_LINE.replace("/F1", "/AA")])
        .fonts(1, "/AA 60 0 R")
        .object(60, OTHER_FONT)
        .redacted();
    let document = load(&output);
    let fonts = document
        .get_page_fonts(page_ids(&document)[1])
        .expect("fonts");
    assert!(fonts.contains_key(b"AA".as_slice()));
}

#[test]
fn form_data_beside_the_fields_goes() {
    let content = "BT /F1 12 Tf 60 600 Td (Kept) Tj ET";
    let data = "<xfa:datasets><surname>Lee</surname><first>Kim</first></xfa:datasets>";
    let output = File::new(&[content])
        .catalog("/AcroForm 50 0 R/NeedsRendering true")
        .page(0, "/Annots[52 0 R 53 0 R]")
        .object(50, "<</Fields[52 0 R 53 0 R]/XFA[(datasets)51 0 R]>>")
        .object(51, stream("", data))
        .object(
            52,
            "<</Type/Annot/Subtype/Widget/FT/Tx/T(surname)/V(Lee)/Rect[100 698 160 710]>>",
        )
        .object(
            53,
            "<</Type/Annot/Subtype/Widget/FT/Tx/T(city)/V(Pune)/Rect[60 300 200 320]>>",
        )
        .redacted();
    assert_eq!(codes(&output), ["form_data_removed"]);
    assert_gone(&output, &["XFA", "NeedsRendering", "surname", "Lee"]);
    let document = load(&output);
    let [field] = annotations(&document, 0)[..] else {
        panic!("one field stays");
    };
    assert_eq!(
        field.get(b"V").and_then(Object::as_str).ok(),
        Some(&b"Pune"[..])
    );
}

#[test]
fn pages_outside_the_page_tree_go() {
    let hidden = "<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 800]/Contents 51 0 R\
                  /Resources<</Font<</F1 5 0 R>>>>/Annots[52 0 R]>>";
    let template = hidden.replace("/Type/Page", "/Type/Template");
    let note = |entries: &str| {
        format!("<</Type/Annot/Subtype/Text/Rect[60 500 80 515]/Contents(Hello){entries}>>")
    };
    let cases = [
        // The target of a link, a template, and the page a note names.
        File::new(&[NAME_LINE])
            .page(0, "/Annots[53 0 R]")
            .object(
                53,
                "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/Dest[50 0 R/Fit]>>",
            )
            .object(50, hidden),
        File::new(&[NAME_LINE])
            .catalog("/Names<</Templates<</Names[(offer)50 0 R]>>>>")
            .object(50, hidden),
        File::new(&[NAME_LINE])
            .catalog("/Names<</Pages<</Names[(offer)50 0 R]>>>>")
            .object(50, template),
        File::new(&[NAME_LINE])
            .page(0, "/Annots[53 0 R]")
            .object(53, note("/P 50 0 R/Popup 52 0 R"))
            .object(50, hidden),
        // Two widgets of one field, one of them on the hidden page.
        File::new(&[NAME_LINE])
            .page(0, "/Annots[53 0 R]")
            .catalog("/AcroForm<</Fields[54 0 R]>>")
            .object(54, "<</FT/Tx/T(city)/V(Pune)/Kids[52 0 R 53 0 R]>>")
            .object(
                53,
                "<</Type/Annot/Subtype/Widget/Parent 54 0 R/Rect[60 300 200 320]>>",
            )
            .object(50, hidden),
    ];
    for (index, file) in cases.into_iter().enumerate() {
        let output = file
            .object(51, stream("", PIECES))
            .object(52, note("/T(HIDDEN-NOTE)"))
            .redacted();
        assert_eq!(codes(&output), ["hidden_pages_removed"], "case {index}");
        assert_gone(&output, &["ya Sha", "HIDDEN-NOTE", "Template", "(offer)"]);
        let document = load(&output);
        let pages = document.objects.values().filter(|object| {
            let dict = object.as_dict().ok();
            dict.is_some_and(|dict| dict.has_type(b"Page"))
        });
        assert_eq!(pages.count(), 1, "case {index}");
    }
}

#[test]
fn objects_that_nothing_draws_go() {
    let picture = |mark: &str| {
        let entries =
            "/Type/XObject/Subtype/Image/Width 8/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8";
        stream(entries, mark)
    };
    // On the second page one of them is called like the font.
    let output = File::new(&[NAME_LINE, &format!("{OTHER_LINE} /X1 Do")])
        .resources(0, "/XObject<</X1 50 0 R/X2 51 0 R>>")
        .resources(1, "/XObject<</X1 52 0 R/X2 51 0 R/F1 50 0 R>>/Other<</O 51 0 R>>")
        .page(1, "/Custom 51 0 R")
        .catalog("/Custom 51 0 R/Threads[51 0 R]/AcroForm<</Fields[54 0 R]/DR<</XObject<</X 50 0 R>>>>>>")
        .object(50, form("", PIECES))
        .object(51, picture("UNDRAWN!"))
        // A drawn form that lists more than it draws.
        .object(
            52,
            form("", OTHER_LINE).replace("/F1 5 0 R", "/F1 5 0 R/F2 53 0 R"),
        )
        .object(53, "<</Type/Font/Subtype/Type1/BaseFont/UnusedFont>>")
        // A field that no page shows.
        .object(54, "<</FT/Tx/T(buyer)/V(Sharma, Priya)>>")
        .redacted();
    assert_gone(
        &output,
        &["ya Sha", "UNDRAWN!", "UnusedFont", "Sharma, Priya"],
    );
    assert_eq!(letters(&output.pdf), "Buyer: pays.");
}

#[test]
fn file_identifiers_and_dates_of_pages_go() {
    let mut file = File::new(&[NAME_LINE]).page(
        0,
        "/LastModified(D:20260101000000Z)/ID(PAGE-ID)/TemplateInstantiated/OFFER-PAGE",
    );
    file.trailer = "/ID[(FIRST-ID-0123456)(SECOND-ID-012345)]".to_string();
    let output = file.redacted();
    assert_gone(
        &output,
        &[
            "FIRST-ID",
            "SECOND-ID",
            "PAGE-ID",
            "LastModified",
            "OFFER-PAGE",
        ],
    );
    assert!(!load(&output).trailer.has(b"ID"));
}

// ---------------------------------------------------------------------------
// What still works
// ---------------------------------------------------------------------------

#[test]
fn links_between_pages_still_lead_to_their_page() {
    let link = |target: &str| format!("<</Type/Annot/Subtype/Link/Rect[60 500 200 515]{target}>>");
    let output = File::new(&[NAME_LINE, OTHER_LINE, OTHER_LINE, OTHER_LINE])
        .page(0, "/Annots[50 0 R 51 0 R 52 0 R 53 0 R]")
        .page(3, "/Annots[54 0 R]")
        .catalog("/Names<</Dests<</Names[(last)[16 0 R/XYZ 0 700 0]]>>>>/OpenAction[12 0 R/Fit]")
        .object(50, link("/Dest[14 0 R/XYZ 0 700 0]"))
        .object(51, link("/A<</S/GoTo/D[12 0 R/Fit]>>"))
        .object(52, link("/Dest(last)"))
        .object(53, link("/A<</S/URI/URI(https://example.test/)>>"))
        .object(54, link("/Dest[10 0 R/Fit]"))
        .redacted();
    let document = load(&output);
    let pages = page_ids(&document);
    let target = |annotation: &Dictionary| {
        let dest = annotation.get(b"Dest").or_else(|_| {
            let action = annotation.get(b"A").and_then(Object::as_dict)?;
            action.get(b"D")
        });
        let page = dest.ok()?.as_array().ok()?[0].as_reference().ok()?;
        pages.iter().position(|id| *id == page)
    };
    let targets: Vec<_> = annotations(&document, 0).into_iter().map(target).collect();
    assert_eq!(targets, [Some(2), Some(1), Some(3), None]);
    assert_eq!(target(annotations(&document, 3)[0]), Some(0));
    let open = document
        .catalog()
        .and_then(|catalog| catalog.get(b"OpenAction"));
    let open = open.and_then(Object::as_array).expect("page to open");
    assert_eq!(open[0].as_reference().ok(), Some(pages[1]));
}

#[test]
fn kept_fields_and_notes_stay_whole() {
    let output = File::new(&[NAME_LINE, OTHER_LINE])
        .catalog("/AcroForm<</Fields[50 0 R 53 0 R]/DA(/Helv 0 Tf 0 g)/DR<</Font<</Helv 5 0 R>>>>/NeedAppearances true>>")
        .page(0, "/Annots[51 0 R 56 0 R 57 0 R 58 0 R]")
        .page(1, "/Annots[52 0 R 53 0 R]")
        // One field with a widget on each page.
        .object(50, "<</FT/Tx/T(city)/V(Pune)/Kids[51 0 R 52 0 R]>>")
        .object(51, "<</Type/Annot/Subtype/Widget/Parent 50 0 R/P 10 0 R/Rect[60 300 200 320]/AP<</N 54 0 R>>>>")
        .object(52, "<</Type/Annot/Subtype/Widget/Parent 50 0 R/P 12 0 R/Rect[60 300 200 320]/AP<</N 54 0 R>>>>")
        .object(53, "<</Type/Annot/Subtype/Widget/FT/Btn/T(agree)/V/Yes/AS/Yes/Rect[60 200 80 220]/AP<</N<</Yes 54 0 R/Off 55 0 R>>>>>>")
        .object(54, form("", "BT /F1 12 Tf (Pune) Tj ET"))
        .object(55, form("", ""))
        .object(56, "<</Type/Annot/Subtype/Text/Rect[60 500 80 515]/Contents(Call back)/Popup 57 0 R/P 10 0 R>>")
        .object(57, "<</Type/Annot/Subtype/Popup/Rect[90 500 200 550]/Parent 56 0 R>>")
        .object(58, "<</Type/Annot/Subtype/Text/Rect[60 480 80 495]/Contents(Done)/IRT 56 0 R>>")
        .redacted();
    assert!(codes(&output).is_empty(), "{:?}", output.warnings);

    let document = load(&output);
    let catalog = document.catalog().expect("catalog");
    let form = follow(&document, catalog.get(b"AcroForm").expect("form"));
    let form = form.as_dict().expect("form");
    assert!(form.has(b"DA") && form.has(b"NeedAppearances"));
    let fonts = form.get(b"DR").and_then(Object::as_dict).expect("DR");
    let fonts = fonts.get(b"Font").and_then(Object::as_dict).expect("fonts");
    let font = follow(&document, fonts.get(b"Helv").expect("font"));
    assert!(font.as_dict().expect("font").has_type(b"Font"));
    let fields = form.get(b"Fields").and_then(Object::as_array);
    let [city, agree] = &fields.expect("fields")[..] else {
        panic!("two fields");
    };
    let city = city.as_reference().expect("field");
    let kids = document
        .get_dictionary(city)
        .and_then(|field| field.get(b"Kids"));
    assert_eq!(kids.and_then(Object::as_array).expect("kids").len(), 2);

    let first = annotations(&document, 0);
    let second = annotations(&document, 1);
    let reference =
        |dict: &Dictionary, key: &[u8]| dict.get(key).and_then(Object::as_reference).ok();
    assert_eq!(reference(first[0], b"Parent"), Some(city));
    assert_eq!(reference(second[0], b"Parent"), Some(city));
    assert_eq!(reference(first[0], b"P"), Some(page_ids(&document)[0]));
    let states = second[1].get(b"AP").and_then(Object::as_dict).expect("AP");
    let states = states.get(b"N").and_then(Object::as_dict).expect("states");
    assert!(states.has(b"Yes") && states.has(b"Off"));
    assert_eq!(
        follow(&document, agree).as_dict().expect("field"),
        second[1]
    );
    let note = reference(first[2], b"Parent").expect("note");
    assert_eq!(document.get_dictionary(note).expect("note"), first[1]);
    assert_eq!(reference(first[3], b"IRT"), Some(note));
}

#[test]
fn drawings_that_borrow_the_resources_of_the_page_keep_them() {
    let bare = |entries: &str, name: &str| {
        let entries = format!("{entries}/BBox[0 0 90 90]");
        stream(
            &entries,
            &format!("BT /{name} 12 Tf 5 5 Td (Borrowed) Tj ET"),
        )
    };
    let form = "/Type/XObject/Subtype/Form/Group<</S/Transparency>>";
    let content = "/X1 Do /Pattern cs /P1 scn /G1 gs 60 100 90 90 re f";
    let output = File::new(&[NAME_LINE, content])
        .fonts(1, "/Ffo 60 0 R/Fpa 60 0 R/Fma 60 0 R/Fno 60 0 R")
        .object(60, OTHER_FONT)
        .resources(
            1,
            "/XObject<</X1 50 0 R>>/Pattern<</P1 51 0 R>>\
             /ExtGState<</G1<</SMask<</S/Luminosity/G 52 0 R>>>>>>",
        )
        .object(50, bare(form, "Ffo"))
        .object(
            51,
            bare(
                "/PatternType 1/PaintType 1/TilingType 1/XStep 90/YStep 90",
                "Fpa",
            ),
        )
        .object(52, bare(form, "Fma"))
        .redacted();
    let document = load(&output);
    let fonts = document
        .get_page_fonts(page_ids(&document)[1])
        .expect("fonts");
    let names: Vec<_> = fonts
        .keys()
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    assert_eq!(names, ["Ffo", "Fma", "Fpa"]);
}

#[test]
fn an_annotation_on_two_pages_stays_on_both() {
    let output = File::new(&[NAME_LINE, OTHER_LINE])
        .page(0, "/Annots[50 0 R 50 0 R]")
        .page(1, "/Annots[50 0 R]")
        .object(
            50,
            "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/Dest[12 0 R/Fit]>>",
        )
        .redacted();
    let document = load(&output);
    assert_eq!(annotations(&document, 0).len(), 1);
    assert_eq!(annotations(&document, 1).len(), 1);
}

#[test]
fn a_page_listed_twice_keeps_its_links() {
    let file = File::new(&[NAME_LINE])
        .page(0, "/Annots[50 0 R]")
        .object(
            50,
            "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/A<</S/URI/URI(https://example.test/)>>>>",
        )
        .listed_twice()
        .build();
    let output = redact(&file, &[name_area()]);
    let document = load(&output);
    assert_eq!(document.get_pages().len(), 2);
    for page in 0..2 {
        assert_eq!(annotations(&document, page).len(), 1, "page {page}");
        let content = document
            .get_page_content(page_ids(&document)[page])
            .expect("content");
        assert!(!String::from_utf8_lossy(&content).contains("Sharma"));
    }
}

#[test]
fn a_page_tree_with_something_else_in_it_is_refused() {
    let file = String::from_utf8(File::new(&[NAME_LINE, OTHER_LINE]).build()).expect("plain file");
    // Viewers show such a page, so it must not get lost silently.
    let untyped = file.replacen("12 0 obj\n<</Type/Page/", "12 0 obj\n<</Kind/Page/", 1);
    assert_ne!(untyped, file);
    let reason = refusal(untyped.as_bytes());
    assert!(reason.contains("page tree"), "{reason}");
}

#[test]
fn work_that_pages_share_is_limited() {
    // Many pages with one long list of annotations.
    let page = "/Annots 200 0 R";
    let mut file = File::new(&[NAME_LINE; 60]);
    for index in 0..60 {
        file = file.page(index, page);
    }
    let file = file
        .object(200, format!("[{}]", "201 0 R ".repeat(20_000)))
        .object(201, "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]>>");
    let reason = refusal(&file.build());
    assert!(reason.contains("too many annotations"), "{reason}");

    // Letters that each stand for a long text.
    let map = format!(
        "1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <41> <{}> endbfchar",
        "0041".repeat(64)
    );
    let line = format!("BT /F9 0.001 Tf 100 700 Td ({}) Tj ET", "A".repeat(300_000));
    let file = File::new(&[&line])
        .fonts(0, "/F9 50 0 R")
        .object(
            50,
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding/ToUnicode 51 0 R>>",
        )
        .object(51, stream("", &map));
    let all = area(0.0, 0.0, 600.0, 800.0);
    match redact_pure(&file.build(), &[all]) {
        Err(error) => assert!(error.to_string().contains("too much text"), "{error}"),
        Ok(_) => panic!("not refused"),
    }
}

// ---------------------------------------------------------------------------
// Copies in what stays
// ---------------------------------------------------------------------------

/// A file with one annotation on its second page.
fn with_annotation(line: &str, annotation: &str) -> File {
    File::new(&[line, OTHER_LINE])
        .page(1, "/Annots[50 0 R]")
        .object(
            50,
            format!("<</Type/Annot/Rect[60 500 200 515]{annotation}>>"),
        )
}

fn with_field(line: &str, entries: &str) -> File {
    with_annotation(line, &format!("/Subtype/Widget/Parent 51 0 R{entries}"))
        .catalog("/AcroForm<</Fields[51 0 R]>>")
        .object(51, "<</FT/Tx/T(buyer)/Kids[50 0 R]>>")
}

#[test]
fn near_copies_in_links_fields_and_notes_are_reported() {
    let link =
        |uri: &str| with_annotation(NAME_LINE, &format!("/Subtype/Link/A<</S/URI/URI({uri})>>"));
    let note = |entries: &str| with_annotation(NAME_LINE, &format!("/Subtype/Text{entries}"));
    let cases = [
        ("link", link("mailto:priya.sharma@example.test")),
        (
            "link",
            link("https://example.test/people?name=Priya%20Sharma"),
        ),
        ("link", link("https://example.test/PRIYASHARMA")),
        ("link", link("https://example.test/%70riya")),
        (
            "form field",
            with_field(NAME_LINE, "/TU(Sharma, Priya)/F 2"),
        ),
        ("form field", with_field(NAME_LINE, "/V/Priya")),
        ("note", note("/RC(<p>Priya <b>Sharma</b></p>)")),
        ("note", note("/RC(<p>P<b>riya</b></p>)")),
        ("note", note("/RC 52 0 R")),
        ("note", note("/T(P. SHARMA)")),
        // UTF-16.
        ("note", note("/Contents<FEFF0050007200690079006100210020>")),
    ];
    for (index, (place, file)) in cases.into_iter().enumerate() {
        let output = file
            .object(52, stream("", "<body><p>Dear Priya,</p></body>"))
            .redacted();
        assert_eq!(codes(&output), ["possible_copy_kept"], "case {index}");
        let warning = &output.warnings[0];
        assert_eq!(warning.page, 1, "case {index}");
        let kind = if place == "form field" {
            RedactionObjectKind::Widget
        } else {
            RedactionObjectKind::Annotation
        };
        assert_eq!(warning.kind, kind, "case {index}");
        assert!(warning.message.contains(place), "{}", warning.message);
        assert!(
            !warning.message.to_lowercase().contains("priya"),
            "{}",
            warning.message
        );
    }
}

#[test]
fn other_links_fields_and_notes_are_not_reported() {
    for file in [
        with_annotation(
            NAME_LINE,
            "/Subtype/Link/A<</S/URI/URI(https://example.test/terms%20of%20use?page=2)>>",
        ),
        with_annotation(
            NAME_LINE,
            "/Subtype/Text/Contents(Please call back)/T(Omar)",
        ),
        with_field(NAME_LINE, "/TU(Name of the shop)/V(Corner Books)"),
    ] {
        let output = file.redacted();
        assert!(codes(&output).is_empty(), "{:?}", output.warnings);
    }
}

#[test]
fn short_words_are_compared_as_whole_words() {
    let line = "BT /F1 12 Tf 60 700 Td (Buyer: ) Tj 40 0 Td (Lee the 95%) Tj ET";
    let note = |text: &str| {
        let file = with_annotation(line, &format!("/Subtype/Text/Contents({text})"));
        let output = file.redacted();
        !codes(&output).is_empty()
    };
    assert!(note("Ask LEE."));
    assert!(note("lee@example.test"));
    assert!(!note("A long sleeve"));
    assert!(!note("Ask the shop"));
    assert!(!note("95 pages"));
}

#[test]
fn common_words_of_a_long_text_are_not_near_copies() {
    let line = "BT /F1 8 Tf 60 700 Td (Buyer: ) Tj 40 0 Td \
                (please send this offer to Omar) Tj ET";
    let area = area(98.0, 696.0, 260.0, 712.0);
    for (text, found) in [("Please send this back", false), ("Ask omar", true)] {
        let file = with_annotation(line, &format!("/Subtype/Text/Contents({text})")).build();
        let output = redact(&file, &[area]);
        assert_eq!(!codes(&output).is_empty(), found, "{text}");
    }
}

#[test]
fn exact_copies_are_found_across_text_objects() {
    let mut line = "BT /F1 12 Tf 60 700 Td (Buyer: ) Tj ET\n".to_string();
    let mut x = 100.0;
    for letter in NAME.chars() {
        line += &format!("BT /F1 12 Tf {x:.2} 700 Td ({letter}) Tj ET\n");
        x += match letter {
            'i' => 2.7,
            'r' => 4.0,
            ' ' => 3.3,
            'm' => 10.0,
            'P' | 'S' => 8.0,
            _ => 6.5,
        };
    }
    let words = "BT /F1 12 Tf 60 700 Td (Buyer: ) Tj ET BT /F1 12 Tf 100 700 Td (Lee) Tj ET \
                 BT /F1 12 Tf 123 700 Td (Kim) Tj ET";
    for (line, copy) in [(line.as_str(), NAME), (words, "Lee Kim")] {
        let file = with_annotation(line, &format!("/Subtype/Text/Contents(For {copy})"));
        let reason = refusal(&file.build());
        assert!(reason.contains("redacted text"), "{reason}");
    }
}

#[test]
fn text_that_cannot_be_read_is_reported_beside_links_and_notes() {
    // A font whose codes say nothing about their letters.
    let line = "BT /F9 12 Tf 100 700 Td <00010002000300040005> Tj ET";
    let font = "<</Type/Font/Subtype/Type0/BaseFont/Unknown/Encoding/Identity-H/DescendantFonts\
                [<</Type/Font/Subtype/CIDFontType2/BaseFont/Unknown/DW 600/CIDSystemInfo\
                <</Registry(Adobe)/Ordering(Identity)/Supplement 0>>>>]>>";
    let line = &format!("{line} BT /F1 12 Tf 60 600 Td (Kept) Tj ET");
    let with_font = |file: File| file.fonts(0, "/F9 59 0 R").object(59, font).redacted();
    let output = with_font(with_annotation(line, "/Subtype/Text/Contents(Call back)"));
    assert_eq!(codes(&output), ["possible_copy_kept"]);
    assert_eq!(output.warnings[0].kind, RedactionObjectKind::Document);
    let output = with_font(File::new(&[line]));
    assert!(codes(&output).is_empty(), "{:?}", output.warnings);
}

#[test]
fn layers_named_like_the_removed_text_get_another_name() {
    let content = format!("{NAME_LINE} /OC /L1 BDC 0 0 1 rg 60 100 50 50 re f EMC");
    let other = format!("{OTHER_LINE} /OC /L2 BDC 0 0 1 rg 60 100 50 50 re f EMC");
    let output = File::new(&[&content, &other])
        .catalog("/OCProperties<</OCGs[50 0 R 51 0 R 52 0 R 53 0 R]/D<</Order[(For Priya)50 0 R 51 0 R 52 0 R 53 0 R]>>>>")
        .resources(0, "/Properties<</L1 50 0 R>>")
        .resources(1, "/Properties<</L2 51 0 R>>")
        .object(50, "<</Type/OCG/Name(Offer to Priya Sharma)>>")
        .object(51, "<</Type/OCG/Name(priya-sharma)>>")
        // Not used by any page.
        .object(52, "<</Type/OCG/Name(Priya Sharma)/Usage<</User<</Type/Ind/Name(Priya Sharma)>>>>>>")
        .object(53, "<</Type/OCG/Name(Background)>>")
        .redacted();
    assert!(codes(&output).is_empty(), "{:?}", output.warnings);
    assert_gone(&output, &["Priya", "priya"]);
    let document = load(&output);
    let mut names: Vec<_> = document
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok().filter(|dict| dict.has_type(b"OCG")))
        .map(|layer| layer.get(b"Name").and_then(Object::as_str).expect("name"))
        .collect();
    names.sort();
    assert_eq!(names, [&b"Background"[..], b"Layer", b"Layer", b"Layer"]);
}

#[test]
fn property_lists_of_other_pages_are_searched() {
    let other = format!("/Span /P1 BDC {OTHER_LINE} EMC");
    for list in ["51 0 R", "<</ActualText(Priya Sharma)>>"] {
        let file = File::new(&[NAME_LINE, &other])
            .resources(1, &format!("/Properties<</P1 {list}>>"))
            .object(51, "<</ActualText(Priya Sharma)>>");
        let reason = refusal(&file.build());
        assert!(reason.contains("redacted text"), "{list}: {reason}");
    }
}

/// A file whose only page shows the name and `more`, with a form `X1` that draws
/// `form`.
fn with_more(more: &str, form_content: &str) -> File {
    File::new(&[&format!("{NAME_LINE}\n{more}")])
        .resources(
            0,
            "/XObject<</X1 50 0 R/Im1 51 0 R>>/Properties<</P1<</ActualText(Priya Sharma)>>>>",
        )
        .object(50, form_with("/XObject<</Im1 51 0 R>>", "", form_content))
        .object(
            51,
            stream(
                "/Type/XObject/Subtype/Image/Width 1/Height 1/BitsPerComponent 8\
                 /ColorSpace/DeviceGray",
                "x",
            ),
        )
}

#[test]
fn copies_that_no_reader_sees_on_the_page_go() {
    let heading = "BT /F1 20 Tf 60 400 Td (Heading) Tj ET";
    let hidden = "BT /F1 9 Tf 3 Tr 60 380 Td (For Priya Sharma only) Tj ET";
    let elsewhere = "BT /F1 9 Tf 60 900 Td (For Priya Sharma only) Tj ET";
    let marked = [
        format!("/Span <</ActualText(for Priya Sharma, a)>> BDC {heading} EMC"),
        format!(
            "/Span <</ActualText<FEFF00500072006900790061002000530068006100720\
                 06D0061>>> BDC {heading} EMC"
        ),
        format!("/Span <</ActualText(Priya Sharma)>> BDC 60 400 9 9 re f EMC {heading}"),
        format!("/Span <</ActualText(Priya Sharma)>> BDC EMC {heading}"),
        format!("/Figure <</Alt(Priya Sharma)>> BDC 60 400 9 9 re f EMC {heading}"),
        format!("/Span <</E(Priya Sharma)>> DP {heading}"),
        format!("{hidden} {heading}"),
        format!("{elsewhere} {heading}"),
    ];
    for content in &marked {
        for file in [
            with_more(content, "0 0 9 9 re f"),
            with_more("/X1 Do", content),
        ] {
            let output = file.redacted();
            assert_gone(&output, &["Priya"]);
            assert!(!everything(&output.pdf).contains("5072697961"), "{content}");
            assert!(letters(&output.pdf).contains("Heading"), "{content}");
        }
    }
    let by_name = with_more(&format!("/Span /P1 BDC {heading} EMC"), "0 0 9 9 re f").redacted();
    assert_gone(&by_name, &["Priya"]);
}

#[test]
fn text_that_a_reader_sees_keeps_its_description() {
    // The same name in another place, which nobody asked to redact.
    let seen = "/Span <</ActualText(Priya Sharma)>> BDC BT /F1 20 Tf 60 400 Td (Priya) Tj \
                120 0 Td (Sharma) Tj ET EMC";
    // Recognised text on a picture that stays.
    let recognised = "q 300 0 0 60 50 370 cm /Im1 Do Q \
                      BT 3 Tr /F1 20 Tf 60 400 Td (Priya Sharma) Tj ET";
    let other = "/Span <</ActualText(Something else)>> BDC BT /F1 20 Tf 60 400 Td (Heading) Tj \
                 ET EMC";
    for (content, stays) in [
        (seen, "ActualText"),
        (recognised, "(Priya Sharma)"),
        (other, "ActualText"),
    ] {
        for file in [
            with_more(content, "0 0 9 9 re f"),
            with_more("/X1 Do", content),
        ] {
            let output = file.redacted();
            assert!(everything(&output.pdf).contains(stays), "{content}");
        }
    }
}

#[test]
fn a_copy_on_another_redacted_page_refuses_the_file() {
    let other = "/Span <</ActualText(Priya Sharma)>> BDC BT /F1 12 Tf 60 400 Td (x) Tj ET EMC";
    let file = File::new(&[NAME_LINE, &format!("{OTHER_LINE} {other}")]).build();
    let mut second = area(60.0, 696.0, 100.0, 712.0);
    second.page_index = 1;
    let error = redact_pure(&file, &[name_area(), second]).expect_err("refused");
    assert!(error.to_string().contains("repeats"), "{error}");
}

/// A comment says which words it marks with `/QuadPoints`; not every program
/// keeps its `/Rect` around them.
#[test]
fn comments_on_the_removed_text_go_wherever_their_rectangle_is() {
    // The name runs from 100 to 168.
    let on_name = "100 710 168 710 100 698 168 698";
    let elsewhere = "60 710 90 710 60 698 90 698";
    let comments = |rect: &str, quads: &str| {
        let comment = format!("<</Type/Annot/Subtype/Highlight/Rect[{rect}]/QuadPoints {quads}>>");
        let output = File::new(&[NAME_LINE])
            .page(0, "/Annots[50 0 R]")
            .object(50, comment)
            .object(51, format!("[{on_name}]"))
            .redacted();
        annotations(&load(&output), 0).len()
    };
    for rect in ["10 10 20 20", "100 680 168 690"] {
        assert_eq!(comments(rect, &format!("[{on_name}]")), 0, "{rect}");
        assert_eq!(comments(rect, &format!("[{elsewhere} {on_name}]")), 0);
        assert_eq!(comments(rect, "51 0 R"), 0, "{rect}");
        assert_eq!(comments(rect, &format!("[{elsewhere}]")), 1, "{rect}");
        // What is no list of corners marks nothing.
        assert_eq!(comments(rect, "[/A (b) 1]"), 1, "{rect}");
    }
}

// ---------------------------------------------------------------------------
// Numbers and warnings
// ---------------------------------------------------------------------------

/// Checks that objects are numbered from one without gaps and that every
/// reference leads to one of them.
#[track_caller]
fn assert_numbered(pdf: &[u8]) {
    fn visit(object: &Object, used: &mut BTreeSet<ObjectId>) {
        match object {
            Object::Reference(id) => {
                used.insert(*id);
            }
            Object::Array(items) => items.iter().for_each(|item| visit(item, used)),
            Object::Dictionary(dict) => dict.iter().for_each(|(_, value)| visit(value, used)),
            Object::Stream(stream) => stream.dict.iter().for_each(|(_, value)| visit(value, used)),
            _ => {}
        }
    }
    let document = Document::load_mem(pdf).expect("load the result");
    // The table of objects may be an object of its own, the last one.
    let mut ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    if let Some(Object::Stream(last)) = ids.last().map(|id| &document.objects[id])
        && last.dict.has_type(b"XRef")
    {
        ids.pop();
    }
    let expected: Vec<ObjectId> = (1..).map(|number| (number, 0)).take(ids.len()).collect();
    assert_eq!(ids, expected);
    let mut used = BTreeSet::new();
    visit(&Object::Dictionary(document.trailer.clone()), &mut used);
    for id in &ids {
        visit(&document.objects[id], &mut used);
    }
    assert_eq!(used.into_iter().collect::<Vec<_>>(), ids);
}

#[test]
fn objects_are_numbered_without_gaps() {
    let output = File::new(&[NAME_LINE, &format!("{OTHER_LINE} /X1 Do"), OTHER_LINE])
        .resources(1, "/XObject<</X1 57 0 R>>")
        .page(0, "/Annots[80 0 R 70 0 R]")
        .object(57, form("/Broken 999 0 R", "0 0 1 rg 60 100 50 50 re f"))
        .object(
            70,
            "<</Type/Annot/Subtype/Link/Rect[60 500 200 515]/Dest[14 0 R/Fit]/Missing 998 0 R>>",
        )
        .object(
            80,
            "<</Type/Annot/Subtype/Text/Rect[60 400 80 415]/Contents(Hello)/List[998 0 R 1]>>",
        )
        .object(90, "(nothing uses this)")
        .redacted();
    assert_numbered(&output.pdf);
    let document = load(&output);
    let pages = page_ids(&document);
    assert!(pages.is_sorted(), "{pages:?}");
}

#[test]
fn numbers_and_names_do_not_count_what_is_gone() {
    // The same word, drawn with one form for each letter or with one for all.
    let page = |forms: &[&str]| {
        let mut file = File::new(&["BT /F1 12 Tf 60 700 Td (Buyer: ) Tj ET", OTHER_LINE]);
        let mut names = String::new();
        for (number, content) in (0u32..).zip(forms) {
            let content = format!("BT /F1 12 Tf 100 700 Td ({content}) Tj ET");
            file = file.object(50 + number, form("", &content));
            names += &format!("/X{number} {} 0 R", 50 + number);
            file.pages[0].content += &format!(" /X{number} Do");
        }
        file.pages[0].content += " /X9 Do";
        file.object(99, form("", "BT /F1 12 Tf 60 600 Td (Kept) Tj ET"))
            .resources(0, &format!("/XObject<<{names}/X9 99 0 R>>"))
            .redacted()
    };
    let pieces = page(&["  Ann", "Ann  ", "Ann"]);
    let whole = page(&["  Ann  "]);
    assert_eq!(letters(&pieces.pdf), "Buyer:Kept");
    assert_eq!(pieces.pdf, whole.pdf);
    assert_numbered(&pieces.pdf);
}

#[test]
fn warnings_about_the_document_and_copies_come_before_the_many() {
    // More removed shapes than there is room for warnings.
    let mut content = NAME_LINE.to_string();
    for index in 0..1_100 {
        let y = 40.0 + f64::from(index) * 0.5;
        content += &format!(" 0 {y} m 600 {y} l 600 {} l f", y + 0.3);
    }
    let file = with_annotation(&content, "/Subtype/Text/Contents(For priya)")
        .catalog("/StructTreeRoot<</Type/StructTreeRoot>>/OpenAction<</S/JavaScript/JS(1)>>")
        .build();
    let output = redact(&file, &[name_area(), area(290.0, 0.0, 296.0, 800.0)]);
    assert_eq!(output.warnings.len(), MAX_REDACTION_WARNINGS);
    let codes = codes(&output);
    for code in ["tags_removed", "scripts_removed", "possible_copy_kept"] {
        assert_eq!(codes.iter().filter(|other| **other == code).count(), 1);
    }
    let order = |index: usize| {
        let warning = &output.warnings[index];
        (warning.page, warning.code, warning.kind, &warning.message)
    };
    assert!((1..codes.len()).all(|index| order(index - 1) <= order(index)));
}
