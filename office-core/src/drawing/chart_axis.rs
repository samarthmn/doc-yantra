//! Chart axes (DK-19): what `c:catAx`, `c:dateAx` and `c:valAx` say, the
//! scales they give, where they go in the plot area and how they are drawn.
//!
//! Automatic value scales follow Office's rule (see `ValueScale::new`): round
//! ends and a round major unit, from zero unless the data sit in a narrow
//! band, with fewer intervals on a shorter axis (`LABEL_SPACING`). The file's
//! minimum, maximum and major unit win.

use super::chart_style::{
    Block, Notes, Paragraphs, Pen, Rect, Shape, TextStyle, Title, Typesetter, child, flag, num,
    refuse, rgb, segment, val,
};
use crate::Result;
use crate::layout::Positioned;
use crate::oxml::dml::CharProps;
use crate::oxml::theme::Theme;
use roxmltree::Node;

/// The automatic axis line (the engine's look before DK-19).
const AXIS_LINE: (crate::oxml::Rgba, f64) = (rgb(80, 80, 80), 0.7);
/// The automatic gridline.
const GRID_LINE: (crate::oxml::Rgba, f64) = (rgb(210, 210, 210), 0.3);
/// The automatic minor gridline.
const MINOR_GRID_LINE: (crate::oxml::Rgba, f64) = (rgb(230, 230, 230), 0.3);
/// Tick mark length in points.
const TICK: f64 = 4.0;
/// Space between an axis title and the labels, in points.
const TITLE_GAP: f64 = 4.0;
/// The most intervals a value axis may have.
const MAX_INTERVALS: f64 = 1000.0;
/// The most intervals an automatic major unit gives.
const AUTO_INTERVALS: f64 = 10.0;
/// How far apart an automatic major unit's labels must sit along their axis:
/// at least this many times the labels' extent along it (their height on a
/// vertical axis, their width on a horizontal one). Fitted to Office (visual
/// check ruling R32, which replaces "ten intervals at every size"): the same
/// clustered column chart, values up to 18 with 11.97 pt labels, steps by 5
/// in Office's Word export (a 432 x 252 pt chart whose plot is about 153 pt
/// tall) and Excel export (plot about 148 pt), and by 2 in its PowerPoint
/// export (a 720 x 420 pt chart, plot about 321 pt). Two-point steps are
/// 15.3 pt apart on the Word plot and 32.1 pt on the PowerPoint one; the
/// 14.4 pt label line needs 18 pt.
pub(crate) const LABEL_SPACING: f64 = 1.25;

/// Whether an automatic major unit leaves its labels room along the axis;
/// called with the candidate scale's minimum, maximum and major unit.
pub(crate) type Room<'a> = &'a mut dyn FnMut(f64, f64, f64) -> bool;

/// What an axis measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Categories (`c:catAx`, and `c:dateAx`, spaced evenly).
    Category,
    /// Values (`c:valAx`).
    Value,
}

/// Where an axis crosses the axis it is drawn against (`c:crosses`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Crosses {
    /// At zero, or at the end nearest zero.
    AutoZero,
    /// At the minimum.
    Min,
    /// At the maximum.
    Max,
    /// At a value (`c:crossesAt`), or a category number on a category axis.
    At(f64),
}

/// A tick mark style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tick {
    /// No mark.
    None,
    /// Inside the plot.
    In,
    /// Outside the plot.
    Out,
    /// Across the axis line.
    Cross,
}

/// Where tick labels go (`c:tickLblPos`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LabelPos {
    /// Next to the axis line.
    NextTo,
    /// At the low end of the axis it crosses.
    Low,
    /// At the high end of the axis it crosses.
    High,
    /// No labels.
    None,
}

