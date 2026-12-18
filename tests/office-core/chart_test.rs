//! Chart tests (DK-19). Every case runs in a Word, PowerPoint and Excel file
//! built by `testkit::chart_package` from the XML Office writes for a default
//! chart (the same XML as the failure list's probe files), changed one
//! option at a time.

use office_core::layout::{Item, Page, PathCommand, PathPaint, StrokeCap, WordDoc, layout_docx};
use office_core::pptx::{PptxDoc, render_pptx};
use office_core::testkit::chart_package;
use office_core::xlsx::{XlsxDoc, render_xlsx};
use office_core::{
    ConvertOptions, OfficeError, OfficeFormat, UnsupportedCode, convert, font_requests, profile,
};

const FORMATS: [OfficeFormat; 3] = [OfficeFormat::Docx, OfficeFormat::Pptx, OfficeFormat::Xlsx];
const C_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const MC_NS: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

/// The chart frame `chart_package` places, in points.
const FRAME: (f64, f64) = (432.0, 252.0);
/// Text sizes in Office's default chart XML: the title, and everything else.
const TITLE_PT: f64 = 18.62;
const TEXT_PT: f64 = 11.97;
const ACCENT1: (u8, u8, u8) = (0x44, 0x72, 0xC4);
const ACCENT2: (u8, u8, u8) = (0xED, 0x7D, 0x31);
const ACCENT3: (u8, u8, u8) = (0xA5, 0xA5, 0xA5);
const ACCENT4: (u8, u8, u8) = (0xFF, 0xC0, 0x00);

const CATS: [&str; 4] = ["Q1", "Q2", "Q3", "Q4"];
const NORTH: [f64; 4] = [12.0, 15.0, 9.0, 18.0];
const SOUTH: [f64; 4] = [9.0, 11.0, 14.0, 13.0];

const OFFICE_TXPR: &str = r#"<c:txPr><a:bodyPr rot="-60000000" spcFirstLastPara="1" vertOverflow="ellipsis" vert="horz" wrap="square" anchor="ctr" anchorCtr="1"/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="1197" b="0" i="0" u="none" strike="noStrike" kern="1200" baseline="0"><a:solidFill><a:schemeClr val="tx1"><a:lumMod val="65000"/><a:lumOff val="35000"/></a:schemeClr></a:solidFill><a:latin typeface="+mn-lt"/><a:ea typeface="+mn-ea"/><a:cs typeface="+mn-cs"/></a:defRPr></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr>"#;
const OFFICE_AXIS_LINE: &str = r#"<c:spPr><a:noFill/><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"><a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr>"#;
const OFFICE_NOFILL: &str = r#"<c:spPr><a:noFill/><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>"#;
const OFFICE_GRID: &str = r#"<c:majorGridlines><c:spPr><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"><a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr></c:majorGridlines>"#;
const OFFICE_DLBLS: &str = r#"<c:dLbls><c:showLegendKey val="0"/><c:showVal val="0"/><c:showCatName val="0"/><c:showSerName val="0"/><c:showPercent val="0"/><c:showBubbleSize val="0"/></c:dLbls>"#;
const OFFICE_TITLE: &str = r#"<c:title><c:overlay val="0"/><c:spPr><a:noFill/><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr><c:txPr><a:bodyPr rot="0" spcFirstLastPara="1" vertOverflow="ellipsis" vert="horz" wrap="square" anchor="ctr" anchorCtr="1"/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="1862" b="0" i="0" u="none" strike="noStrike" kern="1200" spc="0" baseline="0"><a:solidFill><a:schemeClr val="tx1"><a:lumMod val="65000"/><a:lumOff val="35000"/></a:schemeClr></a:solidFill><a:latin typeface="+mn-lt"/><a:ea typeface="+mn-ea"/><a:cs typeface="+mn-cs"/></a:defRPr></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr></c:title><c:autoTitleDeleted val="0"/>"#;
const OFFICE_SPACE: &str = r#"<c:spPr><a:solidFill><a:schemeClr val="bg1"/></a:solidFill><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"><a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr><c:txPr><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr/></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr>"#;

fn office_header() -> String {
    format!(
        r#"<c:date1904 val="0"/><c:lang val="en-US"/><c:roundedCorners val="0"/><mc:AlternateContent xmlns:mc="{MC_NS}"><mc:Choice Requires="c14" xmlns:c14="http://schemas.microsoft.com/office/drawing/2007/8/2/chart"><c14:style val="102"/></mc:Choice><mc:Fallback><c:style val="2"/></mc:Fallback></mc:AlternateContent>"#
    )
}

