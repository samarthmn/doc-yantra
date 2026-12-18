//! Cached-data DrawingML charts (DK-19): the chart model, how a chart part
//! is read into it and how it is drawn.
//!
//! The envelope is column and bar charts (clustered, stacked and 100 %),
//! line charts (with markers, smoothed), area charts (stacked too), pie,
//! doughnut and scatter charts, and a column or bar chart with a line chart
//! on one or two value axes. Anything else fails with `chart` and a detail
//! that names the part (`trendline on series 2`). A part the file leaves
//! unstyled takes Office's automatic look; styling the engine cannot match
//! is left out with a [`CHART_STYLE_OMITTED`] warning (see
//! [`super::chart_style`]). The axes live in [`super::chart_axis`].

use super::chart_axis::{
    Axis, CategoryScale, Frame, LABEL_SPACING, LabelPos, Plan, Role, Room, Scale, ValueScale,
};
use super::chart_style::{
    self as style, AUTO_MARKERS, BASE_TEXT_PT, Entry, Key, MARKER_SIZE, ManualLayout, MarkerLook,
    Notes, PAD, Paragraphs, Pen, Rect, SERIES_LINE_PT, Shape, TITLE_TEXT_PT, TextStyle, Title,
    TitleText, Typesetter, child, children, flag, is, num, refuse, rgb, val,
};
use crate::Result;
use crate::fonts::FontDb;
use crate::layout::{FillRule, Item, PathCommand, Positioned};
use crate::oxml::Rgba;
use crate::oxml::dml::CharProps;
use crate::oxml::theme::Theme;
use crate::profile::Warning;
use roxmltree::Node;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f64::consts::TAU;

/// The warning code for chart styling the engine leaves out (a gradient
/// fill, a shadow, …) while the chart's type and data are still drawn right.
pub const CHART_STYLE_OMITTED: &str = "chart_style_omitted";

/// The automatic outline of a pie or doughnut slice.
const SLICE_LINE: (Rgba, f64) = (rgb(255, 255, 255), 0.5);
/// The automatic outline of a marker.
const MARKER_LINE_PT: f64 = 0.75;
/// The share of the plot box's shorter side a pie's diameter takes.
const PIE_SIZE: f64 = 0.9;
/// Office's default chart style (`c:style`, or `c14:style` less 100).
const DEFAULT_STYLE: u32 = 2;

/// One run of text a chart draws, for the profile's font requests.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChartText {
    /// The typeface, with theme references resolved.
    pub family: String,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// The text.
    pub text: String,
}

/// A chart family the engine draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bar,
    Line,
    Area,
    Pie,
    Doughnut,
    Scatter,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Bar => "bar",
            Kind::Line => "line",
            Kind::Area => "area",
            Kind::Pie => "pie",
            Kind::Doughnut => "doughnut",
            Kind::Scatter => "scatter",
        }
    }

    /// Pie and doughnut charts: no axes, a colour per point.
    fn round(self) -> bool {
        matches!(self, Kind::Pie | Kind::Doughnut)
    }

    /// A series drawn as a line with markers (else a filled shape).
    fn stroked(self) -> bool {
        matches!(self, Kind::Line | Kind::Scatter)
    }
}

/// How a plot's series combine (`c:grouping`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grouping {
    /// Side by side (`clustered`, `standard`).
    Standard,
    /// Stacked.
    Stacked,
    /// Stacked to 100 %.
    Percent,
}

/// What a data label shows and how (`c:dLbls`, `c:dLbl`); unset parts come
/// from the level above (point, series, plot).
#[derive(Debug, Clone, Default)]
struct Labels {
    deleted: Option<bool>,
    value: Option<bool>,
    category: Option<bool>,
    series: Option<bool>,
    percent: Option<bool>,
    key: Option<bool>,
    separator: Option<String>,
    position: Option<String>,
    format: Option<(String, bool)>,
    shape: Option<Shape>,
    props: Option<CharProps>,
    rotation: Option<f64>,
    text: Option<String>,
}