/// One parsed axis.
#[derive(Debug, Clone)]
pub(crate) struct Axis {
    /// How messages name the axis ("the value axis").
    pub(crate) name: String,
    /// `c:axId`.
    pub(crate) id: u32,
    /// Category or value.
    pub(crate) role: Role,
    /// `c:axPos` (`b`, `l`, `t`, `r`).
    pub(crate) position: Option<String>,
    /// `c:delete`.
    pub(crate) deleted: bool,
    /// `c:orientation maxMin`.
    pub(crate) reversed: bool,
    /// `c:min`.
    pub(crate) min: Option<f64>,
    /// `c:max`.
    pub(crate) max: Option<f64>,
    /// `c:majorUnit`.
    pub(crate) major: Option<f64>,
    /// `c:minorUnit`.
    pub(crate) minor: Option<f64>,
    /// `c:crosses` / `c:crossesAt`.
    pub(crate) crosses: Crosses,
    /// `c:crossAx`.
    pub(crate) cross_axis: Option<u32>,
    /// `c:crossBetween`: `true` is `between`, `false` is `midCat`.
    pub(crate) between: Option<bool>,
    /// `c:numFmt`: the format code and whether it follows the source data.
    pub(crate) format: Option<(String, bool)>,
    /// `c:majorGridlines`.
    pub(crate) major_grid: Option<Shape>,
    /// `c:minorGridlines`.
    pub(crate) minor_grid: Option<Shape>,
    /// `c:majorTickMark` (none unless the file sets one).
    pub(crate) major_tick: Tick,
    /// `c:minorTickMark`.
    pub(crate) minor_tick: Tick,
    /// `c:tickLblPos`.
    pub(crate) labels: LabelPos,
    /// `c:tickLblSkip`.
    pub(crate) label_skip: Option<usize>,
    /// The axis line (`c:spPr`).
    pub(crate) shape: Shape,
    /// The labels' text (`c:txPr`).
    pub(crate) props: CharProps,
    /// The labels' rotation in degrees.
    pub(crate) rotation: Option<f64>,
    /// `c:title`.
    pub(crate) title: Option<Title>,
}

impl Axis {
    /// Reads a `c:catAx`, `c:dateAx` or `c:valAx`; `name` names it in
    /// messages ("the value axis").
    pub(crate) fn parse(node: Node, name: &str, notes: &mut Notes) -> Result<Axis> {
        let role = if node.tag_name().name() == "valAx" {
            Role::Value
        } else {
            Role::Category
        };
        let scaling = child(node, "scaling");
        if scaling
            .and_then(|scaling| child(scaling, "logBase"))
            .is_some()
        {
            return Err(refuse(format!("logarithmic scale on {name}")));
        }
        if child(node, "dispUnits").is_some() {
            return Err(refuse(format!("display units on {name}")));
        }
        let tick = |element| match val(node, element) {
            Some("in") => Tick::In,
            Some("out") => Tick::Out,
            Some("cross") => Tick::Cross,
            _ => Tick::None,
        };
        let grid = |element: &str, part: String, notes: &mut Notes| {
            child(node, element)
                .map(|grid| Shape::parse(child(grid, "spPr"), &part, false, notes))
                .transpose()
        };
        let (props, rotation) = super::chart_style::parse_txpr(
            child(node, "txPr"),
            &format!("the labels of {name}"),
            notes,
        );
        Ok(Axis {
            name: name.to_string(),
            id: val(node, "axId")
                .and_then(|id| id.trim().parse().ok())
                .unwrap_or(0),
            role,
            position: val(node, "axPos").map(str::to_string),
            deleted: flag(node, "delete")?.unwrap_or(false),
            reversed: scaling.and_then(|scaling| val(scaling, "orientation")) == Some("maxMin"),
            min: scaling.and_then(|scaling| num(scaling, "min")),
            max: scaling.and_then(|scaling| num(scaling, "max")),
            major: num(node, "majorUnit").filter(|unit| *unit > 0.0),
            minor: num(node, "minorUnit").filter(|unit| *unit > 0.0),
            crosses: match (num(node, "crossesAt"), val(node, "crosses")) {
                (Some(at), _) => Crosses::At(at),
                (None, Some("min")) => Crosses::Min,
                (None, Some("max")) => Crosses::Max,
                _ => Crosses::AutoZero,
            },
            cross_axis: val(node, "crossAx").and_then(|id| id.trim().parse().ok()),
            between: val(node, "crossBetween").map(|value| value != "midCat"),
            format: child(node, "numFmt").map(|format| {
                (
                    format
                        .attribute("formatCode")
                        .unwrap_or("General")
                        .to_string(),
                    matches!(format.attribute("sourceLinked"), Some("1" | "true")),
                )
            }),
            major_grid: grid("majorGridlines", format!("the gridlines of {name}"), notes)?,
            minor_grid: grid(
                "minorGridlines",
                format!("the minor gridlines of {name}"),
                notes,
            )?,
            major_tick: tick("majorTickMark"),
            minor_tick: tick("minorTickMark"),
            labels: match val(node, "tickLblPos") {
                Some("low") => LabelPos::Low,
                Some("high") => LabelPos::High,
                Some("none") => LabelPos::None,
                _ => LabelPos::NextTo,
            },
            label_skip: num(node, "tickLblSkip")
                .filter(|skip| *skip >= 1.0)
                .map(|skip| skip as usize),
            shape: Shape::parse(child(node, "spPr"), name, false, notes)?,
            props,
            rotation,
            title: child(node, "title")
                .map(|title| Title::parse(title, &format!("the title of {name}"), notes))
                .transpose()?,
        })
    }