fn str_cache(values: &[&str]) -> String {
    let points: String = values
        .iter()
        .enumerate()
        .map(|(index, value)| format!(r#"<c:pt idx="{index}"><c:v>{value}</c:v></c:pt>"#))
        .collect();
    format!(
        r#"<c:strCache><c:ptCount val="{}"/>{points}</c:strCache>"#,
        values.len()
    )
}

fn num_cache(values: &[f64]) -> String {
    let points: String = values
        .iter()
        .enumerate()
        .map(|(index, value)| format!(r#"<c:pt idx="{index}"><c:v>{value}</c:v></c:pt>"#))
        .collect();
    format!(
        r#"<c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="{}"/>{points}</c:numCache>"#,
        values.len()
    )
}

/// One chart in Office's default XML, with the options the tests change.
#[derive(Clone)]
struct Spec {
    kind: &'static str,
    series: Vec<(&'static str, Vec<f64>)>,
    /// A scatter chart's x values.
    x_values: Vec<f64>,
    title: String,
    legend: Option<&'static str>,
    legend_overlay: bool,
    /// Inserted into every series after its name and formatting.
    ser_extra: String,
    /// Inserted into one series (0-based) after `ser_extra`.
    ser_extra_at: Option<(usize, String)>,
    /// The family's data-label block.
    dlbls: String,
    /// Inserted into the family after its data labels.
    fam_extra: String,
    val_extra: String,
    val_scaling_head: String,
    val_scaling: String,
    cat_orientation: &'static str,
    val_orientation: &'static str,
    grid: String,
    plot_sppr: String,
    space: String,
    scatter_style: &'static str,
    vary: bool,
    marker: Option<&'static str>,
    smooth: bool,
    no_series_line: bool,
    plain_series: bool,
    first_slice: u32,
}

impl Spec {
    fn new(kind: &'static str) -> Spec {
        Spec {
            kind,
            series: vec![("North", NORTH.to_vec()), ("South", SOUTH.to_vec())],
            x_values: vec![1.0, 2.0, 3.0, 4.0],
            title: OFFICE_TITLE.to_string(),
            legend: Some("b"),
            legend_overlay: false,
            ser_extra: String::new(),
            ser_extra_at: None,
            dlbls: OFFICE_DLBLS.to_string(),
            fam_extra: String::new(),
            val_extra: String::new(),
            val_scaling_head: String::new(),
            val_scaling: String::new(),
            cat_orientation: "minMax",
            val_orientation: "minMax",
            grid: OFFICE_GRID.to_string(),
            plot_sppr: OFFICE_NOFILL.to_string(),
            space: OFFICE_SPACE.to_string(),
            scatter_style: "lineMarker",
            vary: false,
            marker: None,
            smooth: false,
            no_series_line: false,
            plain_series: false,
            first_slice: 0,
        }
    }

    fn family(&self) -> &'static str {
        match self.kind {
            "col" | "bar" | "col-stacked" | "col-percent" | "bar-stacked" | "bar-percent" => "bar",
            "line" | "line-markers" | "line-smooth" => "line",
            "pie" | "doughnut" => "pie",
            "area" | "area-stacked" => "area",
            "scatter" => "scatter",
            other => panic!("unknown chart kind {other}"),
        }
    }

    fn series_xml(&self, i: usize, name: &str, values: &[f64]) -> String {
        let family = self.family();
        let accent = format!("accent{}", i + 1);
        let marker = match self.marker {
            None => r#"<c:marker><c:symbol val="none"/></c:marker>"#.to_string(),
            Some(symbol) => format!(
                r#"<c:marker><c:symbol val="{symbol}"/><c:size val="5"/><c:spPr><a:solidFill><a:schemeClr val="{accent}"/></a:solidFill><a:ln w="9525"><a:solidFill><a:schemeClr val="{accent}"/></a:solidFill></a:ln><a:effectLst/></c:spPr></c:marker>"#
            ),
        };
        let sppr = match family {
            "line" | "scatter" => {
                let line = if self.no_series_line {
                    r#"<a:ln w="25400" cap="rnd"><a:noFill/><a:round/></a:ln>"#.to_string()
                } else {
                    format!(
                        r#"<a:ln w="28575" cap="rnd"><a:solidFill><a:schemeClr val="{accent}"/></a:solidFill><a:round/></a:ln>"#
                    )
                };
                format!(r#"<c:spPr>{line}<a:effectLst/></c:spPr>{marker}"#)
            }
            "pie" => r#"<c:spPr><a:ln w="19050"><a:solidFill><a:schemeClr val="lt1"/></a:solidFill></a:ln><a:effectLst/></c:spPr>"#.to_string(),
            _ if self.plain_series => String::new(),
            _ => format!(
                r#"<c:spPr><a:solidFill><a:schemeClr val="{accent}"/></a:solidFill><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>"#
            ),
        };
        let col = ["B", "C", "D", "E"][i];
        let mut head = format!(
            r#"<c:idx val="{i}"/><c:order val="{i}"/><c:tx><c:strRef><c:f>Sheet1!${col}$1</c:f>{}</c:strRef></c:tx>{sppr}"#,
            str_cache(&[name])
        );
        if family == "bar" {
            head.push_str(r#"<c:invertIfNegative val="0"/>"#);
        }
        let mut extra = self.ser_extra.clone();
        if let Some((index, xml)) = &self.ser_extra_at
            && *index == i
        {
            extra.push_str(xml);
        }
        let smooth = if self.smooth { "1" } else { "0" };
        let body = if family == "scatter" {
            format!(
                r#"<c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$5</c:f>{}</c:numRef></c:xVal><c:yVal><c:numRef><c:f>Sheet1!${col}$2:${col}$5</c:f>{}</c:numRef></c:yVal><c:smooth val="{smooth}"/>"#,
                num_cache(&self.x_values),
                num_cache(values)
            )
        } else {
            let last = CATS.len() + 1;
            let mut body = format!(
                r#"<c:cat><c:strRef><c:f>Sheet1!$A$2:$A${last}</c:f>{}</c:strRef></c:cat><c:val><c:numRef><c:f>Sheet1!${col}$2:${col}${last}</c:f>{}</c:numRef></c:val>"#,
                str_cache(&CATS),
                num_cache(values)
            );
            if family == "line" {
                body.push_str(&format!(r#"<c:smooth val="{smooth}"/>"#));
            }
            body
        };
        let ext = format!(
            r#"<c:extLst><c:ext uri="{{C3380CC4-5D6E-409C-BE32-E72D297353CC}}" xmlns:c16="http://schemas.microsoft.com/office/drawing/2014/chart"><c16:uniqueId val="{{0000000{i}-0000-0000-0000-000000000000}}"/></c:ext></c:extLst>"#
        );
        format!("<c:ser>{head}{extra}{body}{ext}</c:ser>")
    }

    fn axes(&self, x_kind: &str, horizontal: bool) -> String {
        let (cat_pos, val_pos) = if horizontal { ("l", "b") } else { ("b", "l") };
        let cat_tail = if x_kind == "catAx" {
            r#"<c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/><c:noMultiLvlLbl val="0"/>"#
        } else {
            r#"<c:crossBetween val="midCat"/>"#
        };
        let between = if self.family() == "scatter" {
            "midCat"
        } else {
            "between"
        };
        format!(
            r#"<c:{x_kind}><c:axId val="111"/><c:scaling><c:orientation val="{}"/></c:scaling><c:delete val="0"/><c:axPos val="{cat_pos}"/><c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/>{OFFICE_AXIS_LINE}{OFFICE_TXPR}<c:crossAx val="222"/><c:crosses val="autoZero"/>{cat_tail}</c:{x_kind}><c:valAx><c:axId val="222"/><c:scaling>{}<c:orientation val="{}"/>{}</c:scaling><c:delete val="0"/><c:axPos val="{val_pos}"/>{}<c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/>{OFFICE_NOFILL}{OFFICE_TXPR}<c:crossAx val="111"/><c:crosses val="autoZero"/><c:crossBetween val="{between}"/>{}</c:valAx>"#,
            self.cat_orientation,
            self.val_scaling_head,
            self.val_orientation,
            self.val_scaling,
            self.grid,
            self.val_extra
        )
    }

    fn plot(&self) -> String {
        let family = self.family();
        let count = if family == "pie" {
            1
        } else {
            self.series.len()
        };
        let sers: String = self.series[..count]
            .iter()
            .enumerate()
            .map(|(i, (name, values))| self.series_xml(i, name, values))
            .collect();
        let ax = r#"<c:axId val="111"/><c:axId val="222"/>"#;
        let vary = if self.vary { "1" } else { "0" };
        let (dlbls, extra) = (&self.dlbls, &self.fam_extra);
        match family {
            "bar" => {
                let horizontal = self.kind.starts_with("bar");
                let grouping = if self.kind.ends_with("stacked") {
                    "stacked"
                } else if self.kind.ends_with("percent") {
                    "percentStacked"
                } else {
                    "clustered"
                };
                let overlap = if grouping == "clustered" {
                    "-27"
                } else {
                    "100"
                };
                let dir = if horizontal { "bar" } else { "col" };
                format!(
                    r#"<c:barChart><c:barDir val="{dir}"/><c:grouping val="{grouping}"/><c:varyColors val="{vary}"/>{sers}{dlbls}{extra}<c:gapWidth val="219"/><c:overlap val="{overlap}"/>{ax}</c:barChart>{}"#,
                    self.axes("catAx", horizontal)
                )
            }
            "line" => format!(
                r#"<c:lineChart><c:grouping val="standard"/><c:varyColors val="{vary}"/>{sers}{dlbls}{extra}<c:marker val="1"/>{ax}</c:lineChart>{}"#,
                self.axes("catAx", false)
            ),
            "pie" => {
                let (tag, hole) = if self.kind == "pie" {
                    ("pieChart", "")
                } else {
                    ("doughnutChart", r#"<c:holeSize val="75"/>"#)
                };
                format!(
                    r#"<c:{tag}><c:varyColors val="1"/>{sers}{dlbls}{extra}<c:firstSliceAng val="{}"/>{hole}</c:{tag}>"#,
                    self.first_slice
                )
            }
            "area" => {
                let grouping = if self.kind == "area-stacked" {
                    "stacked"
                } else {
                    "standard"
                };
                format!(
                    r#"<c:areaChart><c:grouping val="{grouping}"/><c:varyColors val="{vary}"/>{sers}{dlbls}{extra}{ax}</c:areaChart>{}"#,
                    self.axes("catAx", false)
                )
            }
            _ => format!(
                r#"<c:scatterChart><c:scatterStyle val="{}"/><c:varyColors val="{vary}"/>{sers}{dlbls}{extra}{ax}</c:scatterChart>{}"#,
                self.scatter_style,
                self.axes("valAx", false)
            ),
        }
    }

    fn xml(&self) -> String {
        chart_space(
            &self.title,
            &self.plot(),
            &self.plot_sppr,
            &self.legend_xml(),
            &self.space,
        )
    }

    fn legend_xml(&self) -> String {
        match self.legend {
            None => String::new(),
            Some(position) => format!(
                r#"<c:legend><c:legendPos val="{position}"/><c:overlay val="{}"/>{OFFICE_NOFILL}{OFFICE_TXPR}</c:legend>"#,
                u8::from(self.legend_overlay)
            ),
        }
    }
}

fn chart_space(title: &str, plot: &str, plot_sppr: &str, legend: &str, space: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}" xmlns:r="{R_NS}">{}<c:chart>{title}<c:plotArea><c:layout/>{plot}{plot_sppr}</c:plotArea>{legend}<c:plotVisOnly val="1"/><c:dispBlanksAs val="gap"/></c:chart>{space}</c:chartSpace>"#,
        office_header()
    )
}

/// A column chart of North plus a line of South, sharing the axes or with
/// the line on a second value axis; `line_family` swaps the line for
/// another family to build a mix outside the envelope.
fn office_combo(secondary: bool, line_family: &str) -> String {
    let bar = Spec::new("col");
    let line = Spec {
        marker: Some("circle"),
        ..Spec::new("line")
    };
    let bar_series = bar.series_xml(0, "North", &NORTH);
    let line_series = if line_family == "lineChart" {
        line.series_xml(1, "South", &SOUTH)
    } else {
        Spec::new("area").series_xml(1, "South", &SOUTH)
    };
    let line_axes = if secondary {
        r#"<c:axId val="333"/><c:axId val="444"/>"#
    } else {
        r#"<c:axId val="111"/><c:axId val="222"/>"#
    };
    let grouping = r#"<c:grouping val="standard"/>"#;
    let marker = if line_family == "lineChart" {
        r#"<c:marker val="1"/>"#
    } else {
        ""
    };
    let mut plot = format!(
        r#"<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{bar_series}{OFFICE_DLBLS}<c:gapWidth val="219"/><c:overlap val="-27"/><c:axId val="111"/><c:axId val="222"/></c:barChart><c:{line_family}>{grouping}<c:varyColors val="0"/>{line_series}{OFFICE_DLBLS}{marker}{line_axes}</c:{line_family}>{}"#,
        bar.axes("catAx", false)
    );
    if secondary {
        plot.push_str(&format!(
            r#"<c:catAx><c:axId val="333"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="1"/><c:axPos val="b"/><c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="out"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/><c:crossAx val="444"/><c:crosses val="autoZero"/><c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/><c:noMultiLvlLbl val="0"/></c:catAx><c:valAx><c:axId val="444"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="r"/><c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="out"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/>{OFFICE_NOFILL}{OFFICE_TXPR}<c:crossAx val="333"/><c:crosses val="max"/><c:crossBetween val="between"/></c:valAx>"#
        ));
    }
    let legend = Spec::new("col").legend_xml();
    chart_space(OFFICE_TITLE, &plot, OFFICE_NOFILL, &legend, OFFICE_SPACE)
}

/// A chart family outside the envelope, in the plain XML the probe files use.
fn plain_family(family: &str) -> String {
    let series = |extra: &str| {
        format!(
            r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>North</c:v></c:tx><c:cat><c:strLit><c:ptCount val="4"/><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt><c:pt idx="3"><c:v>Q4</c:v></c:pt></c:strLit></c:cat><c:val><c:numLit><c:formatCode>General</c:formatCode><c:ptCount val="4"/><c:pt idx="0"><c:v>12</c:v></c:pt><c:pt idx="1"><c:v>15</c:v></c:pt><c:pt idx="2"><c:v>9</c:v></c:pt><c:pt idx="3"><c:v>18</c:v></c:pt></c:numLit></c:val>{extra}</c:ser>"#
        )
    };
    let ax = r#"<c:axId val="111"/><c:axId val="222"/>"#;
    let axes = r#"<c:catAx><c:axId val="111"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:crossAx val="222"/></c:catAx><c:valAx><c:axId val="222"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:crossAx val="111"/></c:valAx>"#;
    let plot = match family {
        "bubbleChart" => format!(
            r#"<c:bubbleChart><c:varyColors val="0"/><c:ser><c:idx val="0"/><c:order val="0"/><c:xVal><c:numLit><c:ptCount val="1"/><c:pt idx="0"><c:v>1</c:v></c:pt></c:numLit></c:xVal><c:yVal><c:numLit><c:ptCount val="1"/><c:pt idx="0"><c:v>2</c:v></c:pt></c:numLit></c:yVal><c:bubbleSize><c:numLit><c:ptCount val="1"/><c:pt idx="0"><c:v>3</c:v></c:pt></c:numLit></c:bubbleSize></c:ser><c:bubbleScale val="100"/>{ax}</c:bubbleChart>{}"#,
            axes.replace("catAx", "valAx")
        ),
        "radarChart" => format!(
            r#"<c:radarChart><c:radarStyle val="marker"/><c:varyColors val="0"/>{}{ax}</c:radarChart>{axes}"#,
            series("")
        ),
        "stockChart" => format!(
            r#"<c:stockChart>{}{}{}<c:hiLowLines/>{ax}</c:stockChart>{axes}"#,
            series(""),
            series(""),
            series("")
        ),
        "surfaceChart" | "surface3DChart" => format!(
            r#"<c:{family}><c:wireframe val="0"/>{}{}{ax}<c:axId val="333"/></c:{family}>{axes}<c:serAx><c:axId val="333"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:crossAx val="222"/></c:serAx>"#,
            series(""),
            series("")
        ),
        "bar3DChart" => format!(
            r#"<c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{}<c:gapWidth val="150"/><c:shape val="box"/>{ax}<c:axId val="0"/></c:bar3DChart>{axes}"#,
            series("")
        ),
        "line3DChart" => format!(
            r#"<c:line3DChart><c:grouping val="standard"/><c:varyColors val="0"/>{}{ax}<c:axId val="0"/></c:line3DChart>{axes}"#,
            series("")
        ),
        "area3DChart" => format!(
            r#"<c:area3DChart><c:grouping val="standard"/><c:varyColors val="0"/>{}{ax}<c:axId val="0"/></c:area3DChart>{axes}"#,
            series("")
        ),
        "pie3DChart" => format!(
            r#"<c:pie3DChart><c:varyColors val="1"/>{}</c:pie3DChart>"#,
            series("")
        ),
        "ofPieChart" => format!(
            r#"<c:ofPieChart><c:ofPieType val="pie"/><c:varyColors val="1"/>{}<c:gapWidth val="100"/><c:secondPieSize val="75"/></c:ofPieChart>"#,
            series("")
        ),
        other => panic!("unknown family {other}"),
    };
    let view = if family.contains("3D") {
        r#"<c:view3D><c:rotX val="15"/><c:rotY val="20"/><c:rAngAx val="1"/></c:view3D>"#
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}" xmlns:r="{R_NS}"><c:chart>{view}<c:plotArea><c:layout/>{plot}</c:plotArea><c:legend><c:legendPos val="r"/><c:overlay val="0"/></c:legend></c:chart></c:chartSpace>"#
    )
}

// ---------------------------------------------------------------- checks

/// Asserts that `bytes` converts, that the profile agrees, and that both
/// report the same `chart_style_omitted` warnings, which it returns.
fn converts(format: OfficeFormat, bytes: &[u8], label: &str) -> Vec<String> {
    let prof = profile(bytes, format).unwrap_or_else(|error| panic!("{label} {format:?}: {error}"));
    assert!(
        prof.supported,
        "{label} {format:?} refused: {:?}",
        prof.reasons
    );
    let out = convert(bytes, format, &ConvertOptions::default())
        .unwrap_or_else(|error| panic!("{label} {format:?} did not convert: {error:?}"));
    let omitted = |warnings: &[office_core::profile::Warning]| {
        let mut details: Vec<String> = warnings
            .iter()
            .filter(|warning| warning.code == "chart_style_omitted")
            .map(|warning| warning.detail.clone())
            .collect();
        details.sort();
        details
    };
    assert_eq!(
        omitted(&prof.warnings),
        omitted(&out.warnings),
        "{label} {format:?}: profile and convert warnings differ"
    );
    omitted(&prof.warnings)
}

/// Asserts that `bytes` fails with `chart` in both the profile and
/// `convert`, and returns the detail.
fn refuses(format: OfficeFormat, bytes: &[u8], label: &str) -> String {
    let prof = profile(bytes, format).unwrap_or_else(|error| panic!("{label} {format:?}: {error}"));
    assert!(!prof.supported, "{label} {format:?} converted");
    let reason = prof.reasons.first().expect("a reason");
    assert_eq!(
        reason.code,
        UnsupportedCode::Chart,
        "{label} {format:?}: {:?}",
        prof.reasons
    );
    match convert(bytes, format, &ConvertOptions::default()) {
        Err(OfficeError::Unsupported { code, detail }) => {
            assert_eq!(code, UnsupportedCode::Chart, "{label} {format:?}");
            assert_eq!(detail, reason.detail, "{label} {format:?}");
        }
        other => panic!("{label} {format:?}: convert gave {other:?}"),
    }
    reason.detail.clone()
}

fn first_page(format: OfficeFormat, bytes: &[u8]) -> Page {
    let opts = ConvertOptions::default();
    let laid = match format {
        OfficeFormat::Docx => {
            layout_docx(&WordDoc::open(bytes, &opts).unwrap())
                .unwrap()
                .0
        }
        OfficeFormat::Pptx => {
            render_pptx(&PptxDoc::open(bytes, &opts).unwrap())
                .unwrap()
                .0
        }
        OfficeFormat::Xlsx => {
            render_xlsx(&XlsxDoc::open(bytes, &opts).unwrap())
                .unwrap()
                .0
        }
    };
    laid.pages.into_iter().next().expect("a page")
}

#[derive(Debug, Clone)]
struct Glyph {
    x: f64,
    y: f64,
    advance: f64,
    size: f64,
    ch: char,
    color: (u8, u8, u8),
}

#[derive(Debug, Clone)]
struct Box2 {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    fill: Option<(u8, u8, u8)>,
}

#[derive(Debug, Clone)]
struct Pen {
    width: f64,
    color: (u8, u8, u8),
    dash: Option<Vec<f64>>,
    cap: Option<StrokeCap>,
}

/// A drawn path: its offset, commands, paint and line cap.
type PathRecord = (f64, f64, Vec<PathCommand>, PathPaint, Option<StrokeCap>);

#[derive(Default)]
struct Scene {
    glyphs: Vec<Glyph>,
    rects: Vec<Box2>,
    pens: Vec<Pen>,
    paths: Vec<PathRecord>,
}

fn scene(page: &Page) -> Scene {
    fn rgb(color: &office_core::oxml::Rgba) -> (u8, u8, u8) {
        (color.r, color.g, color.b)
    }
    fn walk(x: f64, y: f64, item: &Item, cap: Option<StrokeCap>, out: &mut Scene) {
        match item {
            Item::Glyphs(run) => {
                let mut cursor = x;
                for glyph in &run.glyphs {
                    if glyph.y_offset_pt < -1.0e99 {
                        continue;
                    }
                    out.glyphs.push(Glyph {
                        x: cursor + glyph.x_offset_pt,
                        y,
                        advance: glyph.advance_pt,
                        size: run.size_pt,
                        ch: glyph.ch,
                        color: rgb(&run.color),
                    });
                    cursor += glyph.advance_pt;
                }
            }
            Item::Rect {
                w_pt,
                h_pt,
                fill,
                stroke,
            } => {
                out.rects.push(Box2 {
                    x,
                    y,
                    w: *w_pt,
                    h: *h_pt,
                    fill: fill.as_ref().map(rgb),
                });
                if let Some(stroke) = stroke {
                    out.pens.push(Pen {
                        width: stroke.width_pt,
                        color: rgb(&stroke.color),
                        dash: stroke.dash.clone(),
                        cap,
                    });
                }
            }
            Item::Line { stroke, .. } => out.pens.push(Pen {
                width: stroke.width_pt,
                color: rgb(&stroke.color),
                dash: stroke.dash.clone(),
                cap,
            }),
            Item::Path { commands, paint } => {
                if let Some(stroke) = &paint.stroke {
                    out.pens.push(Pen {
                        width: stroke.width_pt,
                        color: rgb(&stroke.color),
                        dash: stroke.dash.clone(),
                        cap,
                    });
                }
                out.paths.push((x, y, commands.clone(), paint.clone(), cap));
            }
            Item::Styled { style, items } => {
                for child in items {
                    walk(
                        x + child.x_pt,
                        y + child.y_pt,
                        &child.item,
                        style.line_cap.or(cap),
                        out,
                    );
                }
            }
            Item::Clip { items, .. } => {
                for child in items {
                    walk(x + child.x_pt, y + child.y_pt, &child.item, cap, out);
                }
            }
            Item::Transform { item, .. } => walk(x, y, item, cap, out),
            _ => {}
        }
    }
    let mut out = Scene::default();
    for positioned in &page.items {
        walk(
            positioned.x_pt,
            positioned.y_pt,
            &positioned.item,
            None,
            &mut out,
        );
    }
    out
}

/// The chart's scene: everything inside the chart frame (the chart area is
/// the first rectangle of the frame's size).
fn chart_scene(format: OfficeFormat, bytes: &[u8]) -> Scene {
    let page = first_page(format, bytes);
    let mut all = scene(&page);
    let frame = all
        .rects
        .iter()
        .find(|rect| (rect.w - FRAME.0).abs() < 0.01 && (rect.h - FRAME.1).abs() < 0.01)
        .cloned()
        .unwrap_or_else(|| panic!("{format:?}: no chart area in {:?}", all.rects));
    let inside = |x: f64, y: f64| {
        x >= frame.x - 0.01
            && x <= frame.x + frame.w + 0.01
            && y >= frame.y - 0.01
            && y <= frame.y + frame.h + 0.01
    };
    all.glyphs.retain(|glyph| inside(glyph.x, glyph.y));
    for glyph in &mut all.glyphs {
        glyph.x -= frame.x;
        glyph.y -= frame.y;
    }
    all.rects.retain(|rect| inside(rect.x, rect.y));
    for rect in &mut all.rects {
        rect.x -= frame.x;
        rect.y -= frame.y;
    }
    all
}

fn text_at(scene: &Scene, size: f64) -> String {
    scene
        .glyphs
        .iter()
        .filter(|glyph| (glyph.size - size).abs() < 0.005)
        .map(|glyph| glyph.ch)
        .collect()
}

#[derive(Debug, Clone)]
struct Word {
    text: String,
    x: f64,
    y: f64,
    size: f64,
}

/// Runs of glyphs that sit side by side on one baseline.
fn words_of(scene: &Scene) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    let mut end = f64::NAN;
    for glyph in &scene.glyphs {
        let continues = words.last().is_some_and(|word| {
            (word.y - glyph.y).abs() < 0.01
                && (word.size - glyph.size).abs() < 0.005
                && (end - glyph.x).abs() < 0.05
        });
        if continues {
            words.last_mut().expect("a word").text.push(glyph.ch);
        } else {
            words.push(Word {
                text: glyph.ch.to_string(),
                x: glyph.x,
                y: glyph.y,
                size: glyph.size,
            });
        }
        end = glyph.x + glyph.advance;
    }
    words
}

fn word<'a>(words: &'a [Word], text: &str, label: &str) -> &'a Word {
    words
        .iter()
        .find(|word| word.text == text)
        .unwrap_or_else(|| panic!("{label}: no {text:?} in {:?}", words))
}

fn count(words: &[Word], text: &str) -> usize {
    words.iter().filter(|word| word.text == text).count()
}

/// Bars of one colour, in drawing order.
fn bars(scene: &Scene, color: (u8, u8, u8)) -> Vec<Box2> {
    scene
        .rects
        .iter()
        .filter(|rect| rect.fill == Some(color) && rect.w > 0.0 && rect.h > 0.0)
        .cloned()
        .collect()
}

fn close(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 1e-6 * expected.abs().max(1.0),
        "{what}: {actual} != {expected}"
    );
}

/// The numbers among `words` that `keep` picks, lowest first: a chart's
/// value-axis labels when it shows no data labels.
fn numbers(words: &[Word], keep: impl Fn(&Word) -> bool) -> Vec<f64> {
    let mut numbers: Vec<f64> = words
        .iter()
        .filter(|word| keep(word))
        .filter_map(|word| word.text.parse().ok())
        .collect();
    numbers.sort_by(f64::total_cmp);
    numbers
}

/// `count` values from `from` in steps of `step`, as labels show them.
fn ladder(from: f64, step: f64, count: usize) -> Vec<f64> {
    (0..count)
        .map(|index| ((from + step * index as f64) * 1e9).round() / 1e9)
        .collect()
}

/// Asserts that each chart converts in every format with exactly the
/// value-axis labels expected.
fn assert_value_labels(cases: &[(&str, Spec, Vec<f64>)]) {
    for format in FORMATS {
        for (label, spec, expected) in cases {
            let bytes = chart_package(format, &spec.xml());
            converts(format, &bytes, label);
            let words = words_of(&chart_scene(format, &bytes));
            assert_eq!(
                numbers(&words, |_| true),
                *expected,
                "{label} {format:?}: value-axis labels"
            );
        }
    }
}

// ---------------------------------------------------------------- types

#[test]
fn office_default_chart_types_convert_with_the_files_text_sizes() {
    let mut specs: Vec<(String, Spec)> = [
        "col",
        "col-stacked",
        "col-percent",
        "bar",
        "bar-stacked",
        "bar-percent",
        "line",
        "area",
        "area-stacked",
        "pie",
        "doughnut",
    ]
    .into_iter()
    .map(|kind| (kind.to_string(), Spec::new(kind)))
    .collect();
    specs.push((
        "line with markers".into(),
        Spec {
            marker: Some("circle"),
            ..Spec::new("line")
        },
    ));
    specs.push((
        "smoothed line".into(),
        Spec {
            smooth: true,
            ..Spec::new("line")
        },
    ));
    for style in ["lineMarker", "line", "marker", "smooth", "smoothMarker"] {
        specs.push((
            format!("scatter {style}"),
            Spec {
                scatter_style: style,
                marker: style.contains("arker").then_some("circle"),
                smooth: style.starts_with("smooth"),
                no_series_line: style == "marker",
                ..Spec::new("scatter")
            },
        ));
    }
    for (label, spec) in specs {
        let xml = spec.xml();
        for format in FORMATS {
            let bytes = chart_package(format, &xml);
            let omitted = converts(format, &bytes, &label);
            assert!(omitted.is_empty(), "{label} {format:?}: {omitted:?}");
            let scene = chart_scene(format, &bytes);
            let pie = spec.family() == "pie";
            let title = if pie { "North" } else { "Chart Title" };
            assert_eq!(text_at(&scene, TITLE_PT), title, "{label} {format:?}");
            let words = words_of(&scene);
            let legend: &[&str] = if pie { &CATS } else { &["North", "South"] };
            for entry in legend {
                assert_eq!(
                    word(&words, entry, &label).size,
                    TEXT_PT,
                    "{label} {format:?} legend"
                );
            }
            if !pie {
                let axis_labels: &[&str] = if spec.family() == "scatter" {
                    &["1", "4"]
                } else {
                    &CATS
                };
                for axis_label in axis_labels {
                    assert_eq!(
                        word(&words, axis_label, &label).size,
                        TEXT_PT,
                        "{label} {format:?} axis label"
                    );
                }
                let zero = if spec.kind.ends_with("percent") {
                    "0%"
                } else {
                    "0"
                };
                assert_eq!(
                    word(&words, zero, &label).size,
                    TEXT_PT,
                    "{label} {format:?} value axis"
                );
            }
            let other: Vec<&Glyph> = scene
                .glyphs
                .iter()
                .filter(|glyph| {
                    (glyph.size - TITLE_PT).abs() > 0.005 && (glyph.size - TEXT_PT).abs() > 0.005
                })
                .collect();
            assert!(
                other.is_empty(),
                "{label} {format:?}: text at other sizes {other:?}"
            );
        }
    }
}

#[test]
fn line_and_scatter_styles_draw_their_lines_markers_and_curves() {
    for format in FORMATS {
        let line = Spec::new("line");
        let scene = chart_scene(format, &chart_package(format, &line.xml()));
        assert!(
            scene.pens.iter().any(|pen| pen.color == ACCENT1
                && (pen.width - 2.25).abs() < 1e-9
                && pen.cap == Some(StrokeCap::Round)),
            "{format:?}: the series line keeps width 2.25 pt and round caps: {:?}",
            scene.pens
        );
        let smooth = Spec {
            smooth: true,
            ..Spec::new("line")
        };
        let scene = chart_scene(format, &chart_package(format, &smooth.xml()));
        assert!(
            scene.paths.iter().any(|(_, _, commands, paint, _)| paint
                .stroke
                .as_ref()
                .is_some_and(|stroke| (stroke.color.r, stroke.color.g, stroke.color.b) == ACCENT1)
                && commands
                    .iter()
                    .any(|command| matches!(command, PathCommand::CubicTo { .. }))),
            "{format:?}: a smoothed line is drawn with curves"
        );
        let markers = Spec {
            scatter_style: "marker",
            marker: Some("circle"),
            no_series_line: true,
            ..Spec::new("scatter")
        };
        let scene = chart_scene(format, &chart_package(format, &markers.xml()));
        let filled_markers = scene
            .paths
            .iter()
            .filter(|(_, _, _, paint, _)| {
                paint
                    .fill
                    .is_some_and(|fill| (fill.r, fill.g, fill.b) == ACCENT1)
            })
            .count();
        assert!(
            filled_markers >= 4,
            "{format:?}: four circle markers, found {filled_markers}"
        );
        assert!(
            !scene
                .pens
                .iter()
                .any(|pen| pen.color == ACCENT1 && (pen.width - 2.25).abs() < 1e-9),
            "{format:?}: a marker-only scatter has no line"
        );
    }
}

// ---------------------------------------------------------------- Office defaults

#[test]
fn bar_width_follows_gap_width_and_overlap() {
    for format in FORMATS {
        let clustered = Spec {
            legend: None,
            ..Spec::new("col")
        };
        let bytes = chart_package(format, &clustered.xml());
        converts(format, &bytes, "clustered");
        let scene = chart_scene(format, &bytes);
        let (north, south) = (bars(&scene, ACCENT1), bars(&scene, ACCENT2));
        assert_eq!((north.len(), south.len()), (4, 4), "{format:?}");
        let step = north[1].x - north[0].x;
        // w = category width / (n − (n − 1)·overlap/100 + gap/100), n = 2.
        close(
            north[0].w,
            step / (2.0 + 0.27 + 2.19),
            "clustered bar width",
        );
        close(
            south[0].x - north[0].x,
            1.27 * north[0].w,
            "clustered series step",
        );

        let stacked = Spec {
            legend: None,
            ..Spec::new("col-stacked")
        };
        let bytes = chart_package(format, &stacked.xml());
        converts(format, &bytes, "stacked");
        let scene = chart_scene(format, &bytes);
        let (north, south) = (bars(&scene, ACCENT1), bars(&scene, ACCENT2));
        let step = north[1].x - north[0].x;
        close(north[0].w, step / (1.0 + 2.19), "stacked bar width");
        close(south[0].x, north[0].x, "stacked bars share a slot");
        close(south[0].y + south[0].h, north[0].y, "South stacks on North");

        let horizontal = Spec {
            legend: None,
            ..Spec::new("bar")
        };
        let bytes = chart_package(format, &horizontal.xml());
        converts(format, &bytes, "bar");
        let scene = chart_scene(format, &bytes);
        let (north, south) = (bars(&scene, ACCENT1), bars(&scene, ACCENT2));
        let step = north[0].y - north[1].y;
        assert!(
            step > 0.0,
            "{format:?}: the first category is at the bottom"
        );
        close(north[0].h, step / (2.0 + 0.27 + 2.19), "bar height");
        close(
            north[0].y - south[0].y,
            1.27 * north[0].h,
            "bar series step",
        );
    }
}

#[test]
fn styling_the_engine_cannot_match_is_left_out_with_a_warning() {
    let gradient = r#"<c:spPr><a:gradFill rotWithShape="1"><a:gsLst><a:gs pos="0"><a:srgbClr val="FFFFFF"/></a:gs><a:gs pos="100000"><a:srgbClr val="DDEBF7"/></a:gs></a:gsLst><a:lin ang="5400000" scaled="1"/></a:gradFill><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>"#;
    let shadow = OFFICE_SPACE.replace(
        "<a:effectLst/>",
        r#"<a:effectLst><a:outerShdw blurRad="50800" dist="38100" dir="2700000" algn="tl" rotWithShape="0"><a:prstClr val="black"><a:alpha val="40000"/></a:prstClr></a:outerShdw></a:effectLst>"#,
    );
    let spec = Spec {
        plot_sppr: gradient.to_string(),
        space: shadow,
        legend: None,
        ..Spec::new("col")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &spec.xml());
        let omitted = converts(format, &bytes, "gradient plot area");
        assert!(
            omitted
                .iter()
                .any(|detail| detail.contains("gradient") && detail.contains("plot area")),
            "{format:?}: {omitted:?}"
        );
        assert!(
            omitted
                .iter()
                .any(|detail| detail.contains("shadow") && detail.contains("chart area")),
            "{format:?}: {omitted:?}"
        );
        let scene = chart_scene(format, &bytes);
        assert_eq!(
            bars(&scene, ACCENT1).len(),
            4,
            "{format:?}: the data is drawn"
        );
    }
}

#[test]
fn chart_part_text_and_lines_keep_size_bold_colour_typeface_width_and_dash() {
    let title = r#"<c:title><c:tx><c:rich><a:bodyPr rot="0"/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="1400" b="0"/></a:pPr><a:r><a:rPr lang="en-US" sz="2400" b="1"><a:solidFill><a:srgbClr val="C00000"/></a:solidFill><a:latin typeface="Georgia"/></a:rPr><a:t>Revenue</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title><c:autoTitleDeleted val="0"/>"#;
    let grid = r#"<c:majorGridlines><c:spPr><a:ln w="19050"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill><a:prstDash val="dash"/></a:ln></c:spPr></c:majorGridlines>"#;
    let spec = Spec {
        title: title.to_string(),
        grid: grid.to_string(),
        ..Spec::new("col")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &spec.xml());
        converts(format, &bytes, "formatted title");
        let scene = chart_scene(format, &bytes);
        let words = words_of(&scene);
        let revenue = word(&words, "Revenue", "title");
        assert_eq!(revenue.size, 24.0, "{format:?}");
        assert!(
            scene
                .glyphs
                .iter()
                .filter(|glyph| glyph.size == 24.0)
                .all(|glyph| glyph.color == (0xC0, 0, 0)),
            "{format:?}: the title keeps its colour"
        );
        let axis_colour = (89, 89, 89);
        assert_eq!(
            scene
                .glyphs
                .iter()
                .find(|glyph| glyph.ch == 'Q')
                .map(|glyph| glyph.color),
            Some(axis_colour),
            "{format:?}: axis text keeps tx1 at 65 %"
        );
        assert!(
            scene.pens.iter().any(|pen| pen.color == (255, 0, 0)
                && (pen.width - 1.5).abs() < 1e-9
                && pen.dash.as_deref() == Some(&[6.0, 4.5][..])),
            "{format:?}: gridlines keep width, colour and dash: {:?}",
            scene.pens
        );
        let requests = font_requests(&bytes, format, &ConvertOptions::default()).unwrap();
        assert!(
            requests
                .iter()
                .any(|request| request.family == "Georgia" && request.weight == 700),
            "{format:?}: {requests:?}"
        );
    }
}