impl Labels {
    fn parse(node: Node, part: &str, notes: &mut Notes) -> Result<Labels> {
        if node.descendants().any(|item| {
            item.tag_name().name() == "showDataLabelsRange"
                && matches!(item.attribute("val"), None | Some("1" | "true"))
        }) {
            return Err(refuse(format!("data labels from cells on {part}")));
        }
        let mut labels = Labels {
            deleted: flag(node, "delete")?,
            value: flag(node, "showVal")?,
            category: flag(node, "showCatName")?,
            series: flag(node, "showSerName")?,
            percent: flag(node, "showPercent")?,
            key: flag(node, "showLegendKey")?,
            separator: child(node, "separator").map(|item| item.text().unwrap_or("").to_string()),
            position: val(node, "dLblPos").map(str::to_string),
            format: number_format(node),
            shape: child(node, "spPr")
                .map(|shape| Shape::parse(Some(shape), part, false, notes))
                .transpose()?,
            ..Labels::default()
        };
        if let Some(txpr) = child(node, "txPr") {
            let (props, rotation) = style::parse_txpr(Some(txpr), part, notes);
            labels.props = Some(props);
            labels.rotation = rotation;
        }
        if let Some(tx) = child(node, "tx") {
            if let Some(rich) = child(tx, "rich") {
                if rich.descendants().any(|item| {
                    item.tag_name().namespace() == Some(crate::oxml::A)
                        && item.tag_name().name() == "fld"
                }) {
                    return Err(refuse(format!("data label fields on {part}")));
                }
                let body = style::parse_rich(rich, part, notes);
                labels.text = Some(
                    body.paragraphs
                        .iter()
                        .map(|paragraph| {
                            paragraph
                                .runs
                                .iter()
                                .map(|(text, _)| text.as_str())
                                .collect::<String>()
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            } else {
                labels.text = Some(first_value(tx).unwrap_or_default());
            }
        }
        if ManualLayout::parse(node).is_some() {
            notes.omit("manual position", part);
        }
        Ok(labels)
    }

    /// These labels over `base`: each part set here wins.
    fn over(&self, base: &Labels) -> Labels {
        Labels {
            deleted: self.deleted.or(base.deleted),
            value: self.value.or(base.value),
            category: self.category.or(base.category),
            series: self.series.or(base.series),
            percent: self.percent.or(base.percent),
            key: self.key.or(base.key),
            separator: self.separator.clone().or_else(|| base.separator.clone()),
            position: self.position.clone().or_else(|| base.position.clone()),
            format: self.format.clone().or_else(|| base.format.clone()),
            shape: match (&self.shape, &base.shape) {
                (Some(top), Some(bottom)) => Some(bottom.under(top)),
                (top, bottom) => top.clone().or_else(|| bottom.clone()),
            },
            props: match (&self.props, &base.props) {
                (Some(top), Some(bottom)) => Some(top.over(bottom)),
                (top, bottom) => top.clone().or_else(|| bottom.clone()),
            },
            rotation: self.rotation.or(base.rotation),
            text: self.text.clone().or_else(|| base.text.clone()),
        }
    }
}

/// A series or point marker (`c:marker`).
#[derive(Debug, Clone, Default)]
struct Marker {
    symbol: Option<String>,
    size: Option<f64>,
    shape: Shape,
}

impl Marker {
    fn parse(node: Node, part: &str, notes: &mut Notes) -> Result<Marker> {
        let symbol = val(node, "symbol").map(str::to_string);
        if symbol.as_deref() == Some("picture") {
            return Err(refuse(format!("picture marker on {part}")));
        }
        Ok(Marker {
            symbol,
            size: num(node, "size").map(|size| size.clamp(2.0, 72.0)),
            shape: Shape::parse(
                child(node, "spPr"),
                &format!("the markers of {part}"),
                true,
                notes,
            )?,
        })
    }

    /// This marker with `over` set on top.
    fn under(&self, over: &Marker) -> Marker {
        Marker {
            symbol: over.symbol.clone().or_else(|| self.symbol.clone()),
            size: over.size.or(self.size),
            shape: self.shape.under(&over.shape),
        }
    }
}

/// One data point's own formatting (`c:dPt`).
#[derive(Debug, Clone, Default)]
struct Point {
    shape: Shape,
    marker: Option<Marker>,
    invert: Option<bool>,
}

/// One series with its cached data.
#[derive(Debug, Clone)]
struct Series {
    /// Its number in messages, counted from 1 in plot order.
    number: usize,
    /// `c:idx`: picks the automatic colour.
    index: usize,
    /// `c:order`: the drawing order.
    order: usize,
    name: String,
    /// Category text (or the scatter x values' text).
    categories: Vec<String>,
    /// Numeric categories and their format code.
    category_numbers: Option<(Vec<f64>, String)>,
    values: Vec<f64>,
    /// The value cache's format code.
    format: String,
    /// Scatter x values and their format code.
    x_values: Vec<f64>,
    x_format: String,
    shape: Shape,
    points: BTreeMap<usize, Point>,
    marker: Option<Marker>,
    smooth: Option<bool>,
    labels: Labels,
    point_labels: BTreeMap<usize, Labels>,
}

impl Series {
    /// The shape of point `index`: the series' with the point's on top.
    fn point_shape(&self, index: usize) -> Shape {
        match self.points.get(&index) {
            Some(point) => self.shape.under(&point.shape),
            None => self.shape.clone(),
        }
    }
}

/// One chart family in the plot area (`c:barChart`, …).
#[derive(Debug, Clone)]
struct Plot {
    kind: Kind,
    /// `barDir bar`.
    horizontal: bool,
    grouping: Grouping,
    vary: bool,
    series: Vec<Series>,
    /// `gapWidth`, in percent of a bar.
    gap: f64,
    /// `overlap`, in percent of a bar.
    overlap: f64,
    /// `firstSliceAng`, degrees clockwise from 12 o'clock.
    first_slice: f64,
    /// `holeSize` as a fraction of the radius.
    hole: f64,
    scatter_style: String,
    /// `c:marker` on a line chart: automatic markers are shown.
    markers: bool,
    smooth: bool,
    labels: Labels,
    axis_ids: Vec<u32>,
    /// The (category or x, value or y) axes, as indexes into the chart's.
    axes: Option<(usize, usize)>,
}

impl Plot {
    /// The lowest and highest values the plot draws along its value axis
    /// (100 % stacks in fractions of one).
    fn value_range(&self) -> (f64, f64) {
        let count = self
            .series
            .iter()
            .map(|series| series.values.len())
            .max()
            .unwrap_or(0);
        let value =
            |series: &Series, index: usize| series.values.get(index).copied().unwrap_or(0.0);
        if self.grouping == Grouping::Standard {
            return range_of(
                self.series
                    .iter()
                    .flat_map(|series| series.values.iter().copied()),
            )
            .unwrap_or((0.0, 0.0));
        }
        let (mut low, mut high) = (0.0_f64, 0.0_f64);
        for index in 0..count {
            let total: f64 = self
                .series
                .iter()
                .map(|series| value(series, index).abs())
                .sum();
            let scale = match self.grouping {
                Grouping::Percent if total > 0.0 => 1.0 / total,
                Grouping::Percent => 0.0,
                _ => 1.0,
            };
            if self.kind == Kind::Area {
                let mut sum = 0.0;
                for series in &self.series {
                    sum += value(series, index) * scale;
                    low = low.min(sum);
                    high = high.max(sum);
                }
            } else {
                let positive: f64 = self
                    .series
                    .iter()
                    .map(|series| value(series, index).max(0.0))
                    .sum();
                let negative: f64 = self
                    .series
                    .iter()
                    .map(|series| value(series, index).min(0.0))
                    .sum();
                high = high.max(positive * scale);
                low = low.min(negative * scale);
            }
        }
        (low, high)
    }

    /// The series a pie or doughnut draws: a pie only its first.
    fn drawn(&self) -> &[Series] {
        if self.kind == Kind::Pie {
            &self.series[..self.series.len().min(1)]
        } else {
            &self.series
        }
    }
}

/// The legend (`c:legend`).
#[derive(Debug, Clone)]
struct Legend {
    position: String,
    overlay: bool,
    shape: Shape,
    props: CharProps,
    deleted: BTreeSet<usize>,
    entry_props: BTreeMap<usize, CharProps>,
    manual: Option<ManualLayout>,
}

/// A parsed chart backed entirely by its cached data.
#[derive(Debug, Clone)]
pub struct Chart {
    plots: Vec<Plot>,
    axes: Vec<Axis>,
    /// Per axis: whether it runs left to right; `None` when no plot uses it.
    horizontal: Vec<Option<bool>>,
    title: Option<Title>,
    legend: Option<Legend>,
    area: Shape,
    plot_shape: Shape,
    plot_layout: Option<ManualLayout>,
    /// The chart's default text (`c:chartSpace/c:txPr`).
    text: CharProps,
    date1904: bool,
    color_map: Option<HashMap<String, String>>,
    warnings: Vec<Warning>,
}

/// Where one data point is drawn, in chart coordinates.
#[derive(Debug, Clone, Copy)]
enum Mark {
    /// A bar, with its base and end along the value axis.
    Bar {
        rect: Rect,
        base: f64,
        end: f64,
        /// The value axis runs up the chart (a column).
        vertical: bool,
    },
    /// A point on a line or scatter series.
    Dot { x: f64, y: f64 },
    /// A point on an area, with the area's bottom below it.
    Area { x: f64, top: f64, bottom: f64 },
    /// A pie slice or doughnut segment (angles clockwise from 12 o'clock).
    Slice {
        cx: f64,
        cy: f64,
        inner: f64,
        outer: f64,
        start: f64,
        end: f64,
    },
}

impl Chart {
    /// Parses a `chart*.xml` part. A part outside the envelope fails with
    /// `chart`, naming the part.
    pub fn parse(xml: &str) -> Result<Self> {
        let doc = crate::oxml::parse_xml(xml, "chart")?;
        let root = doc.root_element();
        let chart = is(root, "chartSpace")
            .then(|| child(root, "chart"))
            .flatten();
        let Some((chart, plot_area)) =
            chart.and_then(|chart| Some((chart, child(chart, "plotArea")?)))
        else {
            return Err(refuse("chart missing plotArea"));
        };
        let families: Vec<Node> = plot_area
            .children()
            .filter(|node| {
                node.is_element()
                    && node.tag_name().namespace() == Some(style::C)
                    && node.tag_name().name().ends_with("Chart")
            })
            .collect();
        let kinds = families
            .iter()
            .map(|family| family_kind(*family))
            .collect::<Result<Vec<_>>>()?;
        if kinds.is_empty() {
            return Err(refuse("chart has no supported plot family"));
        }
        check_mix(&kinds)?;
        if child(plot_area, "dTable").is_some() {
            return Err(refuse("data table"));
        }
        if child(plot_area, "serAx").is_some() {
            return Err(refuse("series axis (c:serAx)"));
        }
        if child(root, "userShapes").is_some() {
            return Err(refuse("shapes drawn on the chart (c:userShapes)"));
        }

        let mut notes = Notes::default();
        let date1904 = flag(root, "date1904")?.unwrap_or(false);
        let (text, _) = style::parse_txpr(child(root, "txPr"), "the chart text", &mut notes);
        let area = Shape::parse(child(root, "spPr"), "the chart area", false, &mut notes)?;
        if flag(root, "roundedCorners")? == Some(true) && area.sets_line() && !area.line_off() {
            notes.omit("rounded corners", "the chart area");
        }
        let plot_shape =
            Shape::parse(child(plot_area, "spPr"), "the plot area", false, &mut notes)?;
        let color_map = child(root, "clrMapOvr").map(|node| {
            node.attributes()
                .map(|attribute| (attribute.name().to_string(), attribute.value().to_string()))
                .collect::<HashMap<_, _>>()
        });

        let mut axes = Vec::new();
        let (mut category_count, mut value_count) = (0, 0);
        for node in plot_area
            .children()
            .filter(|node| is(*node, "catAx") || is(*node, "dateAx") || is(*node, "valAx"))
        {
            let counter = if is(node, "valAx") {
                &mut value_count
            } else {
                &mut category_count
            };
            *counter += 1;
            let what = match node.tag_name().name() {
                "valAx" => "value axis",
                "dateAx" => "date axis",
                _ => "category axis",
            };
            let name = if *counter == 1 {
                format!("the {what}")
            } else {
                format!("{what} {counter}")
            };
            axes.push(Axis::parse(node, &name, &mut notes)?);
        }

        let mut plots = Vec::new();
        let mut number = 0;
        for (family, kind) in families.iter().zip(&kinds) {
            plots.push(parse_plot(*family, *kind, &mut number, &mut notes)?);
        }
        for plot in &mut plots {
            if !plot.kind.round() {
                plot.axes = Some(resolve_axes(&mut axes, plot.kind, &plot.axis_ids)?);
            }
        }
        for (index, plot) in plots.iter().enumerate() {
            let Some((x, _)) = plot.axes else { continue };
            if plot.kind == Kind::Scatter {
                continue;
            }
            for other in &plots[..index] {
                if other.kind != Kind::Scatter
                    && other.axes.is_some_and(|(other_x, _)| other_x == x)
                    && other.series[0].categories != plot.series[0].categories
                {
                    return Err(refuse("chart series use different cached category sets"));
                }
            }
        }
        let horizontal = orient(&axes, &plots)?;

        let style_number = chart_style(root).unwrap_or(DEFAULT_STYLE);
        if style_number != DEFAULT_STYLE && plots.iter().any(relies_on_automatic_colour) {
            return Err(refuse(format!(
                "automatic colours of chart style {style_number}"
            )));
        }

        let series_count: usize = plots.iter().map(|plot| plot.series.len()).sum();
        let auto_title_deleted = flag(chart, "autoTitleDeleted")?.unwrap_or(false);
        let title = match child(chart, "title") {
            Some(node) => Some(Title::parse(node, "the chart title", &mut notes)?),
            None if !auto_title_deleted && series_count == 1 => Some(Title {
                text: TitleText::Auto,
                overlay: false,
                shape: Shape::default(),
                props: CharProps::default(),
                rotation: None,
                manual: None,
            }),
            None => None,
        };
        let legend = match child(chart, "legend") {
            Some(node) if flag(node, "delete")? != Some(true) => {
                Some(parse_legend(node, &mut notes)?)
            }
            _ => None,
        };

        let chart = Chart {
            plots,
            axes,
            horizontal,
            title,
            legend,
            area,
            plot_shape,
            plot_layout: ManualLayout::parse(plot_area),
            text,
            date1904,
            color_map,
            warnings: notes.warnings,
        };
        for index in 0..chart.axes.len() {
            if chart.horizontal[index].is_some() {
                chart.scale(index, &mut |_, _, _| true)?;
            }
        }
        Ok(chart)
    }

    /// The [`CHART_STYLE_OMITTED`] warnings found while reading the chart.
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Every run of text the chart draws in `theme`, with its typeface, for
    /// font requests. Needs no fonts.
    pub fn text_runs(&self, theme: &Theme) -> Vec<ChartText> {
        let mapped;
        let theme = match &self.color_map {
            Some(map) => {
                mapped = theme.with_color_map(map);
                &mapped
            }
            None => theme,
        };
        let mut runs: Vec<ChartText> = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |text: &str, style: &TextStyle| {
            if text.trim().is_empty() {
                return;
            }
            let run = ChartText {
                family: style.family.clone(),
                bold: style.bold,
                italic: style.italic,
                text: text.to_string(),
            };
            if seen.insert(run.clone()) {
                runs.push(run);
            }
        };
        if let Some((_, paragraphs)) = self.title_paragraphs(theme) {
            for (text, style) in paragraphs.iter().flatten() {
                push(text, style);
            }
        }
        if let Ok((plans, plan_of)) = self.plans(theme, None) {
            for plan in plans.iter().filter(|plan| !plan.axis.deleted) {
                if plan.axis.labels != LabelPos::None {
                    for (_, text) in &plan.labels {
                        push(text, &plan.style);
                    }
                }
                for (text, style) in plan.title.iter().flatten().flatten() {
                    push(text, style);
                }
            }
            // A drawn automatic unit can be larger than the plans' (it
            // depends on the axis length): every unit's labels may be drawn.
            for (index, plan) in plan_of.iter().enumerate() {
                let Some(plan) = plan.and_then(|plan| plans.get(plan)) else {
                    continue;
                };
                if plan.axis.deleted || plan.axis.labels == LabelPos::None {
                    continue;
                }
                for scale in self.unit_candidates(index) {
                    for (_, text) in self.axis_labels(index, &Scale::Value(scale)) {
                        push(&text, &plan.style);
                    }
                }
            }
        }
        if let Some(legend) = &self.legend {
            for entry in self.legend_entries(theme, legend) {
                push(&entry.text, &entry.style);
            }
        }
        for plot in &self.plots {
            for series in plot.drawn() {
                for index in 0..series.values.len() {
                    if let Some((text, labels)) = self.label_text(plot, series, index) {
                        push(&text, &self.label_style(theme, &labels));
                    }
                }
            }
        }
        runs
    }

    /// Lays the chart out in a `width` × `height` box and draws it.
    pub fn render(
        &self,
        fonts: &FontDb,
        theme: &Theme,
        width: f64,
        height: f64,
    ) -> Result<Vec<Positioned>> {
        let mapped;
        let theme = match &self.color_map {
            Some(map) => {
                mapped = theme.with_color_map(map);
                &mapped
            }
            None => theme,
        };
        let ts = Typesetter { fonts };
        let mut out = Vec::new();
        let mut overlays = Vec::new();
        style::boxed(
            &mut out,
            Rect {
                x: 0.0,
                y: 0.0,
                w: width,
                h: height,
            },
            self.area.fill(theme, Some(rgb(255, 255, 255))),
            self.area.line(theme, None).as_ref(),
        );
        let mut inner = Rect {
            x: PAD,
            y: PAD,
            w: (width - 2.0 * PAD).max(1.0),
            h: (height - 2.0 * PAD).max(1.0),
        };

        if let Some((title, paragraphs)) = self.title_paragraphs(theme) {
            let mut block = ts.block(&paragraphs, Some(inner.w * 0.8))?;
            block.rotation = title.rotation.unwrap_or(0.0);
            if !block.is_empty() {
                let (w, h) = block.extent();
                let default = Rect {
                    x: (width - w) / 2.0,
                    y: inner.y,
                    w,
                    h,
                };
                let place = title
                    .manual
                    .map_or(default, |layout| layout.apply(default, width, height));
                if title.shape.sets_fill() || title.shape.sets_line() {
                    style::boxed(
                        &mut overlays,
                        Rect {
                            x: place.x - 3.0,
                            y: place.y - 1.5,
                            w: w + 6.0,
                            h: h + 3.0,
                        },
                        title.shape.fill(theme, None),
                        title.shape.line(theme, None).as_ref(),
                    );
                }
                block.draw(place.x + w / 2.0, place.y + h / 2.0, &mut overlays)?;
                if !title.overlay && title.manual.is_none() {
                    inner.y += h + PAD;
                    inner.h = (inner.h - h - PAD).max(1.0);
                }
            }
        }

        let mut plot_box = inner;
        if let Some(legend) = &self.legend {
            let entries = self.legend_entries(theme, legend);
            if !entries.is_empty() {
                let laid = style::layout_legend(&ts, entries, &legend.position, inner)?;
                let default = laid.rect;
                let rect = legend
                    .manual
                    .map_or(default, |layout| layout.apply(default, width, height));
                if !legend.overlay && legend.manual.is_none() {
                    let (w, h) = (rect.w + PAD, rect.h + PAD);
                    match legend.position.as_str() {
                        "l" => {
                            plot_box.x += w;
                            plot_box.w = (plot_box.w - w).max(1.0);
                        }
                        "t" => {
                            plot_box.y += h;
                            plot_box.h = (plot_box.h - h).max(1.0);
                        }
                        "b" => plot_box.h = (plot_box.h - h).max(1.0),
                        _ => plot_box.w = (plot_box.w - w).max(1.0),
                    }
                }
                style::draw_legend(&laid, rect, &legend.shape, theme, &mut overlays)?;
            }
        }

        let (outer, inner_target) = match self.plot_layout {
            Some(layout) => (layout.apply(plot_box, width, height), layout.inner),
            None => (plot_box, false),
        };
        let (plans, plan_of) = self.plans(theme, None)?;
        let mut frame = Frame::layout(plans, outer, inner_target, &ts)?;
        // An automatic major unit depends on its axis's length, which the
        // layout gives: lay the axes out again with units fitted to the plot
        // until they settle (at most twice more).
        for _ in 0..2 {
            let (plans, _) = self.plans(theme, Some((&ts, frame.rect)))?;
            if plans
                .iter()
                .zip(&frame.plans)
                .all(|(plan, laid)| plan.scale == laid.scale)
            {
                break;
            }
            frame = Frame::layout(plans, outer, inner_target, &ts)?;
        }
        style::boxed(
            &mut out,
            frame.rect,
            self.plot_shape.fill(theme, None),
            self.plot_shape.line(theme, None).as_ref(),
        );
        frame.draw_grid(theme, &mut out);
        let marks: Vec<Vec<Vec<Mark>>> = self
            .plots
            .iter()
            .map(|plot| marks(plot, &frame, &plan_of))
            .collect();
        for (plot, marks) in self.plots.iter().zip(&marks) {
            self.draw_plot(plot, marks, &frame, theme, &mut out);
        }
        frame.draw_axes(theme, &mut out)?;
        for (plot, marks) in self.plots.iter().zip(&marks) {
            self.draw_labels(plot, marks, &ts, theme, &mut out)?;
        }
        out.extend(overlays);
        Ok(out)
    }

    // ------------------------------------------------------------ text

    fn series_count(&self) -> usize {
        self.plots.iter().map(|plot| plot.series.len()).sum()
    }

    /// The title and its styled paragraphs, if the chart shows one.
    fn title_paragraphs(&self, theme: &Theme) -> Option<(&Title, Paragraphs)> {
        let title = self.title.as_ref()?;
        let size = self
            .text
            .size_pt
            .map_or(TITLE_TEXT_PT, |size| (size * 1.2).clamp(1.0, 400.0));
        let auto = match (self.series_count(), self.plots.first()) {
            (1, Some(plot)) => plot.series[0].name.clone(),
            _ => "Chart Title".to_string(),
        };
        Some((
            title,
            title.paragraphs(theme, &self.text, size, true, &auto),
        ))
    }

    /// The text of category `index` of `series`, in `axis`'s format when the
    /// axis does not follow the source.
    fn category_text(&self, series: &Series, index: usize, axis: Option<&Axis>) -> String {
        match &series.category_numbers {
            Some((numbers, source)) if index < numbers.len() => {
                let code = match axis.and_then(|axis| axis.format.as_ref()) {
                    Some((code, false)) => code.as_str(),
                    _ => source.as_str(),
                };
                format_value(numbers[index], code, self.date1904)
            }
            _ => series.categories.get(index).cloned().unwrap_or_default(),
        }
    }

    /// The labels of point `index`, and their text if any shows.
    fn label_text(&self, plot: &Plot, series: &Series, index: usize) -> Option<(String, Labels)> {
        let base = series.labels.over(&plot.labels);
        let labels = match series.point_labels.get(&index) {
            Some(point) => point.over(&base),
            None => base,
        };
        if labels.deleted == Some(true) {
            return None;
        }
        if let Some(text) = &labels.text {
            return Some((text.clone(), labels));
        }
        let mut parts = Vec::new();
        if labels.series == Some(true) {
            parts.push(series.name.clone());
        }
        if labels.category == Some(true) {
            parts.push(if plot.kind == Kind::Scatter {
                format_value(
                    series.x_values.get(index).copied().unwrap_or(0.0),
                    &series.x_format,
                    self.date1904,
                )
            } else {
                self.category_text(series, index, None)
            });
        }
        let value = series.values.get(index).copied().unwrap_or(0.0);
        if labels.value == Some(true) {
            let code = match &labels.format {
                Some((code, false)) => code.as_str(),
                _ => series.format.as_str(),
            };
            parts.push(format_value(value, code, self.date1904));
        }
        if labels.percent == Some(true) && plot.kind.round() {
            let total: f64 = series.values.iter().sum();
            if total > 0.0 {
                parts.push(format_value(value / total, "0%", false));
            }
        }
        if parts.is_empty() {
            return None;
        }
        let separator = labels.separator.clone().unwrap_or_else(|| ", ".to_string());
        Some((parts.join(&separator), labels))
    }

    fn label_style(&self, theme: &Theme, labels: &Labels) -> TextStyle {
        let props = match &labels.props {
            Some(props) => props.over(&self.text),
            None => self.text.clone(),
        };
        style::text_style(theme, &props, BASE_TEXT_PT, false)
    }

    // ------------------------------------------------------------ axes

    /// The other axis of the first plot that uses axis `index`.
    fn partner(&self, index: usize) -> Option<usize> {
        self.plots.iter().find_map(|plot| match plot.axes {
            Some((x, y)) if x == index => Some(y),
            Some((x, y)) if y == index => Some(x),
            _ => None,
        })
    }

    /// The scale of axis `index`; an automatic major unit is the smallest
    /// whose labels `room` accepts (see `ValueScale::new`).
    fn scale(&self, index: usize, room: Room) -> Result<Scale> {
        let axis = &self.axes[index];
        match axis.role {
            Role::Category => {
                let users = self
                    .plots
                    .iter()
                    .filter(|plot| plot.axes.is_some_and(|(x, _)| x == index));
                let count = users
                    .flat_map(|plot| plot.series.iter())
                    .map(|series| series.values.len())
                    .max()
                    .unwrap_or(1);
                // Without `c:crossBetween`, points sit between the tick
                // marks, Office's default for column, line and area charts.
                let between = self
                    .partner(index)
                    .and_then(|other| self.axes[other].between)
                    .unwrap_or(true);
                Ok(Scale::Category(CategoryScale {
                    count,
                    between,
                    reversed: axis.reversed,
                }))
            }
            Role::Value => {
                let (mut low, mut high, mut percent) = (f64::INFINITY, f64::NEG_INFINITY, false);
                for plot in &self.plots {
                    let Some((x, y)) = plot.axes else { continue };
                    let range = if plot.kind == Kind::Scatter && x == index {
                        range_of(
                            plot.series
                                .iter()
                                .flat_map(|series| series.x_values.iter().copied()),
                        )
                    } else if plot.kind == Kind::Scatter && y == index {
                        range_of(
                            plot.series
                                .iter()
                                .flat_map(|series| series.values.iter().copied()),
                        )
                    } else if y == index {
                        percent |= plot.grouping == Grouping::Percent;
                        Some(plot.value_range())
                    } else {
                        None
                    };
                    if let Some((lo, hi)) = range {
                        low = low.min(lo);
                        high = high.max(hi);
                    }
                }
                if !low.is_finite() || !high.is_finite() {
                    (low, high) = (0.0, 0.0);
                }
                Ok(Scale::Value(ValueScale::new(
                    axis, low, high, percent, room,
                )?))
            }
        }
    }

    /// The format code of value axis `index`'s labels.
    fn value_axis_format(&self, index: usize) -> String {
        let (mut percent, mut source) = (false, None);
        for plot in &self.plots {
            let Some((x, y)) = plot.axes else { continue };
            if plot.kind == Kind::Scatter && x == index {
                source =
                    source.or_else(|| plot.series.first().map(|series| series.x_format.clone()));
            } else if y == index {
                percent |= plot.grouping == Grouping::Percent;
                source = source.or_else(|| plot.series.first().map(|series| series.format.clone()));
            }
        }
        // A 100% axis linked to its source shows percentages, whatever the
        // values' own format.
        match &self.axes[index].format {
            Some((code, false)) => code.clone(),
            _ if percent => "0%".to_string(),
            _ => source.unwrap_or_else(|| "General".to_string()),
        }
    }

    /// The tick labels of axis `index` on `scale`.
    fn axis_labels(&self, index: usize, scale: &Scale) -> Vec<(f64, String)> {
        let axis = &self.axes[index];
        match scale {
            Scale::Category(categories) => {
                let Some(series) = self
                    .plots
                    .iter()
                    .filter(|plot| plot.axes.is_some_and(|(x, _)| x == index))
                    .find_map(|plot| plot.series.first())
                else {
                    return Vec::new();
                };
                (0..series.categories.len())
                    .map(|category| {
                        (
                            categories.center(category as f64),
                            self.category_text(series, category, Some(axis)),
                        )
                    })
                    .collect()
            }
            Scale::Value(values) => {
                let code = self.value_axis_format(index);
                values
                    .steps(values.major)
                    .into_iter()
                    .map(|value| {
                        (
                            values.fraction(value),
                            format_value(value, &code, self.date1904),
                        )
                    })
                    .collect()
            }
        }
    }

    /// Whether value axis `index`'s labels on the scale from `min` to `max`
    /// in steps of `unit` sit at least `LABEL_SPACING` times their extent
    /// along an axis `length` long apart.
    fn labels_have_room(
        &self,
        index: usize,
        (min, max, unit): (f64, f64, f64),
        length: f64,
        horizontal: bool,
        ts: &Typesetter,
        style: &TextStyle,
    ) -> Result<bool> {
        let scale = ValueScale {
            min,
            max,
            major: unit,
            minor: unit / 5.0,
            reversed: false,
        };
        let rotation = self.axes[index].rotation.unwrap_or(0.0);
        let mut extent = 0.0_f64;
        for (_, text) in self.axis_labels(index, &Scale::Value(scale)) {
            let mut block = ts.plain(&text, style)?;
            block.rotation = rotation;
            let (w, h) = block.extent();
            extent = extent.max(if horizontal { w } else { h });
        }
        Ok(length / ((max - min) / unit) >= LABEL_SPACING * extent)
    }

    /// Every scale value axis `index` may be drawn with: one per automatic
    /// major unit an axis length could pick, or none when the file sets the
    /// unit.
    fn unit_candidates(&self, index: usize) -> Vec<ValueScale> {
        if self.axes[index].role != Role::Value || self.axes[index].major.is_some() {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        let mut room = |min: f64, max: f64, unit: f64| {
            candidates.push(ValueScale {
                min,
                max,
                major: unit,
                minor: unit / 5.0,
                reversed: false,
            });
            false
        };
        if let Ok(Scale::Value(last)) = self.scale(index, &mut room) {
            candidates.push(last);
        }
        candidates
    }

    /// The axes ready for layout, and each axis's plan index. With `fit`
    /// (the typesetter and the plot box of a first layout), an automatic
    /// major unit leaves its labels room along the axis: they sit at least
    /// `LABEL_SPACING` times their extent along it apart.
    fn plans(
        &self,
        theme: &Theme,
        fit: Option<(&Typesetter, Rect)>,
    ) -> Result<(Vec<Plan>, Vec<Option<usize>>)> {
        let mut plan_of = vec![None; self.axes.len()];
        let mut order = Vec::new();
        for (index, horizontal) in self.horizontal.iter().enumerate() {
            if horizontal.is_some() {
                plan_of[index] = Some(order.len());
                order.push(index);
            }
        }
        let mut plans = Vec::with_capacity(order.len());
        for &index in &order {
            let axis = &self.axes[index];
            let horizontal = self.horizontal[index].unwrap_or(false);
            let cross = axis
                .cross_axis
                .and_then(|id| self.axes.iter().position(|other| other.id == id))
                .filter(|other| *other != index && plan_of[*other].is_some())
                .or_else(|| self.partner(index))
                .and_then(|other| plan_of[other]);
            let style = style::text_style(theme, &axis.props.over(&self.text), BASE_TEXT_PT, false);
            let scale = match fit {
                Some((ts, plot)) if axis.role == Role::Value && axis.major.is_none() => {
                    let length = if horizontal { plot.w } else { plot.h };
                    let mut failed = None;
                    let scale = self.scale(index, &mut |min, max, unit| {
                        self.labels_have_room(
                            index,
                            (min, max, unit),
                            length,
                            horizontal,
                            ts,
                            &style,
                        )
                        .unwrap_or_else(|error| {
                            failed.get_or_insert(error);
                            true
                        })
                    })?;
                    if let Some(error) = failed {
                        return Err(error);
                    }
                    scale
                }
                _ => self.scale(index, &mut |_, _, _| true)?,
            };
            let labels = self.axis_labels(index, &scale);
            plans.push(Plan {
                horizontal,
                labels,
                scale,
                style,
                title: axis.title.as_ref().map(|title| {
                    title.paragraphs(theme, &self.text, BASE_TEXT_PT, true, "Axis Title")
                }),
                title_rotation: if horizontal { 0.0 } else { -90.0 },
                cross,
                axis: axis.clone(),
            });
        }
        Ok((plans, plan_of))
    }

    // ------------------------------------------------------------ colours

    /// Whether `plot` colours each point apart (`varyColors` with one
    /// series, and every pie).
    fn varies(&self, plot: &Plot) -> bool {
        plot.vary && (plot.kind.round() || plot.series.len() == 1)
    }

    /// The automatic colour of point `point` of `series`.
    fn auto_color(&self, theme: &Theme, plot: &Plot, series: &Series, point: usize) -> Rgba {
        if self.varies(plot) {
            style::automatic(theme, point)
        } else {
            style::automatic(theme, series.index)
        }
    }

    /// The line of a line or scatter series, if it shows one.
    fn series_pen(&self, theme: &Theme, plot: &Plot, series: &Series) -> Option<Pen> {
        let automatic = match plot.kind {
            Kind::Scatter if plot.scatter_style == "marker" => None,
            _ => Some((style::automatic(theme, series.index), SERIES_LINE_PT)),
        };
        series.shape.line(theme, automatic)
    }

    /// The marker of point `point` (or the series' own, for `None`).
    fn marker_look(
        &self,
        theme: &Theme,
        plot: &Plot,
        series: &Series,
        point: Option<usize>,
    ) -> Option<MarkerLook> {
        if !plot.kind.stroked() {
            return None;
        }
        let base = series.marker.clone().unwrap_or_default();
        let marker = match point
            .and_then(|index| series.points.get(&index))
            .and_then(|point| point.marker.as_ref())
        {
            Some(over) => base.under(over),
            None => base,
        };
        let automatic = match plot.kind {
            Kind::Line => plot.markers,
            _ => plot.scatter_style != "line" && plot.scatter_style != "smooth",
        };
        let symbol = match marker.symbol.as_deref() {
            Some("none") => return None,
            Some("auto") | None if automatic => {
                AUTO_MARKERS[series.index % AUTO_MARKERS.len()].to_string()
            }
            Some("auto") | None => return None,
            Some(symbol) => symbol.to_string(),
        };
        let color = self.auto_color(theme, plot, series, point.unwrap_or(0));
        Some(MarkerLook {
            symbol,
            size: marker.size.unwrap_or(MARKER_SIZE),
            fill: marker.shape.fill(theme, Some(color)),
            pen: marker.shape.line(theme, Some((color, MARKER_LINE_PT))),
        })
    }

    /// The fill and line of point `point` of a filled series.
    fn point_paint(
        &self,
        theme: &Theme,
        plot: &Plot,
        series: &Series,
        point: usize,
    ) -> (Option<Rgba>, Option<Pen>) {
        let shape = series.point_shape(point);
        let automatic = if plot.kind == Kind::Area {
            style::automatic(theme, series.index)
        } else {
            self.auto_color(theme, plot, series, point)
        };
        let line = if plot.kind.round() {
            Some(SLICE_LINE)
        } else {
            None
        };
        (shape.fill(theme, Some(automatic)), shape.line(theme, line))
    }

    // ------------------------------------------------------------ legend

    fn legend_entries(&self, theme: &Theme, legend: &Legend) -> Vec<Entry> {
        let base = legend.props.over(&self.text);
        let mut entries = Vec::new();
        let mut position = 0;
        let mut push = |text: String, key: Key, entries: &mut Vec<Entry>| {
            let index = position;
            position += 1;
            if legend.deleted.contains(&index) {
                return;
            }
            let props = match legend.entry_props.get(&index) {
                Some(props) => props.over(&base),
                None => base.clone(),
            };
            entries.push(Entry {
                text,
                style: style::text_style(theme, &props, BASE_TEXT_PT, false),
                key,
            });
        };
        for plot in &self.plots {
            if self.varies(plot) || plot.kind.round() {
                let Some(series) = plot.series.first() else {
                    continue;
                };
                for point in 0..series.values.len() {
                    let key = if plot.kind.stroked() {
                        Key::Line {
                            pen: self.series_pen(theme, plot, series),
                            marker: self
                                .marker_look(theme, plot, series, Some(point))
                                .map(Box::new),
                        }
                    } else {
                        let (fill, pen) = self.point_paint(theme, plot, series, point);
                        Key::Box { fill, pen }
                    };
                    push(self.category_text(series, point, None), key, &mut entries);
                }
            } else {
                for series in &plot.series {
                    let key = if plot.kind.stroked() {
                        Key::Line {
                            pen: self.series_pen(theme, plot, series),
                            marker: self.marker_look(theme, plot, series, None).map(Box::new),
                        }
                    } else {
                        let shape = &series.shape;
                        let automatic = style::automatic(theme, series.index);
                        Key::Box {
                            fill: shape.fill(theme, Some(automatic)),
                            pen: shape.line(theme, None),
                        }
                    };
                    push(series.name.clone(), key, &mut entries);
                }
            }
        }
        entries
    }

    // ------------------------------------------------------------ drawing

    fn draw_plot(
        &self,
        plot: &Plot,
        marks: &[Vec<Mark>],
        frame: &Frame,
        theme: &Theme,
        out: &mut Vec<Positioned>,
    ) {
        let mut items = Vec::new();
        match plot.kind {
            Kind::Bar => {
                for (series, row) in plot.series.iter().zip(marks) {
                    for (index, mark) in row.iter().enumerate() {
                        if let Mark::Bar { rect, .. } = mark {
                            let (fill, pen) = self.point_paint(theme, plot, series, index);
                            style::boxed(&mut items, *rect, fill, pen.as_ref());
                        }
                    }
                }
            }
            Kind::Area => {
                for (series, row) in plot.series.iter().zip(marks) {
                    let points: Vec<(f64, f64, f64)> = row
                        .iter()
                        .filter_map(|mark| match mark {
                            Mark::Area { x, top, bottom } => Some((*x, *top, *bottom)),
                            _ => None,
                        })
                        .collect();
                    let Some(first) = points.first() else {
                        continue;
                    };
                    let mut commands = vec![PathCommand::MoveTo {
                        x: first.0,
                        y: first.1,
                    }];
                    for point in &points[1..] {
                        commands.push(PathCommand::LineTo {
                            x: point.0,
                            y: point.1,
                        });
                    }
                    for point in points.iter().rev() {
                        commands.push(PathCommand::LineTo {
                            x: point.0,
                            y: point.2,
                        });
                    }
                    commands.push(PathCommand::Close);
                    let (fill, pen) = self.point_paint(theme, plot, series, 0);
                    style::paint_path(&mut items, commands, fill, pen.as_ref(), FillRule::NonZero);
                }
            }
            Kind::Line | Kind::Scatter => {
                for (series, row) in plot.series.iter().zip(marks) {
                    let dots: Vec<(f64, f64)> = row
                        .iter()
                        .filter_map(|mark| match mark {
                            Mark::Dot { x, y } => Some((*x, *y)),
                            _ => None,
                        })
                        .collect();
                    if dots.len() >= 2
                        && let Some(pen) = self.series_pen(theme, plot, series)
                    {
                        let smooth = series.smooth.unwrap_or(match plot.kind {
                            Kind::Line => plot.smooth,
                            _ => plot.scatter_style.starts_with("smooth"),
                        });
                        style::stroke(&mut items, style::polyline(&dots, smooth), &pen);
                    }
                    for (index, dot) in dots.iter().enumerate() {
                        if let Some(look) = self.marker_look(theme, plot, series, Some(index)) {
                            style::marker(
                                &mut items,
                                &look.symbol,
                                look.size,
                                *dot,
                                look.fill,
                                look.pen.as_ref(),
                            );
                        }
                    }
                }
            }
            Kind::Pie | Kind::Doughnut => {
                for (series, row) in plot.drawn().iter().zip(marks) {
                    for (index, mark) in row.iter().enumerate() {
                        let Mark::Slice {
                            cx,
                            cy,
                            inner,
                            outer,
                            start,
                            end,
                        } = *mark
                        else {
                            continue;
                        };
                        if end - start <= 1e-9 {
                            continue;
                        }
                        let (fill, pen) = self.point_paint(theme, plot, series, index);
                        let (commands, rule) = style::slice_path(cx, cy, inner, outer, start, end);
                        style::paint_path(&mut items, commands, fill, pen.as_ref(), rule);
                    }
                }
            }
        }
        let outside = |x: f64, y: f64| {
            let rect = frame.rect;
            x < rect.x - 0.01
                || x > rect.right() + 0.01
                || y < rect.y - 0.01
                || y > rect.bottom() + 0.01
        };
        let clip = !plot.kind.round()
            && marks.iter().flatten().any(|mark| match *mark {
                Mark::Dot { x, y } => outside(x, y),
                Mark::Area { x, top, bottom } => outside(x, top) || outside(x, bottom),
                _ => false,
            });
        if clip {
            let rect = frame.rect;
            out.push(Positioned {
                x_pt: 0.0,
                y_pt: 0.0,
                item: Item::Clip {
                    commands: vec![
                        PathCommand::MoveTo {
                            x: rect.x,
                            y: rect.y,
                        },
                        PathCommand::LineTo {
                            x: rect.right(),
                            y: rect.y,
                        },
                        PathCommand::LineTo {
                            x: rect.right(),
                            y: rect.bottom(),
                        },
                        PathCommand::LineTo {
                            x: rect.x,
                            y: rect.bottom(),
                        },
                        PathCommand::Close,
                    ],
                    fill_rule: FillRule::NonZero,
                    items,
                },
            });
        } else {
            out.extend(items);
        }
    }

    fn draw_labels(
        &self,
        plot: &Plot,
        marks: &[Vec<Mark>],
        ts: &Typesetter,
        theme: &Theme,
        out: &mut Vec<Positioned>,
    ) -> Result<()> {
        let series_list = if plot.kind.round() {
            plot.drawn()
        } else {
            &plot.series[..]
        };
        for (series, row) in series_list.iter().zip(marks) {
            for (index, mark) in row.iter().enumerate() {
                let Some((text, labels)) = self.label_text(plot, series, index) else {
                    continue;
                };
                let style = self.label_style(theme, &labels);
                let mut block = ts.block(&[vec![(text, style.clone())]], None)?;
                if block.is_empty() {
                    continue;
                }
                block.rotation = labels.rotation.unwrap_or(0.0);
                let (w, h) = block.extent();
                let key = labels.key == Some(true);
                let key_size = 0.6 * style.size;
                let key_room = if key {
                    key_size + 0.3 * style.size
                } else {
                    0.0
                };
                let marker = self
                    .marker_look(theme, plot, series, Some(index))
                    .map_or(0.0, |look| look.size);
                let (cx, cy) = label_centre(
                    plot.grouping,
                    mark,
                    labels.position.as_deref(),
                    (w + key_room, h),
                    style.size,
                    marker,
                );
                let left = cx - (w + key_room) / 2.0;
                if let Some(shape) = &labels.shape
                    && (shape.sets_fill() || shape.sets_line())
                {
                    style::boxed(
                        out,
                        Rect {
                            x: left - 2.0,
                            y: cy - h / 2.0 - 1.0,
                            w: w + key_room + 4.0,
                            h: h + 2.0,
                        },
                        shape.fill(theme, None),
                        shape.line(theme, None).as_ref(),
                    );
                }
                if key {
                    let (fill, pen) = if plot.kind.stroked() {
                        let color = self.auto_color(theme, plot, series, index);
                        (Some(color), None)
                    } else {
                        self.point_paint(theme, plot, series, index)
                    };
                    style::boxed(
                        out,
                        Rect {
                            x: left,
                            y: cy - key_size / 2.0,
                            w: key_size,
                            h: key_size,
                        },
                        fill,
                        pen.as_ref(),
                    );
                }
                block.draw(left + key_room + w / 2.0, cy, out)?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- reading

/// The kind of a chart family element, or the refusal naming it.
fn family_kind(node: Node) -> Result<Kind> {
    let name = node.tag_name().name();
    Ok(match name {
        "barChart" => Kind::Bar,
        "lineChart" => Kind::Line,
        "areaChart" => Kind::Area,
        "pieChart" => Kind::Pie,
        "doughnutChart" => Kind::Doughnut,
        "scatterChart" => Kind::Scatter,
        "bubbleChart" => return Err(refuse("bubble chart")),
        "radarChart" => return Err(refuse("radar chart")),
        "stockChart" => return Err(refuse("stock chart")),
        "surfaceChart" => return Err(refuse("surface chart")),
        "ofPieChart" => {
            return Err(refuse(if val(node, "ofPieType") == Some("bar") {
                "bar-of-pie chart"
            } else {
                "pie-of-pie chart"
            }));
        }
        other => {
            return Err(refuse(match other.strip_suffix("3DChart") {
                Some(kind) => format!("3D {kind} chart"),
                None => format!("unsupported chart type {other}"),
            }));
        }
    })
}

/// Allows one family, or a bar chart with a line chart.
fn check_mix(kinds: &[Kind]) -> Result<()> {
    if kinds.len() <= 1
        || (kinds.len() == 2 && kinds.contains(&Kind::Bar) && kinds.contains(&Kind::Line))
    {
        return Ok(());
    }
    let names: Vec<&str> = kinds.iter().map(|kind| kind.name()).collect();
    let list = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    };
    Err(refuse(format!("combo of {list} charts")))
}

fn parse_plot(family: Node, kind: Kind, number: &mut usize, notes: &mut Notes) -> Result<Plot> {
    let part = format!("the {} chart", kind.name());
    for (element, what) in [
        ("upDownBars", "up/down bars"),
        ("dropLines", "drop lines"),
        ("hiLowLines", "high-low lines"),
        ("serLines", "series lines"),
    ] {
        if child(family, element).is_some() {
            return Err(refuse(format!("{what} on {part}")));
        }
    }
    let grouping = match (kind, val(family, "grouping")) {
        (Kind::Bar, None | Some("clustered" | "standard"))
        | (Kind::Line | Kind::Area, None | Some("standard")) => Grouping::Standard,
        (Kind::Bar | Kind::Area, Some("stacked")) => Grouping::Stacked,
        (Kind::Bar | Kind::Area, Some("percentStacked")) => Grouping::Percent,
        (Kind::Line, Some("stacked")) => return Err(refuse("stacked line chart")),
        (Kind::Line, Some("percentStacked")) => return Err(refuse("100% stacked line chart")),
        (Kind::Bar | Kind::Line | Kind::Area, Some(other)) => {
            return Err(refuse(format!("{other} grouping on {part}")));
        }
        _ => Grouping::Standard,
    };
    let horizontal = match val(family, "barDir") {
        _ if kind != Kind::Bar => false,
        Some("bar") => true,
        None | Some("col") => false,
        Some(other) => return Err(refuse(format!("bar direction {other} on {part}"))),
    };
    let within = |name: &str, low: f64, high: f64, default: f64| -> Result<f64> {
        match num(family, name) {
            Some(value) if (low..=high).contains(&value) => Ok(value),
            Some(value) => Err(refuse(format!("{name} {value} on {part}"))),
            None => Ok(default),
        }
    };
    let (gap, overlap) = if kind == Kind::Bar {
        let overlap = if grouping == Grouping::Standard {
            0.0
        } else {
            100.0
        };
        (
            within("gapWidth", 0.0, 500.0, 150.0)?,
            within("overlap", -100.0, 100.0, overlap)?,
        )
    } else {
        (150.0, 0.0)
    };
    let first_slice = if kind.round() {
        within("firstSliceAng", 0.0, 360.0, 0.0)?
    } else {
        0.0
    };
    let hole = if kind == Kind::Doughnut {
        within("holeSize", 1.0, 90.0, 50.0)? / 100.0
    } else {
        0.0
    };
    let scatter_style = match val(family, "scatterStyle") {
        _ if kind != Kind::Scatter => "lineMarker",
        None => "marker",
        Some(style @ ("line" | "lineMarker" | "marker" | "smooth" | "smoothMarker")) => style,
        Some("none") => "lineMarker",
        Some(other) => return Err(refuse(format!("scatter style {other}"))),
    }
    .to_string();
    let labels = match child(family, "dLbls") {
        Some(node) => Labels::parse(node, &format!("the data labels of {part}"), notes)?,
        None => Labels::default(),
    };
    let mut series = Vec::new();
    for ser in children(family, "ser") {
        *number += 1;
        series.push(parse_series(ser, kind, *number, notes)?);
    }
    if series.is_empty() {
        return Err(refuse(format!("{part} has no cached series")));
    }
    series.sort_by_key(|series| series.order);
    if kind != Kind::Scatter {
        let first = &series[0].categories;
        if series.iter().any(|series| &series.categories != first) {
            return Err(refuse("chart series use different cached category sets"));
        }
    }
    if kind.round() {
        let drawn = if kind == Kind::Pie {
            &series[..1]
        } else {
            &series[..]
        };
        for series in drawn {
            if series.values.iter().any(|value| *value < 0.0) {
                return Err(refuse(format!(
                    "negative value on series {} of {part}",
                    series.number
                )));
            }
            if series.values.iter().sum::<f64>() <= 0.0 {
                return Err(refuse("pie/doughnut values total zero"));
            }
        }
    }
    Ok(Plot {
        kind,
        horizontal,
        grouping,
        vary: flag(family, "varyColors")?.unwrap_or(kind.round()),
        series,
        gap,
        overlap,
        first_slice,
        hole,
        scatter_style,
        markers: flag(family, "marker")?.unwrap_or(false),
        smooth: flag(family, "smooth")?.unwrap_or(false),
        labels,
        axis_ids: children(family, "axId")
            .filter_map(|node| node.attribute("val")?.trim().parse().ok())
            .collect(),
        axes: None,
    })
}

fn parse_series(ser: Node, kind: Kind, number: usize, notes: &mut Notes) -> Result<Series> {
    let part = format!("series {number}");
    if child(ser, "trendline").is_some() {
        return Err(refuse(format!("trendline on {part}")));
    }
    if child(ser, "errBars").is_some() {
        return Err(refuse(format!("error bars on {part}")));
    }
    if kind.round() && num(ser, "explosion").is_some_and(|explosion| explosion > 0.0) {
        return Err(refuse(format!("pie explosion on {part}")));
    }
    let index = index_of(ser, "idx").unwrap_or(number - 1);
    let order = index_of(ser, "order").unwrap_or(index);
    let name = child(ser, "tx")
        .and_then(first_value)
        .unwrap_or_else(|| format!("Series{}", index + 1));
    let (x_node, y_node) = if kind == Kind::Scatter {
        (child(ser, "xVal"), child(ser, "yVal"))
    } else {
        (child(ser, "cat"), child(ser, "val"))
    };
    if x_node.is_some_and(|node| child(node, "multiLvlStrRef").is_some()) {
        return Err(refuse(format!("multi-level categories on {part}")));
    }
    let y = read_cache(y_node)?;
    let values: Vec<f64> = match &y {
        Some(cache) => cache
            .points
            .iter()
            .enumerate()
            .map(|(point, text)| {
                text.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| refuse(format!("cached chart point {point} is not numeric")))
            })
            .collect::<Result<_>>()?,
        None => Vec::new(),
    };
    if values.is_empty() {
        return Err(refuse(format!("{part} has no cached numeric data")));
    }
    let format = y.map_or_else(|| "General".to_string(), |cache| cache.format);
    let x = read_cache(x_node)?;
    let numbers = x.as_ref().and_then(|cache| {
        cache
            .points
            .iter()
            .map(|text| {
                text.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
            })
            .collect::<Option<Vec<f64>>>()
    });
    let (categories, category_numbers, x_values, x_format) = if kind == Kind::Scatter {
        let (x_values, x_format) = match (&x, numbers) {
            (Some(cache), Some(numbers)) if !numbers.is_empty() => (numbers, cache.format.clone()),
            _ => (
                (1..=values.len()).map(|value| value as f64).collect(),
                "General".to_string(),
            ),
        };
        if x_values.len() != values.len() {
            return Err(refuse("chart category/value cache lengths differ"));
        }
        (Vec::new(), None, x_values, x_format)
    } else {
        let Some(cache) = x else {
            return Err(refuse(format!("{part} has no cached categories")));
        };
        if cache.points.is_empty() {
            return Err(refuse(format!("{part} has no cached categories")));
        }
        if cache.points.len() != values.len() {
            return Err(refuse("chart category/value cache lengths differ"));
        }
        let category_numbers = cache
            .numeric
            .then_some(numbers)
            .flatten()
            .map(|numbers| (numbers, cache.format.clone()));
        (cache.points, category_numbers, Vec::new(), String::new())
    };

    let shape = Shape::parse(child(ser, "spPr"), &part, true, notes)?;
    let marker = child(ser, "marker")
        .map(|node| Marker::parse(node, &part, notes))
        .transpose()?;
    let invert = flag(ser, "invertIfNegative")?.unwrap_or(false);
    let mut points = BTreeMap::new();
    for dpt in children(ser, "dPt") {
        let point =
            index_of(dpt, "idx").ok_or_else(|| refuse("chart dPt has no valid point index"))?;
        let point_part = format!("point {} of {part}", point + 1);
        if kind.round() && num(dpt, "explosion").is_some_and(|explosion| explosion > 0.0) {
            return Err(refuse(format!("pie explosion on {point_part}")));
        }
        points.insert(
            point,
            Point {
                shape: Shape::parse(child(dpt, "spPr"), &point_part, true, notes)?,
                marker: child(dpt, "marker")
                    .map(|node| Marker::parse(node, &point_part, notes))
                    .transpose()?,
                invert: flag(dpt, "invertIfNegative")?,
            },
        );
    }
    if kind == Kind::Bar
        && values.iter().enumerate().any(|(point, value)| {
            *value < 0.0
                && points
                    .get(&point)
                    .and_then(|point: &Point| point.invert)
                    .unwrap_or(invert)
        })
    {
        notes.omit("inverted fill for negative values", &part);
    }
    let (labels, point_labels) = match child(ser, "dLbls") {
        Some(node) => {
            let labels = Labels::parse(node, &format!("the data labels of {part}"), notes)?;
            let mut point_labels = BTreeMap::new();
            for label in children(node, "dLbl") {
                let point = index_of(label, "idx")
                    .ok_or_else(|| refuse("chart dLbl has no valid point index"))?;
                point_labels.insert(
                    point,
                    Labels::parse(
                        label,
                        &format!("the data label of point {} of {part}", point + 1),
                        notes,
                    )?,
                );
            }
            (labels, point_labels)
        }
        None => (Labels::default(), BTreeMap::new()),
    };
    Ok(Series {
        number,
        index,
        order,
        name,
        categories,
        category_numbers,
        values,
        format,
        x_values,
        x_format,
        shape,
        points,
        marker,
        smooth: flag(ser, "smooth")?,
        labels,
        point_labels,
    })
}

fn parse_legend(node: Node, notes: &mut Notes) -> Result<Legend> {
    let position = val(node, "legendPos").unwrap_or("r");
    if !matches!(position, "r" | "l" | "t" | "b" | "tr") {
        return Err(refuse(format!("legend position {position}")));
    }
    let (props, _) = style::parse_txpr(child(node, "txPr"), "the legend", notes);
    let mut deleted = BTreeSet::new();
    let mut entry_props = BTreeMap::new();
    for entry in children(node, "legendEntry") {
        let Some(index) = index_of(entry, "idx") else {
            continue;
        };
        if flag(entry, "delete")? == Some(true) {
            deleted.insert(index);
        }
        if let Some(txpr) = child(entry, "txPr") {
            entry_props.insert(index, style::parse_txpr(Some(txpr), "the legend", notes).0);
        }
    }
    Ok(Legend {
        position: position.to_string(),
        overlay: flag(node, "overlay")?.unwrap_or(false),
        shape: Shape::parse(child(node, "spPr"), "the legend", false, notes)?,
        props,
        deleted,
        entry_props,
        manual: ManualLayout::parse(node),
    })
}

/// The chart style number (`c14:style` less 100, or `c:style`).
fn chart_style(root: Node) -> Option<u32> {
    for node in root.children().filter(|node| node.is_element()) {
        if is(node, "style") {
            return node.attribute("val")?.trim().parse().ok();
        }
        if node.tag_name().name() == "AlternateContent" {
            for branch in node.children().filter(|node| node.is_element()) {
                if let Some(found) = branch
                    .children()
                    .find(|node| node.is_element() && node.tag_name().name() == "style")
                {
                    let value: u32 = found.attribute("val")?.trim().parse().ok()?;
                    return Some(if found.tag_name().namespace() == Some(style::C) {
                        value
                    } else {
                        value.saturating_sub(100)
                    });
                }
            }
        }
    }
    None
}

/// Whether a series of `plot` takes its colour from the chart style.
fn relies_on_automatic_colour(plot: &Plot) -> bool {
    plot.series.iter().any(|series| {
        if plot.kind.stroked() {
            !series.shape.sets_line()
        } else {
            (0..series.values.len()).any(|point| !series.point_shape(point).sets_fill())
        }
    })
}

/// The plot's (category or x, value or y) axes as indexes into `axes`;
/// Office's automatic axes are added when the plot names none and the plot
/// area has none that fit.
fn resolve_axes(axes: &mut Vec<Axis>, kind: Kind, ids: &[u32]) -> Result<(usize, usize)> {
    let x_role = if kind == Kind::Scatter {
        Role::Value
    } else {
        Role::Category
    };
    let misfit = || {
        refuse(format!(
            "the axes of the {} chart do not fit it",
            kind.name()
        ))
    };
    if !ids.is_empty() {
        let found = ids
            .iter()
            .map(|id| {
                axes.iter().position(|axis| axis.id == *id).ok_or_else(|| {
                    refuse(format!("missing axis {id} of the {} chart", kind.name()))
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let [a, b] = found[..] else {
            return Err(misfit());
        };
        if a == b {
            return Err(misfit());
        }
        return match (axes[a].role, axes[b].role) {
            (Role::Value, Role::Value) if kind == Kind::Scatter => {
                let swap = axes[a].lies_horizontally() == Some(false)
                    && axes[b].lies_horizontally() == Some(true);
                Ok(if swap { (b, a) } else { (a, b) })
            }
            (Role::Category, Role::Value) if kind != Kind::Scatter => Ok((a, b)),
            (Role::Value, Role::Category) if kind != Kind::Scatter => Ok((b, a)),
            _ => Err(misfit()),
        };
    }
    let pick = |role: Role, not: Option<usize>| {
        axes.iter()
            .enumerate()
            .find(|(index, axis)| axis.role == role && Some(*index) != not)
            .map(|(index, _)| index)
    };
    if let Some(a) = pick(x_role, None)
        && let Some(b) = pick(Role::Value, Some(a))
    {
        return Ok((a, b));
    }
    let base = axes.iter().map(|axis| axis.id).max().unwrap_or(0);
    let (x_id, y_id) = (base.wrapping_add(1), base.wrapping_add(2));
    axes.push(Axis::automatic(x_id, x_role, y_id));
    axes.push(Axis::automatic(y_id, Role::Value, x_id));
    Ok((axes.len() - 2, axes.len() - 1))
}

/// Which way each axis runs: a bar chart's categories up the chart, every
/// other category or x axis across it.
fn orient(axes: &[Axis], plots: &[Plot]) -> Result<Vec<Option<bool>>> {
    let mut horizontal = vec![None; axes.len()];
    for plot in plots {
        let Some((x, y)) = plot.axes else { continue };
        let across = !(plot.kind == Kind::Bar && plot.horizontal);
        for (axis, want) in [(x, across), (y, !across)] {
            match horizontal[axis] {
                Some(have) if have != want => {
                    return Err(refuse(
                        "combo of a horizontal bar chart and a line chart on the same axes",
                    ));
                }
                _ => horizontal[axis] = Some(want),
            }
        }
    }
    Ok(horizontal)
}

/// A cached data reference's points (dense from 0) and format code.
struct Cache {
    points: Vec<String>,
    format: String,
    numeric: bool,
}

fn read_cache(node: Option<Node>) -> Result<Option<Cache>> {
    let Some(node) = node else {
        return Ok(None);
    };
    let numeric = node
        .descendants()
        .any(|item| is(item, "numCache") || is(item, "numLit"));
    let format = node
        .descendants()
        .find(|item| is(*item, "formatCode"))
        .and_then(|item| item.text())
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .unwrap_or("General")
        .to_string();
    let mut points = Vec::new();
    for point in node.descendants().filter(|item| is(*item, "pt")) {
        let index: usize = point
            .attribute("idx")
            .and_then(|index| index.trim().parse().ok())
            .ok_or_else(|| refuse("cached chart point has no valid index"))?;
        let value = child(point, "v")
            .and_then(|value| value.text())
            .unwrap_or_default()
            .to_string();
        points.push((index, value));
    }
    points.sort_by_key(|pair| pair.0);
    if points.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(refuse("cached chart points contain duplicate indexes"));
    }
    if points
        .iter()
        .enumerate()
        .any(|(expected, (index, _))| *index != expected)
    {
        return Err(refuse(
            "cached chart points are sparse or do not start at zero",
        ));
    }
    if let Some(count) = node.descendants().find(|item| is(*item, "ptCount")) {
        let declared = count
            .attribute("val")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .ok_or_else(|| refuse("cached chart ptCount is invalid"))?;
        if declared != points.len() {
            return Err(refuse(format!(
                "cached chart ptCount {declared} differs from {} points",
                points.len()
            )));
        }
    }
    Ok(Some(Cache {
        points: points.into_iter().map(|(_, value)| value).collect(),
        format,
        numeric,
    }))
}

/// The first cached text under `node` (`c:v`).
fn first_value(node: Node) -> Option<String> {
    node.descendants()
        .find(|item| is(*item, "v"))
        .map(|item| item.text().unwrap_or_default().to_string())
}

fn index_of(node: Node, name: &str) -> Option<usize> {
    val(node, name).and_then(|value| value.trim().parse().ok())
}

/// `c:numFmt`: the format code and whether it follows the source data.
fn number_format(node: Node) -> Option<(String, bool)> {
    child(node, "numFmt").map(|format| {
        (
            format
                .attribute("formatCode")
                .unwrap_or("General")
                .to_string(),
            matches!(format.attribute("sourceLinked"), Some("1" | "true")),
        )
    })
}

fn range_of(values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    values.fold(None, |range, value| match range {
        None => Some((value, value)),
        Some((low, high)) => Some((low.min(value), high.max(value))),
    })
}

fn format_value(value: f64, code: &str, date1904: bool) -> String {
    crate::xlsx::numfmt::format_number(value, code, date1904).text
}

// ---------------------------------------------------------------- geometry

/// Where each point of each series of `plot` is drawn.
fn marks(plot: &Plot, frame: &Frame, plan_of: &[Option<usize>]) -> Vec<Vec<Mark>> {
    if plot.kind.round() {
        return slices(plot, frame.rect);
    }
    let Some((x_axis, y_axis)) = plot.axes else {
        return Vec::new();
    };
    let (Some(x), Some(y)) = (plan_of[x_axis], plan_of[y_axis]) else {
        return Vec::new();
    };
    match (&frame.plans[x].scale, &frame.plans[y].scale) {
        (Scale::Category(categories), Scale::Value(values)) => match plot.kind {
            Kind::Bar => bar_marks(plot, frame, (x, categories), (y, values)),
            Kind::Line => plot
                .series
                .iter()
                .map(|series| {
                    series
                        .values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| Mark::Dot {
                            x: frame.along(x, categories.center(index as f64)),
                            y: frame.along(y, values.fraction(*value)),
                        })
                        .collect()
                })
                .collect(),
            Kind::Area => area_marks(plot, frame, (x, categories), (y, values)),
            _ => Vec::new(),
        },
        (Scale::Value(xs), Scale::Value(ys)) => plot
            .series
            .iter()
            .map(|series| {
                series
                    .x_values
                    .iter()
                    .zip(&series.values)
                    .map(|(px, py)| Mark::Dot {
                        x: frame.along(x, xs.fraction(*px)),
                        y: frame.along(y, ys.fraction(*py)),
                    })
                    .collect()
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Bars follow Office: a bar is `w = band / (n − (n − 1)·overlap + gap)`
/// wide for `n` series, each series `w·(1 − overlap)` from the last, the
/// cluster centred in its category.
fn bar_marks(
    plot: &Plot,
    frame: &Frame,
    (x, categories): (usize, &CategoryScale),
    (y, values): (usize, &ValueScale),
) -> Vec<Vec<Mark>> {
    let count = categories.count.max(1);
    let n = plot.series.len() as f64;
    let overlap = plot.overlap / 100.0;
    let gap = plot.gap / 100.0;
    let width = categories.width() / (n - (n - 1.0) * overlap + gap);
    let step = width * (1.0 - overlap);
    let cluster = width + (n - 1.0) * step;
    let base = values.cross_value(frame.plans[x].axis.crosses);
    let along_categories = frame.plans[x].horizontal;
    let totals: Vec<f64> = (0..count)
        .map(|index| {
            plot.series
                .iter()
                .map(|series| series.values.get(index).copied().unwrap_or(0.0).abs())
                .sum()
        })
        .collect();
    let (mut positive, mut negative) = (vec![0.0; count], vec![0.0; count]);
    let mut marks = Vec::with_capacity(plot.series.len());
    for (number, series) in plot.series.iter().enumerate() {
        let mut row = Vec::with_capacity(series.values.len());
        for (index, value) in series.values.iter().enumerate() {
            let centre = categories.center(index as f64);
            let unflipped = if categories.reversed {
                1.0 - centre
            } else {
                centre
            };
            let start = unflipped - cluster / 2.0 + number as f64 * step;
            let (a0, a1) = if categories.reversed {
                (1.0 - start - width, 1.0 - start)
            } else {
                (start, start + width)
            };
            let shown = match plot.grouping {
                Grouping::Percent if totals.get(index).is_some_and(|total| *total > 0.0) => {
                    value / totals[index]
                }
                Grouping::Percent => 0.0,
                _ => *value,
            };
            let (v0, v1) = match plot.grouping {
                Grouping::Standard => (base, shown),
                _ if index >= count => (0.0, 0.0),
                _ if shown >= 0.0 => {
                    let v0 = positive[index];
                    positive[index] += shown;
                    (v0, positive[index])
                }
                _ => {
                    let v0 = negative[index];
                    negative[index] += shown;
                    (v0, negative[index])
                }
            };
            let (p0, p1) = (frame.along(x, a0), frame.along(x, a1));
            let q0 = frame.along(y, values.fraction(values.clamp(v0)));
            let q1 = frame.along(y, values.fraction(values.clamp(v1)));
            let rect = if along_categories {
                Rect {
                    x: p0.min(p1),
                    y: q0.min(q1),
                    w: (p1 - p0).abs(),
                    h: (q1 - q0).abs(),
                }
            } else {
                Rect {
                    x: q0.min(q1),
                    y: p0.min(p1),
                    w: (q1 - q0).abs(),
                    h: (p1 - p0).abs(),
                }
            };
            row.push(Mark::Bar {
                rect,
                base: q0,
                end: q1,
                vertical: along_categories,
            });
        }
        marks.push(row);
    }
    marks
}

fn area_marks(
    plot: &Plot,
    frame: &Frame,
    (x, categories): (usize, &CategoryScale),
    (y, values): (usize, &ValueScale),
) -> Vec<Vec<Mark>> {
    let count = categories.count.max(1);
    let base = values.cross_value(frame.plans[x].axis.crosses);
    let totals: Vec<f64> = (0..count)
        .map(|index| {
            plot.series
                .iter()
                .map(|series| series.values.get(index).copied().unwrap_or(0.0).abs())
                .sum()
        })
        .collect();
    let mut lower = vec![0.0; count];
    plot.series
        .iter()
        .map(|series| {
            series
                .values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    let shown = match plot.grouping {
                        Grouping::Percent
                            if totals.get(index).is_some_and(|total| *total > 0.0) =>
                        {
                            value / totals[index]
                        }
                        Grouping::Percent => 0.0,
                        _ => *value,
                    };
                    let (bottom, top) = match plot.grouping {
                        Grouping::Standard => (base, shown),
                        _ if index < count => {
                            let bottom = lower[index];
                            lower[index] += shown;
                            (bottom, lower[index])
                        }
                        _ => (0.0, 0.0),
                    };
                    Mark::Area {
                        x: frame.along(x, categories.center(index as f64)),
                        top: frame.along(y, values.fraction(top)),
                        bottom: frame.along(y, values.fraction(bottom)),
                    }
                })
                .collect()
        })
        .collect()
}

/// Pie slices, or doughnut rings with the first series innermost.
fn slices(plot: &Plot, rect: Rect) -> Vec<Vec<Mark>> {
    let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    let radius = rect.w.min(rect.h) * PIE_SIZE / 2.0;
    let rings = plot.drawn();
    let hole = radius * plot.hole;
    let width = (radius - hole) / rings.len().max(1) as f64;
    rings
        .iter()
        .enumerate()
        .map(|(ring, series)| {
            let inner = hole + width * ring as f64;
            let outer = inner + width;
            let total: f64 = series.values.iter().sum();
            let mut angle = plot.first_slice.to_radians();
            series
                .values
                .iter()
                .map(|value| {
                    let sweep = if total > 0.0 {
                        value / total * TAU
                    } else {
                        0.0
                    };
                    let mark = Mark::Slice {
                        cx,
                        cy,
                        inner,
                        outer,
                        start: angle,
                        end: angle + sweep,
                    };
                    angle += sweep;
                    mark
                })
                .collect()
        })
        .collect()
}

/// Where a data label of `size` (`w` × `h`) is centred for `mark`.
fn label_centre(
    grouping: Grouping,
    mark: &Mark,
    position: Option<&str>,
    (w, h): (f64, f64),
    size: f64,
    marker: f64,
) -> (f64, f64) {
    let gap = 0.3 * size;
    match *mark {
        Mark::Bar {
            rect,
            base,
            end,
            vertical,
        } => {
            let default = if grouping == Grouping::Standard {
                "outEnd"
            } else {
                "ctr"
            };
            // Screen units from the bar's base towards its end.
            let direction = if vertical {
                if end <= base { -1.0 } else { 1.0 }
            } else if end >= base {
                1.0
            } else {
                -1.0
            };
            let extent = if vertical { h } else { w };
            let along = match position.unwrap_or(default) {
                "inEnd" => end - direction * (gap + extent / 2.0),
                "inBase" => base + direction * (gap + extent / 2.0),
                "ctr" => (base + end) / 2.0,
                _ => end + direction * (gap + extent / 2.0),
            };
            if vertical {
                (rect.x + rect.w / 2.0, along)
            } else {
                (along, rect.y + rect.h / 2.0)
            }
        }
        Mark::Dot { x, y } => {
            let offset = marker / 2.0 + gap;
            match position.unwrap_or("r") {
                "l" => (x - offset - w / 2.0, y),
                "t" => (x, y - offset - h / 2.0),
                "b" => (x, y + offset + h / 2.0),
                "ctr" => (x, y),
                _ => (x + offset + w / 2.0, y),
            }
        }
        Mark::Area { x, top, bottom } => (x, (top + bottom) / 2.0),
        Mark::Slice {
            cx,
            cy,
            inner,
            outer,
            start,
            end,
        } => {
            let radius = match position.unwrap_or("bestFit") {
                "outEnd" => outer + gap + w.max(h) / 2.0,
                "inEnd" => (outer - gap - w.max(h) / 2.0).max(inner),
                "ctr" => (inner + outer) / 2.0,
                _ if inner > 0.0 => (inner + outer) / 2.0,
                _ => outer * 0.62,
            };
            style::on_circle(cx, cy, radius, (start + end) / 2.0)
        }
    }
}