    /// The axis Office assumes when a plot names none.
    pub(crate) fn automatic(id: u32, role: Role, cross_axis: u32) -> Axis {
        Axis {
            name: match role {
                Role::Category => "the category axis",
                Role::Value => "the value axis",
            }
            .to_string(),
            id,
            role,
            position: None,
            deleted: false,
            reversed: false,
            min: None,
            max: None,
            major: None,
            minor: None,
            crosses: Crosses::AutoZero,
            cross_axis: Some(cross_axis),
            between: None,
            format: None,
            major_grid: None,
            minor_grid: None,
            major_tick: Tick::None,
            minor_tick: Tick::None,
            labels: LabelPos::NextTo,
            label_skip: None,
            shape: Shape::default(),
            props: CharProps::default(),
            rotation: None,
            title: None,
        }
    }

    /// Whether `c:axPos` puts the axis along the top or bottom.
    pub(crate) fn lies_horizontally(&self) -> Option<bool> {
        match self.position.as_deref() {
            Some("b" | "t") => Some(true),
            Some("l" | "r") => Some(false),
            _ => None,
        }
    }
}

/// A value axis scale.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ValueScale {
    /// The lowest value.
    pub(crate) min: f64,
    /// The highest value.
    pub(crate) max: f64,
    /// The major unit.
    pub(crate) major: f64,
    /// The minor unit.
    pub(crate) minor: f64,
    /// `maxMin`.
    pub(crate) reversed: bool,
}

/// One end of a value scale before its major unit is known.
#[derive(Debug, Clone, Copy)]
enum End {
    /// Used as it is: the file's `c:min` or `c:max`, zero, or a 100 % end.
    Fixed(f64),
    /// Rounded out to a whole major unit.
    Target(f64),
}

impl End {
    fn value(self) -> f64 {
        match self {
            End::Fixed(value) | End::Target(value) => value,
        }
    }

    /// As a minimum: a target becomes the first whole unit at or below it.
    fn low(self, unit: f64) -> f64 {
        match self {
            End::Fixed(value) => value,
            End::Target(value) => (value / unit + 1e-9).floor() * unit,
        }
    }

    /// As a maximum: a target becomes the first whole unit above it.
    fn high(self, unit: f64) -> f64 {
        match self {
            End::Fixed(value) => value,
            End::Target(value) => ((value / unit + 1e-9).floor() + 1.0) * unit,
        }
    }
}

/// Office's automatic ends for data from `low` to `high` (Microsoft KB 214075
/// and Peltier Tech; see `ValueScale::new`). A 100 % plot runs to ±1.
fn automatic_ends(low: f64, high: f64, percent: bool) -> (End, End) {
    use End::{Fixed, Target};
    if percent {
        return match (low < 0.0, high > 0.0) {
            (true, true) => (Fixed(-1.0), Fixed(1.0)),
            (true, false) => (Fixed(-1.0), Fixed(0.0)),
            _ => (Fixed(0.0), Fixed(1.0)),
        };
    }
    // A single value is measured from zero; no data runs from 0 to 1.
    let (low, high) = match (low, high) {
        _ if low < high => (low, high),
        _ if high > 0.0 => (0.0, high),
        _ if low < 0.0 => (low, 0.0),
        _ => return (Fixed(0.0), Fixed(1.0)),
    };
    let headroom = (high - low) / 20.0;
    if low >= 0.0 {
        // Zero, unless the range is at most 1/6 (16.667 %) of the maximum.
        let min = if high - low > high / 6.0 {
            Fixed(0.0)
        } else {
            Target(low - headroom)
        };
        (min, Target(high + headroom))
    } else if high <= 0.0 {
        let max = if high - low > -low / 6.0 {
            Fixed(0.0)
        } else {
            Target(high + headroom)
        };
        (Target(low - headroom), max)
    } else {
        (Target(low - headroom), Target(high + headroom))
    }
}