// ---------------------------------------------------------------- options

#[test]
fn negative_values_draw_below_the_zero_line() {
    let spec = Spec {
        series: vec![
            ("North", vec![12.0, -5.0, 9.0, 18.0]),
            ("South", vec![-3.0, 11.0, 14.0, 13.0]),
        ],
        legend: None,
        ..Spec::new("col")
    };
    let line = Spec {
        series: vec![("North", vec![12.0, -5.0, 9.0, 18.0])],
        ..Spec::new("line")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &spec.xml());
        converts(format, &bytes, "negative columns");
        let scene = chart_scene(format, &bytes);
        let north = bars(&scene, ACCENT1);
        assert_eq!(north.len(), 4, "{format:?}");
        let zero = north[0].y + north[0].h;
        close(
            north[1].y,
            zero,
            "the negative bar hangs from the zero line",
        );
        close(north[2].y + north[2].h, zero, "positive bars stand on it");
        assert!(text_at(&scene, TEXT_PT).contains("-5"), "{format:?}");

        let bytes = chart_package(format, &line.xml());
        converts(format, &bytes, "negative line");
    }
}

#[test]
fn axis_minimum_maximum_and_major_unit_set_the_scale() {
    let bounded = Spec {
        val_scaling: r#"<c:max val="20"/><c:min val="5"/>"#.into(),
        legend: None,
        ..Spec::new("col")
    };
    let unit = Spec {
        val_extra: r#"<c:majorUnit val="5"/>"#.into(),
        legend: None,
        ..Spec::new("col")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &bounded.xml());
        converts(format, &bytes, "min and max");
        let scene = chart_scene(format, &bytes);
        let north = bars(&scene, ACCENT1);
        close(
            north[3].h / north[2].h,
            13.0 / 4.0,
            "bars start at the minimum",
        );
        // The labels start at the minimum, in the round unit for 5..20.
        assert_eq!(
            numbers(&words_of(&scene), |_| true),
            ladder(5.0, 2.0, 8),
            "{format:?}: min and max"
        );

        let bytes = chart_package(format, &unit.xml());
        converts(format, &bytes, "major unit");
        let scene = chart_scene(format, &bytes);
        let north = bars(&scene, ACCENT1);
        close(north[3].h / north[2].h, 2.0, "bars start at zero");
        let words = words_of(&scene);
        for tick in ["0", "5", "10", "15", "20"] {
            word(&words, tick, "major unit");
        }
    }
}

#[test]
fn reversed_axes_draw_from_the_other_end() {
    let categories = Spec {
        cat_orientation: "maxMin",
        ..Spec::new("col")
    };
    let values = Spec {
        val_orientation: "maxMin",
        legend: None,
        ..Spec::new("col")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &categories.xml());
        converts(format, &bytes, "reversed categories");
        let scene = chart_scene(format, &bytes);
        let words = words_of(&scene);
        assert!(
            word(&words, "Q1", "reversed").x > word(&words, "Q4", "reversed").x,
            "{format:?}: Q1 is drawn on the right"
        );

        let bytes = chart_package(format, &values.xml());
        converts(format, &bytes, "reversed values");
        let scene = chart_scene(format, &bytes);
        let north = bars(&scene, ACCENT1);
        assert!(
            north
                .windows(2)
                .all(|pair| (pair[0].y - pair[1].y).abs() < 1e-9),
            "{format:?}: bars hang from the top: {north:?}"
        );
    }
}

#[test]
fn every_legend_position_places_the_legend() {
    for format in FORMATS {
        let mut right_y = None;
        for position in ["r", "l", "t", "b", "tr"] {
            let spec = Spec {
                legend: Some(position),
                ..Spec::new("col")
            };
            let bytes = chart_package(format, &spec.xml());
            converts(format, &bytes, position);
            let scene = chart_scene(format, &bytes);
            let words = words_of(&scene);
            let north = word(&words, "North", position);
            let (q1, q4) = (word(&words, "Q1", position), word(&words, "Q4", position));
            let title_y = scene
                .glyphs
                .iter()
                .find(|glyph| glyph.size == TITLE_PT)
                .map(|glyph| glyph.y)
                .expect("title");
            match position {
                "r" => {
                    assert!(north.x > q4.x, "{format:?} r");
                    right_y = Some(north.y);
                }
                "l" => assert!(north.x < q1.x, "{format:?} l"),
                "t" => assert!(north.y > title_y && north.y < q1.y, "{format:?} t"),
                "b" => assert!(north.y > q1.y, "{format:?} b"),
                _ => {
                    assert!(north.x > q4.x, "{format:?} tr");
                    assert!(
                        north.y < right_y.expect("r first"),
                        "{format:?}: tr sits above r"
                    );
                }
            }
        }
        let overlay = Spec {
            legend: Some("r"),
            legend_overlay: true,
            ..Spec::new("col")
        };
        converts(format, &chart_package(format, &overlay.xml()), "overlay");
    }
}