/// The automatic major unit: the smallest 1, 2 or 5 × 10ⁿ that spans `min`
/// to `max` in at most `AUTO_INTERVALS` intervals once they are rounded out
/// to it, and whose labels `room` accepts (a single interval is always
/// accepted: no unit gives fewer).
fn round_unit(min: End, max: End, room: Room) -> f64 {
    let span = max.value() - min.value();
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    // No unit under a tenth of the span fits, so start a decade below it.
    let first = (span / AUTO_INTERVALS).log10().floor().clamp(-330.0, 330.0) as i32 - 1;
    for exponent in first..first + 8 {
        for step in [1.0, 2.0, 5.0] {
            let unit = decimal(step, exponent);
            let (low, high) = (min.low(unit), max.high(unit));
            let intervals = (high - low) / unit;
            if intervals <= AUTO_INTERVALS + 1e-9
                && (intervals <= 1.0 + 1e-9 || room(low, high, unit))
            {
                return unit;
            }
        }
    }
    decimal(1.0, first + 8)
}

/// `step` × 10^`exponent`, rounded once, so 0.1 or 0.2 is the closest
/// binary value and the labels print as written.
fn decimal(step: f64, exponent: i32) -> f64 {
    // Powers of ten up to 10^22 are exact binary values.
    let power = |exponent: i32| {
        if exponent <= 22 {
            10f64.powi(exponent)
        } else {
            10f64.powf(f64::from(exponent))
        }
    };
    if exponent >= 0 {
        step * power(exponent)
    } else {
        step / power(-exponent)
    }
}

impl ValueScale {
    /// The scale of `axis` for data from `low` to `high`; `percent` is a
    /// 100 % stacked plot, measured in fractions of one.
    ///
    /// Automatic ends follow Microsoft KB 214075 ("XL2000: How Chart Axis
    /// Limits Are Determined", also Q101939) as corrected by Jon Peltier's
    /// tests in Excel 2007 and 2010 ("How Excel Calculates Automatic Chart
    /// Axis Limits", peltiertech.com): the maximum is the first major unit
    /// above `Ymax + (Ymax − Ymin)/20`; the minimum is zero unless the range
    /// is at most a sixth of `Ymax`, and then the first major unit at or below
    /// `Ymin − (Ymax − Ymin)/20` (the KB's divisor of 2 is its typo, Peltier
    /// found). Negative data mirror this, and data on both sides of zero get
    /// the headroom at both ends. The same rule serves line, column, bar,
    /// area and both axes of a scatter chart (Peltier; the KB's scatter
    /// exception is not what Excel does). A fixed `c:min` or `c:max` stands
    /// in for `Ymin` or `Ymax`. Office does not document the automatic major
    /// unit; it is the smallest 1, 2 or 5 × 10ⁿ giving at most ten intervals
    /// whose labels `room` accepts (`round_unit`; the chart accepts a unit
    /// whose labels sit at least `LABEL_SPACING` times their extent apart),
    /// which gives Office's own default charts their axes.
    pub(crate) fn new(axis: &Axis, low: f64, high: f64, percent: bool, room: Room) -> Result<Self> {
        let (auto_min, auto_max) =
            automatic_ends(axis.min.unwrap_or(low), axis.max.unwrap_or(high), percent);
        let min_end = axis.min.map_or(auto_min, End::Fixed);
        let max_end = axis.max.map_or(auto_max, End::Fixed);
        let mut major = match axis.major {
            Some(major) => major,
            None => round_unit(min_end, max_end, &mut *room),
        };
        let (mut min, mut max) = (min_end.low(major), max_end.high(major));
        if max <= min {
            let unit = axis.major.unwrap_or_else(|| min.abs().max(1.0));
            if axis.max.is_some() && axis.min.is_none() {
                min = max - unit;
            } else {
                max = min + unit;
            }
            if axis.major.is_none() {
                major = round_unit(End::Fixed(min), End::Fixed(max), room);
            }
        }
        if !min.is_finite() || !max.is_finite() {
            return Err(refuse(format!("value scale out of range on {}", axis.name)));
        }
        if !major.is_finite() || major <= 0.0 || (max - min) / major > MAX_INTERVALS {
            return Err(refuse(format!(
                "major unit {major} gives more than {MAX_INTERVALS} intervals on {}",
                axis.name
            )));
        }
        let minor = axis.minor.unwrap_or(major / 5.0);
        let draws_minor = axis.minor_grid.is_some() || !matches!(axis.minor_tick, Tick::None);
        if draws_minor && (max - min) / minor > 5.0 * MAX_INTERVALS {
            return Err(refuse(format!(
                "minor unit {minor} gives more than {} intervals on {}",
                5.0 * MAX_INTERVALS,
                axis.name
            )));
        }
        Ok(ValueScale {
            min,
            max,
            major,
            minor,
            reversed: axis.reversed,
        })
    }