#[test]
fn data_labels_show_values_categories_percents_and_series_names() {
    let labels = |flags: &str| {
        format!(
            r#"<c:dLbls><c:spPr><a:noFill/><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>{OFFICE_TXPR}<c:showLegendKey val="0"/>{flags}<c:showBubbleSize val="0"/></c:dLbls>"#
        )
    };
    let off = |name: &str| format!(r#"<c:{name} val="0"/>"#);
    let on = |name: &str| format!(r#"<c:{name} val="1"/>"#);
    let values = Spec {
        dlbls: labels(&format!(
            "{}{}{}{}",
            on("showVal"),
            off("showCatName"),
            off("showSerName"),
            off("showPercent")
        )),
        ..Spec::new("col")
    };
    let categories = Spec {
        dlbls: labels(&format!(
            "{}{}{}{}",
            off("showVal"),
            on("showCatName"),
            off("showSerName"),
            off("showPercent")
        )),
        ..Spec::new("col")
    };
    let names = Spec {
        dlbls: labels(&format!(
            "{}{}{}{}",
            off("showVal"),
            off("showCatName"),
            on("showSerName"),
            off("showPercent")
        )),
        ..Spec::new("col")
    };
    let percents = Spec {
        dlbls: labels(&format!(
            "{}{}{}{}<c:separator>; </c:separator>",
            off("showVal"),
            on("showCatName"),
            off("showSerName"),
            on("showPercent")
        )),
        ..Spec::new("pie")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &values.xml());
        converts(format, &bytes, "values");
        let words = words_of(&chart_scene(format, &bytes));
        word(&words, "12", "values");
        word(&words, "15", "values");

        let bytes = chart_package(format, &categories.xml());
        converts(format, &bytes, "categories");
        let words = words_of(&chart_scene(format, &bytes));
        assert_eq!(count(&words, "Q1"), 3, "{format:?}: axis plus two labels");

        let bytes = chart_package(format, &names.xml());
        converts(format, &bytes, "series names");
        let words = words_of(&chart_scene(format, &bytes));
        assert_eq!(
            count(&words, "North"),
            5,
            "{format:?}: legend plus four labels"
        );

        let bytes = chart_package(format, &percents.xml());
        converts(format, &bytes, "percents");
        let words = words_of(&chart_scene(format, &bytes));
        // 12, 15, 9 and 18 of 54.
        for label in ["Q1; 22%", "Q2; 28%", "Q3; 17%", "Q4; 33%"] {
            word(&words, label, "percents");
        }
    }
}

#[test]
fn vary_colors_gives_each_point_its_own_colour() {
    let spec = Spec {
        series: vec![("North", NORTH.to_vec())],
        plain_series: true,
        vary: true,
        ..Spec::new("col")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &spec.xml());
        converts(format, &bytes, "vary colours");
        let scene = chart_scene(format, &bytes);
        for accent in [ACCENT1, ACCENT2, ACCENT3, ACCENT4] {
            assert!(
                !bars(&scene, accent).is_empty(),
                "{format:?}: no bar in {accent:?}"
            );
        }
        let words = words_of(&scene);
        assert_eq!(
            count(&words, "Q1"),
            2,
            "{format:?}: the legend lists points"
        );
    }
}