    /// Where `value` sits along the axis, from 0 (its start) to 1.
    pub(crate) fn fraction(&self, value: f64) -> f64 {
        let fraction = (value - self.min) / (self.max - self.min);
        if self.reversed {
            1.0 - fraction
        } else {
            fraction
        }
    }

    /// `value` kept inside the scale.
    pub(crate) fn clamp(&self, value: f64) -> f64 {
        value.clamp(self.min, self.max)
    }

    /// The values at `unit` steps from the minimum to the maximum.
    pub(crate) fn steps(&self, unit: f64) -> Vec<f64> {
        let count = ((self.max - self.min) / unit + 1e-9).floor() as usize;
        (0..=count)
            .map(|step| {
                let value = self.min + unit * step as f64;
                if value.abs() < unit * 1e-9 {
                    0.0
                } else {
                    value
                }
            })
            .collect()
    }

    /// Where an axis crossing this one with `crosses` meets it, as a value.
    pub(crate) fn cross_value(&self, crosses: Crosses) -> f64 {
        match crosses {
            Crosses::AutoZero if self.min <= 0.0 && self.max >= 0.0 => 0.0,
            Crosses::AutoZero if self.min > 0.0 => self.min,
            Crosses::AutoZero => self.max,
            Crosses::Min => self.min,
            Crosses::Max => self.max,
            Crosses::At(value) => self.clamp(value),
        }
    }
}

/// A category axis scale.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CategoryScale {
    /// The number of categories.
    pub(crate) count: usize,
    /// Categories fill bands (`between`) rather than sit on tick marks.
    pub(crate) between: bool,
    /// `maxMin`.
    pub(crate) reversed: bool,
}

impl CategoryScale {
    fn flip(&self, fraction: f64) -> f64 {
        if self.reversed {
            1.0 - fraction
        } else {
            fraction
        }
    }

    /// Where category `index` (counted from 0, fractions allowed) sits.
    pub(crate) fn center(&self, index: f64) -> f64 {
        let count = self.count.max(1) as f64;
        self.flip(if self.between {
            (index + 0.5) / count
        } else if self.count <= 1 {
            0.5
        } else {
            index / (count - 1.0)
        })
    }

    /// The share of the axis one category takes.
    pub(crate) fn width(&self) -> f64 {
        let count = self.count.max(1) as f64;
        if self.between || self.count <= 1 {
            1.0 / count
        } else {
            1.0 / (count - 1.0)
        }
    }

    /// The tick mark and gridline positions.
    pub(crate) fn marks(&self) -> Vec<f64> {
        if self.between {
            (0..=self.count.max(1))
                .map(|edge| self.flip(edge as f64 / self.count.max(1) as f64))
                .collect()
        } else {
            (0..self.count.max(1))
                .map(|index| self.center(index as f64))
                .collect()
        }
    }

    /// Where an axis crossing this one with `crosses` meets it.
    pub(crate) fn cross_fraction(&self, crosses: Crosses) -> f64 {
        let count = self.count.max(1) as f64;
        let edge = |number: f64| {
            let span = if self.between {
                count
            } else {
                (count - 1.0).max(1.0)
            };
            ((number - 1.0) / span).clamp(0.0, 1.0)
        };
        self.flip(match crosses {
            Crosses::AutoZero | Crosses::Min => 0.0,
            Crosses::Max => 1.0,
            Crosses::At(number) => edge(number),
        })
    }
}

/// A scale of either kind.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Scale {
    /// A value axis.
    Value(ValueScale),
    /// A category axis.
    Category(CategoryScale),
}

impl Scale {
    /// Where an axis crossing this one with `crosses` meets it, from 0 to 1.
    pub(crate) fn cross_fraction(&self, crosses: Crosses) -> f64 {
        match self {
            Scale::Value(scale) => scale.fraction(scale.cross_value(crosses)),
            Scale::Category(scale) => scale.cross_fraction(crosses),
        }
        .clamp(0.0, 1.0)
    }
}

/// One axis ready for layout: its scale, direction, labels and title.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// The axis.
    pub(crate) axis: Axis,
    /// Whether the axis runs left to right (else bottom to top).
    pub(crate) horizontal: bool,
    /// Its scale.
    pub(crate) scale: Scale,
    /// The tick labels: where each sits (0 to 1) and its text.
    pub(crate) labels: Vec<(f64, String)>,
    /// The labels' formatting.
    pub(crate) style: TextStyle,
    /// The title's paragraphs, if it has one.
    pub(crate) title: Option<Paragraphs>,
    /// The rotation of the title when the file sets none.
    pub(crate) title_rotation: f64,
    /// The plan of the axis this one is drawn against.
    pub(crate) cross: Option<usize>,
}

impl Plan {
    fn visible(&self) -> bool {
        !self.axis.deleted
    }

    /// Where this axis's line sits across the plot, from 0 (left or bottom)
    /// to 1.
    fn cross(&self, plans: &[Plan]) -> f64 {
        self.cross
            .and_then(|index| plans.get(index))
            .map_or(0.0, |other| other.scale.cross_fraction(self.axis.crosses))
    }
}

/// An axis laid out in the plot area.
#[derive(Debug, Clone)]
struct Placed {
    /// The axis line's position across the plot (x for a vertical axis, y
    /// for a horizontal one).
    line: f64,
    /// Where labels hang from, across the plot.
    anchor: f64,
    /// `+1.0` when labels go right of or above the anchor, `-1.0` for left
    /// or below.
    side: f64,
    /// The shaped labels.
    labels: Vec<(f64, Block)>,
    /// Every how many labels one is drawn.
    skip: usize,
    /// The shaped title.
    title: Option<Block>,
    /// Space from the anchor out to the labels' far edge.
    band: f64,
    /// The gap between the axis line and its labels.
    gap: f64,
}

/// The plot area's inner box and its axes.
#[derive(Debug, Clone)]
pub(crate) struct Frame {
    /// The box the data is drawn in.
    pub(crate) rect: Rect,
    /// The plans, in the order given.
    pub(crate) plans: Vec<Plan>,
    placed: Vec<Option<Placed>>,
}