// ---------------------------------------------------------------- automatic scales

// Office's automatic value axis (Microsoft KB 214075, as corrected and tested
// by Peltier Tech): the maximum is the first major unit above
// Ymax + (Ymax − Ymin)/20, the minimum is zero unless Ymin is at least 5/6
// of Ymax, and the major unit is round.

#[test]
fn automatic_scale_rounds_negative_columns_out_to_whole_units() {
    let negative = Spec {
        series: vec![
            ("North", vec![12.0, -5.0, 9.0, 18.0]),
            ("South", vec![-3.0, 11.0, 14.0, 13.0]),
        ],
        legend: None,
        ..Spec::new("col")
    };
    // −5 − 23/20 rounds down to −10 and 18 + 23/20 up to 20, in fives.
    assert_value_labels(&[("negative columns", negative, ladder(-10.0, 5.0, 7))]);
}

#[test]
fn automatic_scale_starts_positive_data_at_zero() {
    // 9..18: 9 is under 5/6 of 18, so the axis starts at zero; 18 + 9/20
    // rounds up to 20. On this 432 x 252 pt chart the plot is about 160 pt
    // tall, so the columns and the line step by 5, as Office's Word and
    // Excel exports draw this data (R32: twos would sit under 18 pt apart);
    // the bars' value axis runs across the chart, where twos leave the
    // labels room. Stacks reach 31: 31 + 31/20 rounds up to 35, in fives.
    assert_value_labels(&[
        ("positive columns", Spec::new("col"), ladder(0.0, 5.0, 5)),
        ("positive bars", Spec::new("bar"), ladder(0.0, 2.0, 11)),
        ("positive line", Spec::new("line"), ladder(0.0, 5.0, 5)),
        (
            "stacked columns",
            Spec::new("col-stacked"),
            ladder(0.0, 5.0, 8),
        ),
    ]);
    // A 100% axis: tenths would sit under 18 pt apart, so it steps by 20%.
    for format in FORMATS {
        let bytes = chart_package(format, &Spec::new("col-percent").xml());
        converts(format, &bytes, "100% columns");
        let words = words_of(&chart_scene(format, &bytes));
        for step in 0..=5 {
            word(&words, &format!("{}%", step * 20), "100% axis");
        }
        assert_eq!(count(&words, "10%"), 0, "{format:?}: steps of 20%");
        assert_eq!(count(&words, "25%"), 0, "{format:?}: steps of 20%");
    }
}

#[test]
fn automatic_scale_lifts_a_narrow_range_off_zero() {
    let narrow = Spec {
        series: vec![("North", vec![95.0, 97.0, 100.0, 98.0])],
        ..Spec::new("line")
    };
    // At exactly 5/6 of the maximum the minimum leaves zero; just under it,
    // the axis still starts at zero.
    let five_sixths = Spec {
        series: vec![("North", vec![10.0, 12.0, 11.0, 12.0])],
        ..Spec::new("line")
    };
    let under = Spec {
        series: vec![("North", vec![9.9, 12.0, 11.0, 12.0])],
        ..Spec::new("line")
    };
    assert_value_labels(&[
        // 95 − 5/20 rounds down to 94 and 100 + 5/20 up to 101, in ones.
        ("narrow line", narrow, ladder(94.0, 1.0, 8)),
        // 10 − 2/20 rounds down to 9.5 and 12 + 2/20 up to 12.5, in halves.
        ("five sixths", five_sixths, ladder(9.5, 0.5, 7)),
        ("under five sixths", under, ladder(0.0, 2.0, 8)),
    ]);
}

#[test]
fn explicit_ends_with_an_automatic_unit_pick_a_round_unit() {
    let maximum = Spec {
        val_scaling: r#"<c:max val="25"/>"#.into(),
        legend: None,
        ..Spec::new("col")
    };
    // A fixed minimum stands in for Ymin: 18 + (18 − 6)/20 rounds up to 20.
    let minimum = Spec {
        val_scaling: r#"<c:min val="6"/>"#.into(),
        legend: None,
        ..Spec::new("col")
    };
    assert_value_labels(&[
        ("explicit maximum", maximum, ladder(0.0, 5.0, 6)),
        ("explicit minimum", minimum, ladder(6.0, 2.0, 8)),
    ]);
}

#[test]
fn automatic_scale_measures_one_value_or_none_from_zero() {
    let flat = |values: Vec<f64>| Spec {
        series: vec![("North", values)],
        legend: None,
        ..Spec::new("col")
    };
    assert_value_labels(&[
        ("one value", flat(vec![5.0; 4]), ladder(0.0, 1.0, 7)),
        (
            "one negative value",
            flat(vec![-5.0; 4]),
            ladder(-6.0, 1.0, 7),
        ),
        ("zeros", flat(vec![0.0; 4]), ladder(0.0, 0.1, 11)),
    ]);
}

#[test]
fn office_default_chart_data_gets_office_default_axes() {
    // The data Office puts in a new column chart, and the axes it draws:
    // 0 to 6 in ones; stacked, 0 to 14 in twos.
    let series = vec![
        ("North", vec![4.3, 2.5, 3.5, 4.5]),
        ("South", vec![2.4, 4.4, 1.8, 2.8]),
        ("East", vec![2.0, 2.0, 3.0, 5.0]),
    ];
    assert_value_labels(&[
        (
            "default column",
            Spec {
                series: series.clone(),
                ..Spec::new("col")
            },
            ladder(0.0, 1.0, 7),
        ),
        (
            "default stacked column",
            Spec {
                series,
                ..Spec::new("col-stacked")
            },
            ladder(0.0, 2.0, 8),
        ),
    ]);
    // A new scatter chart: x from 0 to 3 and y from 0 to 3.5, in halves.
    let scatter = Spec {
        series: vec![("North", vec![2.7, 3.2, 0.8])],
        x_values: vec![0.7, 1.8, 2.6],
        ..Spec::new("scatter")
    };
    for format in FORMATS {
        let bytes = chart_package(format, &scatter.xml());
        converts(format, &bytes, "default scatter");
        let words = words_of(&chart_scene(format, &bytes));
        let bottom = words
            .iter()
            .filter(|word| word.text.parse::<f64>().is_ok())
            .map(|word| word.y)
            .fold(f64::MIN, f64::max);
        let on_x = |word: &Word| (word.y - bottom).abs() < 0.01;
        assert_eq!(
            numbers(&words, on_x),
            ladder(0.0, 0.5, 7),
            "{format:?}: x axis"
        );
        assert_eq!(
            numbers(&words, |word| !on_x(word)),
            ladder(0.0, 0.5, 8),
            "{format:?}: y axis"
        );
    }
}

// ---------------------------------------------------------------- combos