impl Frame {
    /// Lays out `plans` in the plot area `outer`; with `inner` set, `outer`
    /// is already the box inside the axis labels (a manual inner layout).
    pub(crate) fn layout(
        plans: Vec<Plan>,
        outer: Rect,
        inner: bool,
        ts: &Typesetter,
    ) -> Result<Frame> {
        struct Pending {
            cross: f64,
            side: f64,
            at_edge: bool,
            labels: Vec<(f64, Block)>,
            label_extent: f64,
            title: Option<Block>,
            gap: f64,
            tick: f64,
        }
        let mut pending: Vec<Option<Pending>> = Vec::with_capacity(plans.len());
        let (mut left, mut right, mut top, mut bottom) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
        for plan in &plans {
            if !plan.visible() {
                pending.push(None);
                continue;
            }
            let cross = plan.cross(&plans);
            let at_high = cross > 1.0 - 1e-9;
            let at_low = cross < 1e-9;
            let (side, at_edge) = match plan.axis.labels {
                LabelPos::NextTo | LabelPos::None => {
                    (if at_high { 1.0 } else { -1.0 }, at_high || at_low)
                }
                LabelPos::Low => (-1.0, true),
                LabelPos::High => (1.0, true),
            };
            let rotation = plan.axis.rotation.unwrap_or(0.0);
            let mut labels = Vec::new();
            if plan.axis.labels != LabelPos::None {
                for (fraction, text) in &plan.labels {
                    let mut block = ts.plain(text, &plan.style)?;
                    block.rotation = rotation;
                    labels.push((*fraction, block));
                }
            }
            let label_extent = labels
                .iter()
                .map(|(_, block)| {
                    let (w, h) = block.extent();
                    if plan.horizontal { h } else { w }
                })
                .fold(0.0, f64::max);
            let title = match &plan.title {
                Some(paragraphs) => {
                    let mut block = ts.block(paragraphs, None)?;
                    block.rotation = plan
                        .axis
                        .title
                        .as_ref()
                        .and_then(|title| title.rotation)
                        .unwrap_or(plan.title_rotation);
                    (!block.is_empty()).then_some(block)
                }
                None => None,
            };
            let overlay = plan.axis.title.as_ref().is_some_and(|title| title.overlay);
            let title_extent = match (&title, overlay) {
                (Some(block), false) => {
                    let (w, h) = block.extent();
                    TITLE_GAP + if plan.horizontal { h } else { w }
                }
                _ => 0.0,
            };
            let gap = 0.4 * plan.style.size;
            let tick = if matches!(plan.axis.major_tick, Tick::Out | Tick::Cross) {
                TICK
            } else {
                0.0
            };
            let reserve = if at_edge && !labels.is_empty() {
                tick + gap + label_extent
            } else if at_edge {
                tick
            } else {
                0.0
            } + title_extent;
            if !inner {
                match (plan.horizontal, side > 0.0) {
                    (true, true) => top += reserve,
                    (true, false) => bottom += reserve,
                    (false, true) => right += reserve,
                    (false, false) => left += reserve,
                }
            }
            pending.push(Some(Pending {
                cross,
                side,
                at_edge,
                labels,
                label_extent,
                title,
                gap,
                tick,
            }));
        }
        let w = (outer.w - left - right).max(10.0);
        let h = (outer.h - top - bottom).max(10.0);
        let rect = Rect {
            x: outer.x + left,
            y: outer.y + top,
            w,
            h,
        };
        let mut placed = Vec::with_capacity(plans.len());
        for (plan, pending) in plans.iter().zip(pending) {
            let Some(pending) = pending else {
                placed.push(None);
                continue;
            };
            let line = if plan.horizontal {
                rect.y + rect.h * (1.0 - pending.cross)
            } else {
                rect.x + rect.w * pending.cross
            };
            let anchor = match (plan.axis.labels, plan.horizontal) {
                (LabelPos::Low, true) => rect.bottom(),
                (LabelPos::Low, false) => rect.x,
                (LabelPos::High, true) => rect.y,
                (LabelPos::High, false) => rect.right(),
                _ => line,
            };
            let skip = match plan.axis.label_skip {
                Some(skip) => skip,
                None => auto_skip(plan, &pending.labels, &rect),
            };
            let band = match (pending.at_edge, pending.labels.is_empty()) {
                (true, false) => pending.tick + pending.gap + pending.label_extent,
                (true, true) => pending.tick,
                (false, _) => 0.0,
            };
            placed.push(Some(Placed {
                line,
                anchor,
                side: pending.side,
                labels: pending.labels,
                skip: skip.max(1),
                title: pending.title,
                band,
                gap: pending.gap + pending.tick,
            }));
        }
        Ok(Frame {
            rect,
            plans,
            placed,
        })
    }

    /// The screen position of `fraction` along plan `index`'s axis.
    pub(crate) fn along(&self, index: usize, fraction: f64) -> f64 {
        if self.plans[index].horizontal {
            self.rect.x + self.rect.w * fraction
        } else {
            self.rect.bottom() - self.rect.h * fraction
        }
    }

    /// Draws the gridlines.
    pub(crate) fn draw_grid(&self, theme: &Theme, out: &mut Vec<Positioned>) {
        for (index, plan) in self.plans.iter().enumerate() {
            if !plan.visible() {
                continue;
            }
            let grids = [
                (plan.axis.minor_grid.as_ref(), MINOR_GRID_LINE, true),
                (plan.axis.major_grid.as_ref(), GRID_LINE, false),
            ];
            for (grid, auto, minor) in grids {
                let Some(pen) = grid.and_then(|grid| grid.line(theme, Some(auto))) else {
                    continue;
                };
                for fraction in self.marks(index, minor) {
                    let at = self.along(index, fraction);
                    if plan.horizontal {
                        segment(out, (at, self.rect.y), (at, self.rect.bottom()), &pen);
                    } else {
                        segment(out, (self.rect.x, at), (self.rect.right(), at), &pen);
                    }
                }
            }
        }
    }