#[test]
fn column_and_line_combos_convert_on_one_or_two_value_axes() {
    for format in FORMATS {
        let bytes = chart_package(format, &office_combo(false, "lineChart"));
        converts(format, &bytes, "combo");
        let scene = chart_scene(format, &bytes);
        // The legend's key is an accent-1 square too; the columns are wider.
        let columns = bars(&scene, ACCENT1)
            .into_iter()
            .filter(|bar| bar.w > 10.0)
            .count();
        assert_eq!(columns, 4, "{format:?}");
        assert!(
            scene
                .pens
                .iter()
                .any(|pen| pen.color == ACCENT2 && (pen.width - 2.25).abs() < 1e-9),
            "{format:?}: the line is drawn"
        );
        // 0..20 in fives on a 432 x 252 pt chart, as Office's Word and Excel
        // exports draw this data (R32; twos would be under 18 pt apart).
        assert_eq!(
            numbers(&words_of(&scene), |_| true),
            ladder(0.0, 5.0, 5),
            "{format:?}: one value axis"
        );

        let bytes = chart_package(format, &office_combo(true, "lineChart"));
        converts(format, &bytes, "combo on two axes");
        let scene = chart_scene(format, &bytes);
        let words = words_of(&scene);
        let q1 = word(&words, "Q1", "primary").x;
        let q4 = word(&words, "Q4", "secondary").x;
        assert_eq!(
            numbers(&words, |word| word.x < q1),
            ladder(0.0, 5.0, 5),
            "{format:?}: primary axis"
        );
        // South alone runs 9..14: 14 + 5/20 rounds up to 16, in twos (eight
        // intervals leave the labels room).
        assert_eq!(
            numbers(&words, |word| word.x > q4),
            ladder(0.0, 2.0, 9),
            "{format:?}: secondary axis"
        );
    }
}

#[test]
fn other_mixes_fail_with_chart_naming_the_mix() {
    for format in FORMATS {
        let detail = refuses(
            format,
            &chart_package(format, &office_combo(false, "areaChart")),
            "area and line",
        );
        assert!(
            detail.contains("area") && detail.contains("bar"),
            "{format:?}: {detail}"
        );
    }
}

// ---------------------------------------------------------------- out

#[test]
fn chart_parts_outside_the_envelope_fail_with_chart_naming_the_part() {
    let trendline = Spec {
        ser_extra_at: Some((
            1,
            r#"<c:trendline><c:trendlineType val="linear"/><c:dispRSqr val="0"/><c:dispEq val="0"/></c:trendline>"#.into(),
        )),
        ..Spec::new("line")
    };
    let error_bars = Spec {
        ser_extra: r#"<c:errBars><c:errDir val="y"/><c:errBarType val="both"/><c:errValType val="percentage"/><c:noEndCap val="0"/><c:val val="5"/></c:errBars>"#.into(),
        ..Spec::new("col")
    };
    let up_down = Spec {
        fam_extra:
            r#"<c:upDownBars><c:gapWidth val="150"/><c:upBars/><c:downBars/></c:upDownBars>"#.into(),
        ..Spec::new("line")
    };
    let drop_lines = Spec {
        fam_extra: "<c:dropLines/>".into(),
        ..Spec::new("line")
    };
    let high_low = Spec {
        fam_extra: "<c:hiLowLines/>".into(),
        ..Spec::new("line")
    };
    let log = Spec {
        val_scaling_head: r#"<c:logBase val="10"/>"#.into(),
        ..Spec::new("col")
    };
    let explosion = Spec {
        ser_extra: r#"<c:explosion val="10"/>"#.into(),
        ..Spec::new("pie")
    };
    let mut cases: Vec<(&str, String, &str)> = vec![
        ("trendline", trendline.xml(), "trendline on series 2"),
        ("error bars", error_bars.xml(), "error bars on series 1"),
        ("up/down bars", up_down.xml(), "up/down bars"),
        ("drop lines", drop_lines.xml(), "drop lines"),
        ("high-low lines", high_low.xml(), "high-low lines"),
        ("log scale", log.xml(), "logarithmic"),
        ("pie explosion", explosion.xml(), "explosion"),
    ];
    for (family, expected) in [
        ("bubbleChart", "bubble"),
        ("radarChart", "radar"),
        ("stockChart", "stock"),
        ("surfaceChart", "surface"),
        ("surface3DChart", "3D"),
        ("bar3DChart", "3D"),
        ("line3DChart", "3D"),
        ("area3DChart", "3D"),
        ("pie3DChart", "3D"),
        ("ofPieChart", "pie-of-pie"),
    ] {
        cases.push((family, plain_family(family), expected));
    }
    for (label, xml, expected) in cases {
        for format in FORMATS {
            let detail = refuses(format, &chart_package(format, &xml), label);
            assert!(
                detail.contains(expected),
                "{label} {format:?}: {detail:?} should name {expected:?}"
            );
        }
    }
}

// ---------------------------------------------------------------- fonts

#[test]
fn chart_typefaces_join_the_font_requests() {
    let georgia = OFFICE_TXPR.replace("+mn-lt", "Georgia");
    let spec = Spec {
        dlbls: OFFICE_DLBLS.replace("<c:showLegendKey", &format!("{georgia}<c:showLegendKey")),
        ..Spec::new("col")
    };
    let spec = Spec {
        dlbls: spec
            .dlbls
            .replace(r#"<c:showVal val="0"/>"#, r#"<c:showVal val="1"/>"#),
        ..spec
    };
    let plain = r#"<?xml version="1.0"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart><c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:ser><c:idx val="0"/><c:tx><c:v>North</c:v></c:tx><c:cat><c:strLit><c:pt idx="0"><c:v>Q1</c:v></c:pt></c:strLit></c:cat><c:val><c:numLit><c:pt idx="0"><c:v>12</c:v></c:pt></c:numLit></c:val></c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"#;
    for format in FORMATS {
        let bytes = chart_package(format, &spec.xml());
        converts(format, &bytes, "Georgia labels");
        let requests = font_requests(&bytes, format, &ConvertOptions::default()).unwrap();
        assert!(
            requests.iter().any(|request| request.family == "Georgia"),
            "{format:?}: {requests:?}"
        );
        assert!(
            requests.iter().any(|request| request.family == "Calibri"),
            "{format:?}: {requests:?}"
        );

        let bytes = chart_package(format, plain);
        converts(format, &bytes, "plain chart");
        let requests = font_requests(&bytes, format, &ConvertOptions::default()).unwrap();
        assert!(
            requests.iter().any(|request| request.family == "Calibri"),
            "{format:?}: chart text asks for the theme's body font: {requests:?}"
        );
    }
}

/// The value-axis labels of an Office reference file's one chart: the
/// numbers drawn at the chart's 11.97 pt label size.
fn office_value_labels(format: OfficeFormat, path: &str) -> Vec<f64> {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    converts(format, &bytes, path);
    let words = words_of(&scene(&first_page(format, &bytes)));
    numbers(&words, |word| (word.size - TEXT_PT).abs() < 0.005)
}

#[test]
fn automatic_major_unit_follows_the_axis_length() {
    // Ruling R32. The same clustered column chart (values up to 18, 11.97 pt
    // labels) in Office's own files: Word (a 432 x 252 pt chart, its plot
    // about 153 pt tall) and Excel (plot about 148 pt) step by 5; PowerPoint
    // (a 720 x 420 pt chart, plot about 321 pt) steps by 2.
    let corpus = "../tests/fixtures/corpus";
    for (format, path, expected) in [
        (
            OfficeFormat::Docx,
            "docx/chart-docx-office-col/source.docx",
            ladder(0.0, 5.0, 5),
        ),
        (
            OfficeFormat::Xlsx,
            "xlsx/chart-xlsx-office-col/source.xlsx",
            ladder(0.0, 5.0, 5),
        ),
        (
            OfficeFormat::Pptx,
            "pptx/chart-pptx-office-col/source.pptx",
            ladder(0.0, 2.0, 11),
        ),
    ] {
        assert_eq!(
            office_value_labels(format, &format!("{corpus}/{path}")),
            expected,
            "{path}: value-axis labels"
        );
    }
    // The file's major unit wins, even where its labels sit closer together
    // than an automatic unit's would.
    let unit = Spec {
        val_extra: r#"<c:majorUnit val="2"/>"#.into(),
        ..Spec::new("col")
    };
    assert_value_labels(&[("explicit major unit", unit, ladder(0.0, 2.0, 11))]);
}