    fn marks(&self, index: usize, minor: bool) -> Vec<f64> {
        match &self.plans[index].scale {
            Scale::Value(scale) => scale
                .steps(if minor { scale.minor } else { scale.major })
                .into_iter()
                .map(|value| scale.fraction(value))
                .collect(),
            Scale::Category(scale) => {
                if minor {
                    Vec::new()
                } else {
                    scale.marks()
                }
            }
        }
    }

    /// Draws the axis lines, tick marks, labels and titles.
    pub(crate) fn draw_axes(&self, theme: &Theme, out: &mut Vec<Positioned>) -> Result<()> {
        for (index, (plan, placed)) in self.plans.iter().zip(&self.placed).enumerate() {
            let Some(placed) = placed else {
                continue;
            };
            let pen = plan.axis.shape.line(theme, Some(AXIS_LINE));
            if let Some(pen) = &pen {
                self.draw_line(index, placed, pen, out);
            }
            for (number, (fraction, block)) in placed.labels.iter().enumerate() {
                if number % placed.skip != 0 {
                    continue;
                }
                let (w, h) = block.extent();
                let at = self.along(index, *fraction);
                let offset = placed.gap;
                let (cx, cy) = if plan.horizontal {
                    // `side` +1 is above the anchor; screen y grows downwards.
                    (at, placed.anchor - placed.side * (offset + h / 2.0))
                } else {
                    (placed.anchor + placed.side * (offset + w / 2.0), at)
                };
                block.draw(cx, cy, out)?;
            }
            if let Some(title) = &placed.title {
                let (w, h) = title.extent();
                let edge = if placed.band > 0.0 {
                    placed.anchor
                        - placed.side * placed.band * if plan.horizontal { 1.0 } else { -1.0 }
                } else if plan.horizontal {
                    if placed.side > 0.0 {
                        self.rect.y
                    } else {
                        self.rect.bottom()
                    }
                } else if placed.side > 0.0 {
                    self.rect.right()
                } else {
                    self.rect.x
                };
                if plan.horizontal {
                    let cy = edge - placed.side * (TITLE_GAP + h / 2.0);
                    title.draw(self.rect.x + self.rect.w / 2.0, cy, out)?;
                } else {
                    let cx = edge + placed.side * (TITLE_GAP + w / 2.0);
                    title.draw(cx, self.rect.y + self.rect.h / 2.0, out)?;
                }
            }
        }
        Ok(())
    }

    fn draw_line(&self, index: usize, placed: &Placed, pen: &Pen, out: &mut Vec<Positioned>) {
        let plan = &self.plans[index];
        let (start, end) = (self.along(index, 0.0), self.along(index, 1.0));
        let line = placed.line;
        if plan.horizontal {
            segment(out, (start, line), (end, line), pen);
        } else {
            segment(out, (line, start), (line, end), pen);
        }
        let ticks = [
            (plan.axis.major_tick, false, TICK),
            (plan.axis.minor_tick, true, TICK / 2.0),
        ];
        for (tick, minor, length) in ticks {
            // `outward` points away from the plot, towards the labels.
            let (inside, outside) = match tick {
                Tick::None => continue,
                Tick::In => (length, 0.0),
                Tick::Out => (0.0, length),
                Tick::Cross => (length / 2.0, length / 2.0),
            };
            let outward = if plan.horizontal {
                -placed.side
            } else {
                placed.side
            };
            for fraction in self.marks(index, minor) {
                let at = self.along(index, fraction);
                let (from, to) = (line - outward * inside, line + outward * outside);
                if plan.horizontal {
                    segment(out, (at, from), (at, to), pen);
                } else {
                    segment(out, (from, at), (to, at), pen);
                }
            }
        }
    }
}

/// Every how many category labels one fits without overlapping.
fn auto_skip(plan: &Plan, labels: &[(f64, Block)], rect: &Rect) -> usize {
    let Scale::Category(scale) = &plan.scale else {
        return 1;
    };
    let room = scale.width() * if plan.horizontal { rect.w } else { rect.h };
    let need = labels
        .iter()
        .map(|(_, block)| {
            let (w, h) = block.extent();
            if plan.horizontal { w } else { h }
        })
        .fold(0.0, f64::max)
        + 0.3 * plan.style.size;
    if room <= 0.0 {
        return labels.len().max(1);
    }
    (need / room).ceil().max(1.0) as usize
}
