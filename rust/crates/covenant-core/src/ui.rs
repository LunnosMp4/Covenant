//! Generative-UI contract, ported from `src/shared/ui/spec.ts`,
//! `src/shared/ui/validate.ts`, `src/shared/ui/chart.ts`,
//! `src/shared/ui/describe.ts`, `src/shared/ui/generated.ts`,
//! `src/shared/ui/frame.ts` and `src/renderer/src/ui/surface/{rowAction,sparkline}.ts`.
//!
//! The model can answer with a declarative *surface* instead of prose. The
//! schema is deliberately tiny: a map of nodes, a root id, and per-node props
//! validated against hard limits before anything reaches the renderer. This
//! module is the trust gate plus the pure projections the rest of the app
//! needs: the plain-text fallback, the chart plot description, the sparkline
//! geometry and the row-action interpolation.
//!
//! Charts are described as a **neutral** [`ChartPlot`] (series forms, axes,
//! colours, legend/zoom flags) — never as ECharts options. The renderer owns
//! everything about how a chart is drawn.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `ui-v1`, the only accepted version.
pub const UI_SPEC_VERSION: &str = "ui-v1";

/// Maximum number of elements in a spec (from `validate.ts`).
pub const MAX_ELEMENTS: usize = 24;
/// Maximum nesting depth.
pub const MAX_DEPTH: usize = 6;
/// Node ids are bounded so a spec cannot smuggle a payload through them.
pub const MAX_ID_LENGTH: usize = 64;
/// Serialized spec size cap.
pub const MAX_SPEC_BYTES: usize = 32_768;
/// Total bytes of visuals allowed in one answer.
pub const MAX_ANSWER_BYTES: usize = 262_144;
/// Surfaces allowed per answer.
pub const MAX_SURFACES_PER_ANSWER: usize = 3;
/// Free text inside a Text node.
pub const MAX_TEXT_LENGTH: usize = 1_200;
/// Table columns.
pub const MAX_TABLE_COLUMNS: usize = 8;
/// Table rows.
pub const MAX_TABLE_ROWS: usize = 50;
/// One table/matrix cell.
pub const MAX_TABLE_CELL_LENGTH: usize = 160;
/// Metric tiles per node.
pub const MAX_METRIC_ITEMS: usize = 4;
/// Sparkline history points.
pub const MAX_SPARKLINE_POINTS: usize = 32;
/// Compare options.
pub const MAX_COMPARE_OPTIONS: usize = 4;
/// Compare criteria.
pub const MAX_COMPARE_CRITERIA: usize = 8;
/// Action prompts per node.
pub const MAX_ACTION_PROMPTS: usize = 4;
/// Action button label.
pub const MAX_ACTION_LABEL_LENGTH: usize = 60;
/// Action / row-action prompt.
pub const MAX_PROMPT_LENGTH: usize = 600;
/// Timeline items.
pub const MAX_TIMELINE_ITEMS: usize = 8;
/// Timeline item label.
pub const MAX_TIMELINE_LABEL_LENGTH: usize = 80;
/// Timeline item meta.
pub const MAX_TIMELINE_META_LENGTH: usize = 40;
/// Timeline item detail.
pub const MAX_TIMELINE_DETAIL_LENGTH: usize = 240;
/// Issues returned to the model (it repairs in one round).
pub const MAX_ISSUES: usize = 12;
/// Persisted surface ids.
pub const MAX_SURFACE_ID_LENGTH: usize = 80;
/// Optional spec title / node titles / table captions.
pub const MAX_TITLE_LENGTH: usize = 160;
/// Table/compare/timeline captions.
pub const MAX_CAPTION_LENGTH: usize = 240;

/// Ids that would collide with JavaScript object internals.
pub const RESERVED_IDS: [&str; 6] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "valueOf",
    "hasOwnProperty",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiNodeType {
    Stack,
    Text,
    Metric,
    Chart,
    Table,
    Compare,
    Actions,
    Timeline,
    Generated,
}

impl UiNodeType {
    pub const ALL: [UiNodeType; 9] = [
        UiNodeType::Stack,
        UiNodeType::Text,
        UiNodeType::Metric,
        UiNodeType::Chart,
        UiNodeType::Table,
        UiNodeType::Compare,
        UiNodeType::Actions,
        UiNodeType::Timeline,
        UiNodeType::Generated,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            UiNodeType::Stack => "Stack",
            UiNodeType::Text => "Text",
            UiNodeType::Metric => "Metric",
            UiNodeType::Chart => "Chart",
            UiNodeType::Table => "Table",
            UiNodeType::Compare => "Compare",
            UiNodeType::Actions => "Actions",
            UiNodeType::Timeline => "Timeline",
            UiNodeType::Generated => "Generated",
        }
    }

    /// Exact, case-sensitive match (`UI_NODE_TYPES.includes(type)`).
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|node_type| node_type.as_str() == value)
    }

    /// Props each node type accepts; anything else is rejected.
    pub const fn allowed_props(self) -> &'static [&'static str] {
        match self {
            // Chart and Generated props are schema-validated instead.
            UiNodeType::Stack => &["children", "gap"],
            UiNodeType::Text => &["text", "tone"],
            UiNodeType::Metric => &["items"],
            UiNodeType::Chart => &[],
            UiNodeType::Table => &[
                "title",
                "caption",
                "columns",
                "rows",
                "align",
                "searchable",
                "rowAction",
            ],
            UiNodeType::Compare => &["title", "caption", "options", "criteria"],
            UiNodeType::Actions => &["title", "prompts"],
            UiNodeType::Timeline => &["title", "caption", "variant", "items"],
            UiNodeType::Generated => &[],
        }
    }
}

/// One node of a surface. Props stay loosely typed (`serde_json::Value`)
/// because the schema is validated per node type; typed accessors are provided
/// by the renderer layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    #[serde(rename = "type")]
    pub node_type: UiNodeType,
    #[serde(default)]
    pub props: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiSpec {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub root: String,
    pub elements: BTreeMap<String, UiNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiSurfaceStatus {
    Draft,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSurface {
    pub id: String,
    pub revision: u32,
    pub status: UiSurfaceStatus,
    pub spec: UiSpec,
    pub created_at: i64,
}

/// What the chat stream carries: `{ id, kind: "surface", surface }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPart {
    pub id: String,
    pub kind: String,
    pub surface: UiSurface,
}

impl UiPart {
    pub const KIND: &'static str = "surface";

    pub fn new(id: impl Into<String>, surface: UiSurface) -> Self {
        Self {
            id: id.into(),
            kind: Self::KIND.to_string(),
            surface,
        }
    }
}

/// Semantic chart payload the model emits (`shared/ui/chart.ts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartData {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: ChartKind,
    pub categories: Vec<String>,
    pub series: Vec<ChartSeries>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default)]
    pub stacked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_format: Option<ChartValueFormat>,
    #[serde(default)]
    pub zoom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartKind {
    Line,
    Area,
    Bar,
    Pie,
    Donut,
}

impl ChartKind {
    pub const ALL: [ChartKind; 5] = [
        ChartKind::Line,
        ChartKind::Area,
        ChartKind::Bar,
        ChartKind::Pie,
        ChartKind::Donut,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ChartKind::Line => "line",
            ChartKind::Area => "area",
            ChartKind::Bar => "bar",
            ChartKind::Pie => "pie",
            ChartKind::Donut => "donut",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// Pie and donut share every special rule.
    pub const fn is_pie_like(self) -> bool {
        matches!(self, ChartKind::Pie | ChartKind::Donut)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartValueFormat {
    Number,
    Percent,
    Compact,
}

impl ChartValueFormat {
    pub const ALL: [ChartValueFormat; 3] = [
        ChartValueFormat::Number,
        ChartValueFormat::Percent,
        ChartValueFormat::Compact,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ChartValueFormat::Number => "number",
            ChartValueFormat::Percent => "percent",
            ChartValueFormat::Compact => "compact",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|format| format.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartSeries {
    pub label: String,
    pub values: Vec<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#as: Option<ChartSeriesKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axis: Option<ChartAxis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartSeriesKind {
    Line,
    Bar,
    Area,
}

impl ChartSeriesKind {
    pub const ALL: [ChartSeriesKind; 3] = [
        ChartSeriesKind::Line,
        ChartSeriesKind::Bar,
        ChartSeriesKind::Area,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ChartSeriesKind::Line => "line",
            ChartSeriesKind::Bar => "bar",
            ChartSeriesKind::Area => "area",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartAxis {
    Left,
    Right,
}

impl ChartAxis {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "left" => Some(ChartAxis::Left),
            "right" => Some(ChartAxis::Right),
            _ => None,
        }
    }
}

// ── Chart limits and formatting ────────────────────────────────────────────

pub const MAX_CHART_TITLE_LENGTH: usize = 160;
pub const MAX_CHART_DESCRIPTION_LENGTH: usize = 400;
pub const MAX_CHART_CATEGORIES: usize = 48;
pub const MAX_CHART_CATEGORY_LENGTH: usize = 48;
pub const MIN_CHART_SERIES: usize = 1;
pub const MAX_CHART_SERIES: usize = 4;
pub const MAX_CHART_UNIT_LENGTH: usize = 24;
pub const MIN_CHART_HEIGHT: u32 = 160;
pub const DEFAULT_CHART_HEIGHT: u32 = 220;
pub const MAX_CHART_HEIGHT: u32 = 320;

/// Plot height in CSS pixels, clamped and rounded like `clampChartHeight`.
pub fn clamp_chart_height(height: Option<f64>) -> u32 {
    match height {
        Some(value) if value.is_finite() => value
            .round()
            .clamp(MIN_CHART_HEIGHT as f64, MAX_CHART_HEIGHT as f64)
            as u32,
        _ => DEFAULT_CHART_HEIGHT,
    }
}

fn trim_float(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// `formatChartValue`: locale-free, deterministic number formatting.
///
/// `percent` appends `%` (values are 0–100), `compact` uses K/M/B suffixes with
/// at most one fraction digit, `number` is the plain decimal.
pub fn format_chart_value(value: f64, format: ChartValueFormat) -> String {
    if !value.is_finite() {
        return String::new();
    }
    match format {
        ChartValueFormat::Percent => format!("{}%", trim_float(value)),
        ChartValueFormat::Compact => format_compact(value),
        ChartValueFormat::Number => {
            let rounded = (value * 1e15).round() / 1e15;
            if rounded == 0.0 {
                "0".to_string()
            } else {
                format!("{rounded}")
            }
        }
    }
}

fn format_compact(value: f64) -> String {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1e9 {
        (1e9, "B")
    } else if abs >= 1e6 {
        (1e6, "M")
    } else if abs >= 1e3 {
        (1e3, "K")
    } else {
        return format_chart_value(value, ChartValueFormat::Number);
    };
    let scaled = trim_float(value / divisor);
    format!("{scaled}{suffix}")
}

/// `formatChartValueWithUnit`.
pub fn format_chart_value_with_unit(
    value: f64,
    format: ChartValueFormat,
    unit: Option<&str>,
) -> String {
    let formatted = format_chart_value(value, format);
    match unit.map(str::trim).filter(|unit| !unit.is_empty()) {
        Some(unit) => format!("{formatted} {unit}"),
        None => formatted,
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

/// `text()`: a non-empty, length-bounded string.
fn require_text(value: Option<&Value>, path: &str, max: usize, issues: &mut Vec<String>) -> bool {
    let Some(raw) = value.and_then(Value::as_str) else {
        issues.push(format!("{path}: a non-empty string is required"));
        return false;
    };
    if raw.trim().is_empty() {
        issues.push(format!("{path}: a non-empty string is required"));
        return false;
    }
    if raw.chars().count() > max {
        issues.push(format!("{path}: at most {max} characters"));
        return false;
    }
    true
}

fn optional_text(value: Option<&Value>, path: &str, max: usize, issues: &mut Vec<String>) {
    let Some(value) = value else {
        return;
    };
    match value.as_str() {
        Some(text) => {
            if text.chars().count() > max {
                issues.push(format!("{path}: at most {max} characters"));
            }
        }
        None => issues.push(format!("{path}: expected a string")),
    }
}

fn one_of(value: Option<&Value>, allowed: &[&str], path: &str, issues: &mut Vec<String>) {
    if let Some(value) = value {
        match value.as_str() {
            Some(text) if allowed.contains(&text) => {}
            _ => issues.push(format!("{path}: must be one of {}", allowed.join(", "))),
        }
    }
}

fn unsupported_props(
    props: &Map<String, Value>,
    allowed: &[&str],
    path: &str,
    issues: &mut Vec<String>,
) {
    for key in props.keys() {
        if !allowed.contains(&key.as_str()) {
            issues.push(format!("{path}/{key}: unsupported property"));
        }
    }
}

/// `validateChartData`: issues are empty when the data is safe to draw.
pub fn validate_chart(value: &Value, path: &str) -> Vec<String> {
    let mut issues = Vec::new();
    let Some(obj) = value.as_object() else {
        return vec![format!("{path}: expected an object")];
    };

    match obj.get("title").and_then(Value::as_str) {
        Some(title)
            if !title.trim().is_empty() && title.chars().count() <= MAX_CHART_TITLE_LENGTH => {}
        _ => issues.push(format!(
            "{path}/title: 1-{MAX_CHART_TITLE_LENGTH} characters required"
        )),
    }

    optional_text(
        obj.get("description"),
        &format!("{path}/description"),
        MAX_CHART_DESCRIPTION_LENGTH,
        &mut issues,
    );

    let kind = obj.get("kind").and_then(Value::as_str);
    let safe_kind = match kind.and_then(ChartKind::parse) {
        Some(parsed) => parsed,
        None => {
            issues.push(format!(
                "{path}/kind: must be one of {}",
                ChartKind::ALL
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            ChartKind::Bar
        }
    };

    let categories = obj.get("categories").and_then(Value::as_array);
    let category_count = categories.map(Vec::len).unwrap_or(0);
    match categories {
        None => issues.push(format!("{path}/categories: at least one category required")),
        Some(categories) if categories.is_empty() => {
            issues.push(format!("{path}/categories: at least one category required"))
        }
        Some(categories) if categories.len() > MAX_CHART_CATEGORIES => issues.push(format!(
            "{path}/categories: at most {MAX_CHART_CATEGORIES} categories"
        )),
        Some(categories) => {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for (index, category) in categories.iter().enumerate() {
                let Some(text) = category.as_str() else {
                    issues.push(format!(
                        "{path}/categories/{index}: 1-{MAX_CHART_CATEGORY_LENGTH} characters required"
                    ));
                    continue;
                };
                if text.trim().is_empty() || text.chars().count() > MAX_CHART_CATEGORY_LENGTH {
                    issues.push(format!(
                        "{path}/categories/{index}: 1-{MAX_CHART_CATEGORY_LENGTH} characters required"
                    ));
                    continue;
                }
                if !seen.insert(text.to_string()) {
                    issues.push(format!(
                        "{path}/categories/{index}: duplicate category \"{text}\""
                    ));
                }
            }
        }
    }

    let series = obj.get("series").and_then(Value::as_array);
    match series {
        None => issues.push(format!("{path}/series: an array of series is required")),
        Some(series) if series.len() < MIN_CHART_SERIES || series.len() > MAX_CHART_SERIES => {
            issues.push(format!(
                "{path}/series: between {MIN_CHART_SERIES} and {MAX_CHART_SERIES} series required"
            ))
        }
        Some(series) => {
            let mut labels: BTreeSet<String> = BTreeSet::new();
            for (index, entry) in series.iter().enumerate() {
                let Some(entry) = entry.as_object() else {
                    issues.push(format!("{path}/series/{index}: expected an object"));
                    continue;
                };
                match entry.get("label").and_then(Value::as_str) {
                    Some(label)
                        if !label.trim().is_empty()
                            && label.chars().count() <= MAX_CHART_TITLE_LENGTH =>
                    {
                        if !labels.insert(label.to_string()) {
                            issues.push(format!(
                                "{path}/series/{index}/label: duplicate series label \"{label}\""
                            ));
                        }
                    }
                    _ => issues.push(format!(
                        "{path}/series/{index}/label: 1-{MAX_CHART_TITLE_LENGTH} characters required"
                    )),
                }

                let Some(values) = entry.get("values").and_then(Value::as_array) else {
                    issues.push(format!(
                        "{path}/series/{index}/values: an array is required"
                    ));
                    continue;
                };
                if values.len() != category_count {
                    issues.push(format!(
                        "{path}/series/{index}/values: {} values for {category_count} categories (they must align)",
                        values.len()
                    ));
                }
                for (point_index, point) in values.iter().enumerate() {
                    if point.is_null() {
                        continue;
                    }
                    if finite(Some(point)).is_none() {
                        issues.push(format!(
                            "{path}/series/{index}/values/{point_index}: use a finite number, or null for missing data"
                        ));
                    }
                }

                if let Some(form) = entry.get("as") {
                    match form.as_str().and_then(ChartSeriesKind::parse) {
                        Some(_) => {
                            if safe_kind.is_pie_like() {
                                issues.push(format!(
                                    "{path}/series/{index}/as: not supported for {} charts",
                                    safe_kind.as_str()
                                ));
                            }
                        }
                        None => issues.push(format!(
                            "{path}/series/{index}/as: must be one of {}",
                            ChartSeriesKind::ALL
                                .iter()
                                .map(|kind| kind.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )),
                    }
                }
                if let Some(axis) = entry.get("axis") {
                    match axis.as_str().and_then(ChartAxis::parse) {
                        Some(_) => {
                            if safe_kind.is_pie_like() {
                                issues.push(format!(
                                    "{path}/series/{index}/axis: not supported for {} charts",
                                    safe_kind.as_str()
                                ));
                            }
                        }
                        None => issues.push(format!(
                            "{path}/series/{index}/axis: must be one of left, right"
                        )),
                    }
                }
            }
        }
    }

    optional_text(
        obj.get("unit"),
        &format!("{path}/unit"),
        MAX_CHART_UNIT_LENGTH,
        &mut issues,
    );

    if let Some(stacked) = obj.get("stacked") {
        if !stacked.is_boolean() {
            issues.push(format!("{path}/stacked: expected a boolean"));
        }
    }
    if let Some(value_format) = obj.get("valueFormat") {
        match value_format.as_str().and_then(ChartValueFormat::parse) {
            Some(_) => {}
            None => issues.push(format!(
                "{path}/valueFormat: must be one of {}",
                ChartValueFormat::ALL
                    .iter()
                    .map(|format| format.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    if let Some(height) = obj.get("height") {
        if finite(Some(height)).is_none() {
            issues.push(format!("{path}/height: expected a number of pixels"));
        }
    }
    if let Some(zoom) = obj.get("zoom") {
        if !zoom.is_boolean() {
            issues.push(format!("{path}/zoom: expected a boolean"));
        }
    }
    if let Some(highlight) = obj.get("highlight") {
        let matches_category = highlight.as_str().is_some_and(|highlight| {
            categories.is_some_and(|categories| {
                categories
                    .iter()
                    .any(|category| category.as_str() == Some(highlight))
            })
        });
        if !matches_category {
            issues.push(format!(
                "{path}/highlight: must match one of the categories"
            ));
        }
    }

    if safe_kind.is_pie_like() {
        if let Some(series) = series {
            if series.len() != 1 {
                issues.push(format!(
                    "{path}/series: a {} chart needs exactly one series",
                    safe_kind.as_str()
                ));
            }
            if let Some(values) = series
                .first()
                .and_then(|entry| entry.get("values"))
                .and_then(Value::as_array)
            {
                if values.iter().any(Value::is_null) {
                    issues.push(format!(
                        "{path}/series/0/values: a {} chart cannot contain missing values",
                        safe_kind.as_str()
                    ));
                }
                if values
                    .iter()
                    .filter_map(|point| finite(Some(point)))
                    .any(|point| point < 0.0)
                {
                    issues.push(format!(
                        "{path}/series/0/values: a {} chart cannot contain negative values",
                        safe_kind.as_str()
                    ));
                }
                if !values.is_empty() && values.iter().all(|point| finite(Some(point)) == Some(0.0))
                {
                    issues.push(format!(
                        "{path}: a {} chart needs at least one non-zero value",
                        safe_kind.as_str()
                    ));
                }
            }
        }
        if obj.get("stacked").and_then(Value::as_bool) == Some(true) {
            issues.push(format!(
                "{path}/stacked: not supported for {} charts",
                safe_kind.as_str()
            ));
        }
        if obj.get("zoom").and_then(Value::as_bool) == Some(true) {
            issues.push(format!(
                "{path}/zoom: not supported for {} charts",
                safe_kind.as_str()
            ));
        }
    }

    issues
}

// ── Chart description (text fallback) ──────────────────────────────────────

/// `describeChart`: compact plain text for accessibility, chat search and the
/// model's memory of an earlier visual.
pub fn describe_chart(chart: &ChartData, max_points: Option<usize>) -> String {
    let max_points = max_points.unwrap_or(24);
    let format = chart.value_format.unwrap_or(ChartValueFormat::Number);
    let unit = chart
        .unit
        .as_deref()
        .map(|unit| format!(" {unit}"))
        .unwrap_or_default();
    let kind_label = chart.kind.as_str();
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!(
        "Chart \"{}\" ({kind_label}{})",
        chart.title,
        chart
            .unit
            .as_deref()
            .map(|unit| format!(", {unit}"))
            .unwrap_or_default()
    ));

    if chart.kind.is_pie_like() {
        if let Some(series) = chart.series.first() {
            let pairs: Vec<String> = chart
                .categories
                .iter()
                .take(max_points)
                .enumerate()
                .map(
                    |(index, category)| match series.values.get(index).copied().flatten() {
                        Some(value) => {
                            format!("{category} {}{unit}", format_chart_value(value, format))
                        }
                        None => format!("{category} no data"),
                    },
                )
                .collect();
            parts.push(pairs.join(", "));
        }
        return parts.join(". ");
    }

    parts.push(format!(
        "categories: {}",
        chart
            .categories
            .iter()
            .take(max_points)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    ));

    for series in &chart.series {
        let points: Vec<String> = series
            .values
            .iter()
            .take(max_points)
            .enumerate()
            .map(|(index, value)| {
                let category = chart
                    .categories
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", index + 1));
                match value {
                    Some(value) => {
                        format!("{category} {}{unit}", format_chart_value(*value, format))
                    }
                    None => format!("{category} no data"),
                }
            })
            .collect();
        parts.push(format!("{}: {}", series.label, points.join(", ")));
    }

    parts.join(". ")
}

// ── Chart plot (neutral render structure) ──────────────────────────────────

/// Palette used when a CSS-token palette is unavailable.
pub const CHART_FALLBACK_PALETTE: [&str; 6] = [
    "#8FA3B8", "#B39A82", "#8FAF9A", "#A99BBB", "#B7A87F", "#93AFB5",
];

/// Theme inputs of a plot; mirrors `ChartTheme`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartTheme {
    pub palette: Vec<String>,
    pub text: String,
    pub muted: String,
    pub grid: String,
    pub border: String,
    pub surface: String,
    pub font_family: String,
    pub font_size: f64,
    pub radius: f64,
    pub dark: bool,
}

impl Default for ChartTheme {
    fn default() -> Self {
        Self {
            palette: CHART_FALLBACK_PALETTE
                .iter()
                .map(|color| (*color).to_string())
                .collect(),
            text: "#F1F1EF".to_string(),
            muted: "#9A9A98".to_string(),
            grid: "rgba(255,255,255,0.08)".to_string(),
            border: "rgba(255,255,255,0.08)".to_string(),
            surface: "#1B1C1F".to_string(),
            font_family: "system-ui, sans-serif".to_string(),
            font_size: 10.0,
            radius: 6.0,
            dark: true,
        }
    }
}

/// One plotted series, after `formOf` / axis resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartPlotSeries {
    pub label: String,
    pub form: ChartSeriesKind,
    pub axis: ChartAxis,
    pub values: Vec<Option<f64>>,
    pub color: String,
    pub stacked: bool,
    pub smooth: f64,
    pub bar_max_width: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_opacity: Option<f64>,
    pub border_radius: Vec<f64>,
}

/// One value axis (left, plus right when a series asks for it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartAxisSpec {
    pub position: ChartAxis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub split_number: u32,
    pub show_split_line: bool,
}

/// Pie/donut slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartSlice {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    pub color: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartTooltipTrigger {
    Axis,
    Item,
}

/// Everything the renderer needs about the tooltip, without a callback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartTooltip {
    pub trigger: ChartTooltipTrigger,
    pub background: String,
    pub border: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub font_size: f64,
    pub radius: f64,
    pub shadow_alpha: f64,
    pub confine: bool,
    pub unit: Option<String>,
    pub value_format: ChartValueFormat,
}

/// Semantic data → neutral plot description.
///
/// Deliberately small: the widget supports the shapes an answer actually needs,
/// not a charting library's feature surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartPlot {
    pub kind: ChartKind,
    pub colors: Vec<String>,
    pub categories: Vec<String>,
    pub series: Vec<ChartPlotSeries>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slices: Vec<ChartSlice>,
    pub unit: Option<String>,
    pub value_format: ChartValueFormat,
    pub legend: bool,
    pub zoom: bool,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_index: Option<usize>,
    pub axes: Vec<ChartAxisSpec>,
    pub tooltip: ChartTooltip,
}

fn with_alpha(color: &str, alpha: f64) -> String {
    if let Some(hex) = color.strip_prefix('#') {
        let expanded = match hex.len() {
            3 => hex.chars().flat_map(|ch| [ch, ch]).collect::<String>(),
            6 => hex.to_string(),
            _ => return color.to_string(),
        };
        if let Ok(value) = u32::from_str_radix(&expanded, 16) {
            let r = (value >> 16) & 255;
            let g = (value >> 8) & 255;
            let b = value & 255;
            return format!("rgba({r}, {g}, {b}, {alpha})");
        }
    }
    color.to_string()
}

fn palette_for(theme: &ChartTheme, count: usize) -> Vec<String> {
    let palette: Vec<String> = if theme.palette.is_empty() {
        CHART_FALLBACK_PALETTE
            .iter()
            .map(|color| (*color).to_string())
            .collect()
    } else {
        theme.palette.clone()
    };
    (0..count)
        .map(|index| palette[index % palette.len()].clone())
        .collect()
}

/// `formOf`: an explicit `as` wins, then the chart kind decides.
pub fn series_form(chart_kind: ChartKind, series: &ChartSeries) -> ChartSeriesKind {
    if let Some(form) = series.r#as {
        return form;
    }
    match chart_kind {
        ChartKind::Bar => ChartSeriesKind::Bar,
        ChartKind::Area => ChartSeriesKind::Area,
        _ => ChartSeriesKind::Line,
    }
}

/// Builds the neutral plot description consumed by the UI layer.
pub fn build_chart_option(chart: &ChartData, theme: &ChartTheme) -> ChartPlot {
    let format = chart.value_format.unwrap_or(ChartValueFormat::Number);
    let colors = palette_for(theme, chart.series.len().max(1));
    let primary = theme
        .palette
        .first()
        .cloned()
        .unwrap_or_else(|| CHART_FALLBACK_PALETTE[0].to_string());
    let show_legend = chart.series.len() > 1 && !chart.kind.is_pie_like();
    let show_zoom = chart.zoom
        && matches!(
            chart.kind,
            ChartKind::Line | ChartKind::Area | ChartKind::Bar
        );
    let highlight_index = chart.highlight.as_ref().and_then(|highlight| {
        chart
            .categories
            .iter()
            .position(|category| category == highlight)
    });
    let use_right_axis = chart
        .series
        .iter()
        .any(|series| series.axis == Some(ChartAxis::Right));

    let tooltip = ChartTooltip {
        trigger: if chart.kind.is_pie_like() {
            ChartTooltipTrigger::Item
        } else {
            ChartTooltipTrigger::Axis
        },
        background: theme.surface.clone(),
        border: theme.border.clone(),
        text: Some(theme.text.clone()),
        font_size: theme.font_size,
        radius: theme.radius,
        shadow_alpha: if theme.dark { 0.4 } else { 0.12 },
        confine: true,
        unit: chart.unit.clone(),
        value_format: format,
    };

    let mut axes = vec![ChartAxisSpec {
        position: ChartAxis::Left,
        name: chart.unit.clone(),
        split_number: 4,
        show_split_line: true,
    }];
    if use_right_axis {
        axes.push(ChartAxisSpec {
            position: ChartAxis::Right,
            name: None,
            split_number: 4,
            // Its gridlines would double up with the left axis.
            show_split_line: false,
        });
    }

    if chart.kind.is_pie_like() {
        let series = chart.series.first();
        let slices = chart
            .categories
            .iter()
            .enumerate()
            .map(|(index, category)| ChartSlice {
                label: category.clone(),
                value: series.and_then(|series| series.values.get(index).copied().flatten()),
                color: colors[index % colors.len()].clone(),
            })
            .collect();
        return ChartPlot {
            kind: chart.kind,
            colors,
            categories: chart.categories.clone(),
            series: chart
                .series
                .iter()
                .map(|series| ChartPlotSeries {
                    label: series.label.clone(),
                    form: ChartSeriesKind::Bar,
                    axis: ChartAxis::Left,
                    values: series.values.clone(),
                    color: primary.clone(),
                    stacked: false,
                    smooth: 0.0,
                    bar_max_width: 26,
                    area_opacity: None,
                    border_radius: vec![theme.radius],
                })
                .collect(),
            slices,
            unit: chart.unit.clone(),
            value_format: format,
            legend: show_legend,
            zoom: false,
            height: clamp_chart_height(chart.height.map(f64::from)),
            highlight_index,
            axes,
            tooltip,
        };
    }

    let series = chart
        .series
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let color = colors[index % colors.len()].clone();
            let form = series_form(chart.kind, entry);
            let stacked =
                chart.stacked && matches!(form, ChartSeriesKind::Bar | ChartSeriesKind::Area);
            ChartPlotSeries {
                label: entry.label.clone(),
                form,
                axis: entry.axis.unwrap_or(ChartAxis::Left),
                values: entry.values.clone(),
                color,
                stacked,
                smooth: if form == ChartSeriesKind::Bar {
                    0.0
                } else {
                    0.22
                },
                bar_max_width: 26,
                area_opacity: if form == ChartSeriesKind::Area {
                    Some(0.16)
                } else {
                    None
                },
                border_radius: if form == ChartSeriesKind::Bar {
                    vec![theme.radius, theme.radius, 0.0, 0.0]
                } else {
                    Vec::new()
                },
            }
        })
        .collect();

    ChartPlot {
        kind: chart.kind,
        colors,
        categories: chart.categories.clone(),
        series,
        slices: Vec::new(),
        unit: chart.unit.clone(),
        value_format: format,
        legend: show_legend,
        zoom: show_zoom,
        height: clamp_chart_height(chart.height.map(f64::from)),
        highlight_index,
        axes,
        tooltip,
    }
}

/// Highlight wash colour, exposed so the renderer does not re-derive it.
pub fn chart_highlight_color(theme: &ChartTheme) -> String {
    let primary = theme
        .palette
        .first()
        .cloned()
        .unwrap_or_else(|| CHART_FALLBACK_PALETTE[0].to_string());
    with_alpha(&primary, 0.1)
}

// ── Sparkline geometry ─────────────────────────────────────────────────────

pub const SPARKLINE_WIDTH: f64 = 100.0;
pub const SPARKLINE_HEIGHT: f64 = 24.0;
pub const SPARKLINE_PADDING: f64 = 2.0;
/// SVG viewBox attribute value (`0 0 100 24`).
pub const SPARKLINE_VIEWBOX: &str = "0 0 100 24";

/// A plotted point of a sparkline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SparklinePoint {
    pub x: f64,
    pub y: f64,
}

/// One `M…L…` segment per run of consecutive numbers, plus the area under the
/// first segment and the last point (for the end dot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SparklinePath {
    pub line: String,
    pub area: String,
    pub last: Option<SparklinePoint>,
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn format_point(value: f64) -> String {
    format!("{}", round2(value))
}

/// Normalizes a sparkline: at most [`MAX_SPARKLINE_POINTS`] points, at least
/// two, at least one number. Non-finite values become gaps.
pub fn normalize_sparkline(values: &[Option<f64>]) -> Option<Vec<Option<f64>>> {
    let points: Vec<Option<f64>> = values
        .iter()
        .take(MAX_SPARKLINE_POINTS)
        .map(|value| value.filter(|value| value.is_finite()))
        .collect();
    if points.len() < 2 || !points.iter().any(Option::is_some) {
        return None;
    }
    Some(points)
}

/// `buildSparklinePath`: a null is a real gap (never zero), and a series with no
/// variance draws a flat line through the middle.
pub fn build_sparkline_path(values: &[Option<f64>]) -> SparklinePath {
    let numbers: Vec<f64> = values.iter().filter_map(|value| *value).collect();
    if numbers.is_empty() {
        return SparklinePath {
            line: String::new(),
            area: String::new(),
            last: None,
        };
    }
    let min = numbers.iter().copied().fold(f64::INFINITY, f64::min);
    let max = numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = max - min;
    let usable_height = SPARKLINE_HEIGHT - SPARKLINE_PADDING * 2.0;
    let step = if values.len() > 1 {
        SPARKLINE_WIDTH / (values.len() as f64 - 1.0)
    } else {
        SPARKLINE_WIDTH
    };

    let point_at = |value: f64, index: usize| SparklinePoint {
        x: round2(index as f64 * step),
        y: round2(if span == 0.0 {
            SPARKLINE_PADDING + usable_height / 2.0
        } else {
            SPARKLINE_PADDING + ((max - value) / span) * usable_height
        }),
    };

    let mut segments: Vec<Vec<SparklinePoint>> = Vec::new();
    let mut current: Vec<SparklinePoint> = Vec::new();
    for (index, value) in values.iter().enumerate() {
        match value {
            Some(value) => current.push(point_at(*value, index)),
            None => {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }

    let line = segments
        .iter()
        .map(|segment| {
            segment
                .iter()
                .enumerate()
                .map(|(index, point)| {
                    format!(
                        "{}{} {}",
                        if index == 0 { "M" } else { "L" },
                        format_point(point.x),
                        format_point(point.y)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" ");

    let area = match segments.first() {
        Some(first) if first.len() > 1 => {
            let path = first
                .iter()
                .enumerate()
                .map(|(index, point)| {
                    format!(
                        "{}{} {}",
                        if index == 0 { "M" } else { "L" },
                        format_point(point.x),
                        format_point(point.y)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let last = first.last().map(|point| point.x).unwrap_or(0.0);
            let first_x = first.first().map(|point| point.x).unwrap_or(0.0);
            format!(
                "{path} L{} {} L{} {} Z",
                format_point(last),
                format_point(SPARKLINE_HEIGHT),
                format_point(first_x),
                format_point(SPARKLINE_HEIGHT)
            )
        }
        _ => String::new(),
    };

    let last = segments.last().and_then(|segment| segment.last().copied());

    SparklinePath { line, area, last }
}

// ── Row actions ────────────────────────────────────────────────────────────

/// Replaces every `{row.N}` placeholder, leaving malformed or out-of-range
/// ones untouched.
fn replace_row_cells(template: &str, row: &[String]) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut index = 0;
    while index < bytes.len() {
        if template[index..].starts_with("{row.") {
            let digits_start = index + 5;
            let mut cursor = digits_start;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > digits_start && bytes.get(cursor) == Some(&b'}') {
                let placeholder = &template[index..=cursor];
                let replacement = template[digits_start..cursor]
                    .parse::<usize>()
                    .ok()
                    .and_then(|cell| row.get(cell))
                    .map(String::as_str)
                    .unwrap_or(placeholder);
                out.push_str(replacement);
                index = cursor + 1;
                continue;
            }
        }
        match template[index..].chars().next() {
            Some(ch) => {
                out.push(ch);
                index += ch.len_utf8();
            }
            None => break,
        }
    }
    out
}

/// `rowActionPrompt`: `{index}` is the 1-based visible row number, `{row}` is
/// the first cell, `{row.N}` is cell N. Unknown placeholders and missing cells
/// are left untouched so a typo degrades to readable text.
pub fn row_action_prompt(template: &str, row: &[String], index: usize) -> String {
    let with_index = template.replace("{index}", &index.to_string());
    replace_row_cells(&with_index, row)
        .replace("{row}", row.first().map(String::as_str).unwrap_or(""))
}

// ── Generated surfaces ─────────────────────────────────────────────────────

pub const GENERATED_BRIDGE_VERSION: &str = "covenant-generated-v1";
pub const MAX_GENERATED_TITLE_LENGTH: usize = 160;
pub const MAX_GENERATED_HTML_LENGTH: usize = 24_576;
pub const MAX_GENERATED_CSS_LENGTH: usize = 12_288;
pub const MAX_GENERATED_JAVASCRIPT_LENGTH: usize = 32_768;
pub const MAX_GENERATED_FALLBACK_LENGTH: usize = 8_192;
pub const MAX_GENERATED_STATE_CHARACTERS: usize = 16_384;
pub const MAX_GENERATED_FIELDS: usize = 6;
pub const MIN_GENERATED_HEIGHT: u32 = 160;
pub const DEFAULT_GENERATED_HEIGHT: u32 = 320;
pub const MAX_GENERATED_HEIGHT: u32 = 480;
/// Reserved generated-field names.
pub const RESERVED_FIELD_NAMES: [&str; 5] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "valueOf",
];

/// `clampGeneratedHeight`.
pub fn clamp_generated_height(height: Option<f64>) -> u32 {
    match height {
        Some(value) if value.is_finite() => value
            .round()
            .clamp(MIN_GENERATED_HEIGHT as f64, MAX_GENERATED_HEIGHT as f64)
            as u32,
        _ => DEFAULT_GENERATED_HEIGHT,
    }
}

/// `^[a-zA-Z][a-zA-Z0-9_]{0,40}$`, without pulling a regex engine in.
fn is_generated_field_name(name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    if chars.is_empty() || chars.len() > 41 {
        return false;
    }
    if !chars[0].is_ascii_alphabetic() {
        return false;
    }
    chars[1..]
        .iter()
        .all(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
}

/// `validateGeneratedSource` — structural validation of the sandboxed surface.
pub fn validate_generated_source(value: &Value, path: &str) -> Vec<String> {
    let mut issues = Vec::new();
    let Some(obj) = value.as_object() else {
        return vec![format!("{path}: expected an object")];
    };

    match obj.get("title").and_then(Value::as_str) {
        Some(title)
            if !title.trim().is_empty() && title.chars().count() <= MAX_GENERATED_TITLE_LENGTH => {}
        _ => issues.push(format!(
            "{path}/title: 1-{MAX_GENERATED_TITLE_LENGTH} characters required"
        )),
    }

    match obj.get("html").and_then(Value::as_str) {
        Some(html) if html.trim().is_empty() => issues.push(format!("{path}/html: required")),
        Some(html) if html.chars().count() > MAX_GENERATED_HTML_LENGTH => issues.push(format!(
            "{path}/html: at most {MAX_GENERATED_HTML_LENGTH} characters"
        )),
        Some(_) => {}
        None => issues.push(format!("{path}/html: required")),
    }

    if let Some(css) = obj.get("css") {
        match css.as_str() {
            Some(css) if css.chars().count() > MAX_GENERATED_CSS_LENGTH => issues.push(format!(
                "{path}/css: at most {MAX_GENERATED_CSS_LENGTH} characters"
            )),
            Some(_) => {}
            None => issues.push(format!("{path}/css: expected a string")),
        }
    }

    if let Some(javascript) = obj.get("javascript") {
        match javascript.as_str() {
            Some(script) if script.chars().count() > MAX_GENERATED_JAVASCRIPT_LENGTH => issues
                .push(format!(
                    "{path}/javascript: at most {MAX_GENERATED_JAVASCRIPT_LENGTH} characters"
                )),
            Some(_) => {}
            None => issues.push(format!("{path}/javascript: expected a string")),
        }
    }

    match obj.get("fallback").and_then(Value::as_str) {
        Some(fallback)
            if !fallback.trim().is_empty()
                && fallback.chars().count() <= MAX_GENERATED_FALLBACK_LENGTH => {}
        _ => issues.push(format!(
            "{path}/fallback: a readable 1-{MAX_GENERATED_FALLBACK_LENGTH} character text summary is required"
        )),
    }

    if let Some(height) = obj.get("height") {
        if finite(Some(height)).is_none() {
            issues.push(format!("{path}/height: expected a number of pixels"));
        }
    }

    if let Some(fields) = obj.get("fields") {
        let Some(fields) = fields.as_array() else {
            issues.push(format!("{path}/fields: expected an array"));
            return issues;
        };
        if fields.len() > MAX_GENERATED_FIELDS {
            issues.push(format!(
                "{path}/fields: at most {MAX_GENERATED_FIELDS} fields"
            ));
        } else {
            let mut names: BTreeSet<String> = BTreeSet::new();
            for (index, field) in fields.iter().enumerate() {
                let Some(field) = field.as_object() else {
                    issues.push(format!("{path}/fields/{index}: expected an object"));
                    continue;
                };
                let name = field.get("name").and_then(Value::as_str).unwrap_or("");
                if name.trim().is_empty() {
                    issues.push(format!("{path}/fields/{index}/name: required"));
                } else if !is_generated_field_name(name) {
                    issues.push(format!(
                        "{path}/fields/{index}/name: use letters, digits and underscores"
                    ));
                } else if RESERVED_FIELD_NAMES.contains(&name) {
                    issues.push(format!(
                        "{path}/fields/{index}/name: \"{name}\" is reserved"
                    ));
                } else if !names.insert(name.to_string()) {
                    issues.push(format!(
                        "{path}/fields/{index}/name: duplicate field \"{name}\""
                    ));
                }

                match field.get("label").and_then(Value::as_str) {
                    Some(label) if !label.trim().is_empty() => {}
                    _ => issues.push(format!("{path}/fields/{index}/label: required")),
                }

                let field_type = field.get("type").and_then(Value::as_str);
                let Some(field_type) = field_type else {
                    issues.push(format!(
                        "{path}/fields/{index}/type: must be one of text, number, select, boolean"
                    ));
                    continue;
                };
                if !["text", "number", "select", "boolean"].contains(&field_type) {
                    issues.push(format!(
                        "{path}/fields/{index}/type: must be one of text, number, select, boolean"
                    ));
                    continue;
                }

                if field_type == "select" {
                    match field.get("options").and_then(Value::as_array) {
                        None => issues.push(format!(
                            "{path}/fields/{index}/options: a select needs at least one option"
                        )),
                        Some(options) if options.is_empty() => issues.push(format!(
                            "{path}/fields/{index}/options: a select needs at least one option"
                        )),
                        Some(options) => {
                            if options.iter().any(|option| {
                                option.as_str().map(str::trim).unwrap_or("").is_empty()
                            }) {
                                issues.push(format!(
                                    "{path}/fields/{index}/options: options must be non-empty strings"
                                ));
                            } else {
                                let unique: BTreeSet<&str> =
                                    options.iter().filter_map(Value::as_str).collect();
                                if unique.len() != options.len() {
                                    issues.push(format!(
                                        "{path}/fields/{index}/options: duplicate option"
                                    ));
                                }
                            }
                        }
                    }
                }

                if field_type == "number" {
                    for key in ["min", "max"] {
                        if let Some(value) = field.get(key) {
                            if finite(Some(value)).is_none() {
                                issues.push(format!(
                                    "{path}/fields/{index}/{key}: expected a number"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    issues
}

/// `isGeneratedState`: bounded JSON only.
pub fn is_generated_state(value: &Value) -> bool {
    if !value.is_object() {
        return false;
    }
    match serde_json::to_string(value) {
        Ok(serialized) => serialized.chars().count() <= MAX_GENERATED_STATE_CHARACTERS,
        Err(_) => false,
    }
}

// ── Spec validation ────────────────────────────────────────────────────────

fn validate_stack_props(
    props: &Map<String, Value>,
    path: &str,
    issues: &mut Vec<String>,
) -> Vec<String> {
    let children = props.get("children").and_then(Value::as_array);
    let Some(children) = children else {
        issues.push(format!(
            "{path}/children: at least one child node id is required"
        ));
        return Vec::new();
    };
    if children.is_empty() {
        issues.push(format!(
            "{path}/children: at least one child node id is required"
        ));
        return Vec::new();
    }
    if children.len() > MAX_ELEMENTS {
        issues.push(format!("{path}/children: at most {MAX_ELEMENTS} children"));
    }
    let mut ids = Vec::new();
    for (index, child) in children.iter().enumerate() {
        match child.as_str().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => ids.push(id.to_string()),
            None => issues.push(format!("{path}/children/{index}: expected a node id")),
        }
    }
    one_of(
        props.get("gap"),
        &["sm", "md", "lg"],
        &format!("{path}/gap"),
        issues,
    );
    ids
}

fn validate_text_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    require_text(
        props.get("text"),
        &format!("{path}/text"),
        MAX_TEXT_LENGTH,
        issues,
    );
    one_of(
        props.get("tone"),
        &["body", "caption", "heading"],
        &format!("{path}/tone"),
        issues,
    );
}

fn validate_metric_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    let Some(items) = props.get("items").and_then(Value::as_array) else {
        issues.push(format!("{path}/items: at least one metric is required"));
        return;
    };
    if items.is_empty() {
        issues.push(format!("{path}/items: at least one metric is required"));
        return;
    }
    if items.len() > MAX_METRIC_ITEMS {
        issues.push(format!("{path}/items: at most {MAX_METRIC_ITEMS} metrics"));
    }
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}/items/{index}");
        let Some(item) = item.as_object() else {
            issues.push(format!("{item_path}: expected an object"));
            continue;
        };
        require_text(item.get("label"), &format!("{item_path}/label"), 60, issues);
        if finite(item.get("value")).is_none() {
            issues.push(format!("{item_path}/value: a finite number is required"));
        }
        optional_text(item.get("unit"), &format!("{item_path}/unit"), 24, issues);
        optional_text(item.get("hint"), &format!("{item_path}/hint"), 120, issues);
        one_of(
            item.get("format"),
            &["number", "percent", "compact"],
            &format!("{item_path}/format"),
            issues,
        );
        if let Some(delta) = item.get("delta") {
            let Some(delta) = delta.as_object() else {
                issues.push(format!("{item_path}/delta: expected an object"));
                continue;
            };
            if finite(delta.get("value")).is_none() {
                issues.push(format!(
                    "{item_path}/delta/value: a finite number is required"
                ));
            }
            optional_text(
                delta.get("suffix"),
                &format!("{item_path}/delta/suffix"),
                16,
                issues,
            );
            one_of(
                delta.get("sentiment"),
                &["positive", "negative", "neutral"],
                &format!("{item_path}/delta/sentiment"),
                issues,
            );
        }
        if let Some(sparkline) = item.get("sparkline") {
            let Some(sparkline) = sparkline.as_array() else {
                issues.push(format!(
                    "{item_path}/sparkline: at least two points are required"
                ));
                continue;
            };
            if sparkline.len() < 2 {
                issues.push(format!(
                    "{item_path}/sparkline: at least two points are required"
                ));
                continue;
            }
            if sparkline.len() > MAX_SPARKLINE_POINTS {
                issues.push(format!(
                    "{item_path}/sparkline: at most {MAX_SPARKLINE_POINTS} points"
                ));
            }
            for (point_index, point) in sparkline.iter().enumerate() {
                if point.is_null() {
                    continue;
                }
                if finite(Some(point)).is_none() {
                    issues.push(format!(
                        "{item_path}/sparkline/{point_index}: use a finite number, or null for a gap"
                    ));
                }
            }
            if !sparkline.iter().any(|point| finite(Some(point)).is_some()) {
                issues.push(format!("{item_path}/sparkline: needs at least one number"));
            }
        }
    }
}

fn validate_table_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    optional_text(
        props.get("title"),
        &format!("{path}/title"),
        MAX_TITLE_LENGTH,
        issues,
    );
    optional_text(
        props.get("caption"),
        &format!("{path}/caption"),
        MAX_CAPTION_LENGTH,
        issues,
    );
    if let Some(searchable) = props.get("searchable") {
        if !searchable.is_boolean() {
            issues.push(format!("{path}/searchable: expected a boolean"));
        }
    }

    let Some(columns) = props.get("columns").and_then(Value::as_array) else {
        issues.push(format!("{path}/columns: at least one column is required"));
        return;
    };
    if columns.is_empty() {
        issues.push(format!("{path}/columns: at least one column is required"));
        return;
    }
    if columns.len() > MAX_TABLE_COLUMNS {
        issues.push(format!(
            "{path}/columns: at most {MAX_TABLE_COLUMNS} columns"
        ));
    }
    for (index, column) in columns.iter().enumerate() {
        require_text(Some(column), &format!("{path}/columns/{index}"), 48, issues);
    }

    let Some(rows) = props.get("rows").and_then(Value::as_array) else {
        issues.push(format!("{path}/rows: an array is required"));
        return;
    };
    if rows.len() > MAX_TABLE_ROWS {
        issues.push(format!("{path}/rows: at most {MAX_TABLE_ROWS} rows"));
    }
    for (row_index, row) in rows.iter().enumerate() {
        let Some(row) = row.as_array() else {
            issues.push(format!(
                "{path}/rows/{row_index}: expected an array of cells"
            ));
            continue;
        };
        if row.len() != columns.len() {
            issues.push(format!(
                "{path}/rows/{row_index}: {} cells for {} columns (they must align)",
                row.len(),
                columns.len()
            ));
        }
        for (cell_index, cell) in row.iter().enumerate() {
            let Some(cell) = cell.as_str() else {
                issues.push(format!(
                    "{path}/rows/{row_index}/{cell_index}: expected a string"
                ));
                continue;
            };
            if cell.chars().count() > MAX_TABLE_CELL_LENGTH {
                issues.push(format!(
                    "{path}/rows/{row_index}/{cell_index}: at most {MAX_TABLE_CELL_LENGTH} characters"
                ));
            }
        }
    }

    if let Some(align) = props.get("align") {
        match align.as_array() {
            Some(align) if align.len() == columns.len() => {
                for (index, entry) in align.iter().enumerate() {
                    one_of(
                        Some(entry),
                        &["left", "right"],
                        &format!("{path}/align/{index}"),
                        issues,
                    );
                }
            }
            _ => issues.push(format!("{path}/align: one entry per column is required")),
        }
    }

    if let Some(row_action) = props.get("rowAction") {
        let Some(row_action) = row_action.as_object() else {
            issues.push(format!(
                "{path}/rowAction: expected an object with label and prompt"
            ));
            return;
        };
        require_text(
            row_action.get("label"),
            &format!("{path}/rowAction/label"),
            MAX_ACTION_LABEL_LENGTH,
            issues,
        );
        require_text(
            row_action.get("prompt"),
            &format!("{path}/rowAction/prompt"),
            MAX_PROMPT_LENGTH,
            issues,
        );
    }
}

fn validate_timeline_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    optional_text(
        props.get("title"),
        &format!("{path}/title"),
        MAX_TITLE_LENGTH,
        issues,
    );
    optional_text(
        props.get("caption"),
        &format!("{path}/caption"),
        MAX_CAPTION_LENGTH,
        issues,
    );
    one_of(
        props.get("variant"),
        &["timeline", "steps"],
        &format!("{path}/variant"),
        issues,
    );

    let Some(items) = props.get("items").and_then(Value::as_array) else {
        issues.push(format!("{path}/items: at least one step is required"));
        return;
    };
    if items.is_empty() {
        issues.push(format!("{path}/items: at least one step is required"));
        return;
    }
    if items.len() > MAX_TIMELINE_ITEMS {
        issues.push(format!("{path}/items: at most {MAX_TIMELINE_ITEMS} steps"));
    }
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}/items/{index}");
        let Some(item) = item.as_object() else {
            issues.push(format!("{item_path}: expected an object"));
            continue;
        };
        require_text(
            item.get("label"),
            &format!("{item_path}/label"),
            MAX_TIMELINE_LABEL_LENGTH,
            issues,
        );
        optional_text(
            item.get("meta"),
            &format!("{item_path}/meta"),
            MAX_TIMELINE_META_LENGTH,
            issues,
        );
        optional_text(
            item.get("detail"),
            &format!("{item_path}/detail"),
            MAX_TIMELINE_DETAIL_LENGTH,
            issues,
        );
        one_of(
            item.get("state"),
            &["done", "current", "todo"],
            &format!("{item_path}/state"),
            issues,
        );
    }
}

fn validate_compare_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    optional_text(
        props.get("title"),
        &format!("{path}/title"),
        MAX_TITLE_LENGTH,
        issues,
    );
    optional_text(
        props.get("caption"),
        &format!("{path}/caption"),
        MAX_CAPTION_LENGTH,
        issues,
    );

    let Some(options) = props.get("options").and_then(Value::as_array) else {
        issues.push(format!("{path}/options: at least one option is required"));
        return;
    };
    if options.is_empty() {
        issues.push(format!("{path}/options: at least one option is required"));
        return;
    }
    if options.len() > MAX_COMPARE_OPTIONS {
        issues.push(format!(
            "{path}/options: at most {MAX_COMPARE_OPTIONS} options"
        ));
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (index, option) in options.iter().enumerate() {
        if !require_text(Some(option), &format!("{path}/options/{index}"), 48, issues) {
            continue;
        }
        let text = option.as_str().unwrap_or("");
        if !seen.insert(text.to_string()) {
            issues.push(format!(
                "{path}/options/{index}: duplicate option \"{text}\""
            ));
        }
    }

    let Some(criteria) = props.get("criteria").and_then(Value::as_array) else {
        issues.push(format!(
            "{path}/criteria: at least one criterion is required"
        ));
        return;
    };
    if criteria.is_empty() {
        issues.push(format!(
            "{path}/criteria: at least one criterion is required"
        ));
        return;
    }
    if criteria.len() > MAX_COMPARE_CRITERIA {
        issues.push(format!(
            "{path}/criteria: at most {MAX_COMPARE_CRITERIA} criteria"
        ));
    }
    for (index, criterion) in criteria.iter().enumerate() {
        let criterion_path = format!("{path}/criteria/{index}");
        let Some(criterion) = criterion.as_object() else {
            issues.push(format!("{criterion_path}: expected an object"));
            continue;
        };
        require_text(
            criterion.get("label"),
            &format!("{criterion_path}/label"),
            48,
            issues,
        );
        let Some(values) = criterion.get("values").and_then(Value::as_array) else {
            issues.push(format!(
                "{criterion_path}/values: one value per option is required ({})",
                options.len()
            ));
            continue;
        };
        if values.len() != options.len() {
            issues.push(format!(
                "{criterion_path}/values: one value per option is required ({})",
                options.len()
            ));
            continue;
        }
        for (value_index, value) in values.iter().enumerate() {
            let Some(value) = value.as_str() else {
                issues.push(format!(
                    "{criterion_path}/values/{value_index}: expected a string"
                ));
                continue;
            };
            if value.chars().count() > MAX_TABLE_CELL_LENGTH {
                issues.push(format!(
                    "{criterion_path}/values/{value_index}: at most {MAX_TABLE_CELL_LENGTH} characters"
                ));
            }
        }
    }
}

fn validate_actions_props(props: &Map<String, Value>, path: &str, issues: &mut Vec<String>) {
    optional_text(
        props.get("title"),
        &format!("{path}/title"),
        MAX_TITLE_LENGTH,
        issues,
    );
    let Some(prompts) = props.get("prompts").and_then(Value::as_array) else {
        issues.push(format!("{path}/prompts: at least one prompt is required"));
        return;
    };
    if prompts.is_empty() {
        issues.push(format!("{path}/prompts: at least one prompt is required"));
        return;
    }
    if prompts.len() > MAX_ACTION_PROMPTS {
        issues.push(format!(
            "{path}/prompts: at most {MAX_ACTION_PROMPTS} prompts"
        ));
    }
    for (index, prompt) in prompts.iter().enumerate() {
        let prompt_path = format!("{path}/prompts/{index}");
        let Some(prompt) = prompt.as_object() else {
            issues.push(format!("{prompt_path}: expected an object"));
            continue;
        };
        require_text(
            prompt.get("label"),
            &format!("{prompt_path}/label"),
            MAX_ACTION_LABEL_LENGTH,
            issues,
        );
        require_text(
            prompt.get("prompt"),
            &format!("{prompt_path}/prompt"),
            MAX_PROMPT_LENGTH,
            issues,
        );
        one_of(
            prompt.get("variant"),
            &["primary", "secondary"],
            &format!("{prompt_path}/variant"),
            issues,
        );
    }
}

fn validate_node(id: &str, node: &Value, issues: &mut Vec<String>) -> Vec<String> {
    let path = format!("/elements/{id}");
    let Some(node) = node.as_object() else {
        issues.push(format!("{path}: expected an object with type and props"));
        return Vec::new();
    };
    for key in node.keys() {
        if key != "type" && key != "props" {
            issues.push(format!(
                "{path}/{key}: unsupported node key (only type and props are allowed)"
            ));
        }
    }

    let node_type = node
        .get("type")
        .and_then(Value::as_str)
        .and_then(UiNodeType::parse);
    let Some(node_type) = node_type else {
        issues.push(format!(
            "{path}/type: unknown node type \"{}\"",
            node.get("type")
                .map(display_value)
                .unwrap_or_else(|| "undefined".to_string())
        ));
        return Vec::new();
    };

    let Some(props) = node.get("props").and_then(Value::as_object) else {
        issues.push(format!("{path}/props: expected an object"));
        return Vec::new();
    };

    let props_path = format!("{path}/props");
    match node_type {
        UiNodeType::Stack => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_stack_props(props, &props_path, issues)
        }
        UiNodeType::Text => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_text_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Metric => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_metric_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Chart => {
            issues.extend(validate_chart(
                node.get("props").unwrap_or(&Value::Null),
                &props_path,
            ));
            Vec::new()
        }
        UiNodeType::Table => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_table_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Compare => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_compare_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Actions => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_actions_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Timeline => {
            unsupported_props(props, node_type.allowed_props(), &props_path, issues);
            validate_timeline_props(props, &props_path, issues);
            Vec::new()
        }
        UiNodeType::Generated => {
            issues.extend(validate_generated_source(
                node.get("props").unwrap_or(&Value::Null),
                &props_path,
            ));
            Vec::new()
        }
    }
}

fn display_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn dedupe_issues(issues: Vec<String>) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    issues
        .into_iter()
        .filter(|issue| seen.insert(issue.clone()))
        .take(MAX_ISSUES)
        .collect()
}

/// The trust gate. Returns the typed spec, or the repair instructions the model
/// sees (short, actionable, deduped, capped at [`MAX_ISSUES`]).
pub fn validate_ui_spec(value: &Value) -> Result<UiSpec, Vec<String>> {
    let mut issues: Vec<String> = Vec::new();

    let Some(obj) = value.as_object() else {
        return Err(vec![
            "spec: expected an object with version, root and elements".to_string(),
        ]);
    };

    if obj.get("version").and_then(Value::as_str) != Some(UI_SPEC_VERSION) {
        issues.push(format!("version: must be \"{UI_SPEC_VERSION}\""));
    }

    optional_text(obj.get("title"), "title", MAX_TITLE_LENGTH, &mut issues);

    let root = obj.get("root").and_then(Value::as_str).unwrap_or("");
    if root.trim().is_empty() {
        issues.push("root: a node id is required".to_string());
    }

    let Some(elements) = obj.get("elements").and_then(Value::as_object) else {
        let mut all = issues;
        all.push("elements: expected an object of node id → node".to_string());
        return Err(dedupe_issues(all));
    };

    if elements.is_empty() {
        issues.push("elements: at least one node is required".to_string());
    }
    if elements.len() > MAX_ELEMENTS {
        issues.push(format!("elements: at most {MAX_ELEMENTS} nodes"));
    }

    for id in elements.keys() {
        if RESERVED_IDS.contains(&id.as_str()) {
            issues.push(format!("elements/{id}: \"{id}\" is a reserved id"));
        } else if id.chars().count() > MAX_ID_LENGTH {
            issues.push(format!(
                "elements/{id}: ids are limited to {MAX_ID_LENGTH} characters"
            ));
        } else if id.trim().is_empty() {
            issues.push("elements: node ids cannot be empty".to_string());
        }
    }

    let mut child_refs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, node) in elements {
        child_refs.insert(id.clone(), validate_node(id, node, &mut issues));
    }

    // Graph checks: one root, one parent per node, no cycles, bounded depth.
    let mut parent_of: BTreeMap<String, String> = BTreeMap::new();
    for (id, children) in &child_refs {
        for child in children {
            if !elements.contains_key(child) {
                issues.push(format!(
                    "/elements/{id}/props/children: \"{child}\" does not exist"
                ));
                continue;
            }
            if child == id {
                issues.push(format!(
                    "/elements/{id}/props/children: a node cannot contain itself"
                ));
                continue;
            }
            match parent_of.get(child) {
                Some(existing) => issues.push(format!(
                    "/elements/{child}: referenced by both \"{existing}\" and \"{id}\" (every node needs one parent)"
                )),
                None => {
                    parent_of.insert(child.clone(), id.clone());
                }
            }
        }
    }

    if !root.trim().is_empty() && !elements.contains_key(root) {
        issues.push(format!("root: \"{root}\" does not exist in elements"));
    }

    if elements.contains_key(root) {
        if let Some(parent) = parent_of.get(root) {
            issues.push(format!(
                "root: \"{root}\" is a child of \"{parent}\" (the root needs no parent)"
            ));
        }

        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut deepest = 0usize;
        walk(
            root,
            1,
            &mut BTreeSet::new(),
            &child_refs,
            elements,
            &mut visited,
            &mut deepest,
            &mut issues,
        );

        for id in elements.keys() {
            if !visited.contains(id) {
                issues.push(format!("/elements/{id}: not reachable from the root"));
            }
        }

        if deepest > MAX_DEPTH {
            issues.push(format!(
                "elements: nesting depth {deepest} exceeds the limit of {MAX_DEPTH}"
            ));
        }
    }

    if let Ok(serialized) = serde_json::to_string(value) {
        let size = serialized.chars().count();
        if size > MAX_SPEC_BYTES {
            issues.push(format!(
                "spec: {size} bytes exceeds the {MAX_SPEC_BYTES} byte limit (send less data, or summarise)"
            ));
        }
    }

    if !issues.is_empty() {
        return Err(dedupe_issues(issues));
    }

    Ok(UiSpec {
        version: UI_SPEC_VERSION.to_string(),
        title: obj.get("title").and_then(Value::as_str).map(str::to_string),
        root: root.to_string(),
        elements: elements
            .iter()
            .filter_map(|(id, node)| {
                let node_type = node
                    .get("type")
                    .and_then(Value::as_str)
                    .and_then(UiNodeType::parse)?;
                Some((
                    id.clone(),
                    UiNode {
                        node_type,
                        props: node.get("props").cloned().unwrap_or(Value::Null),
                    },
                ))
            })
            .collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn walk(
    id: &str,
    depth: usize,
    trail: &mut BTreeSet<String>,
    child_refs: &BTreeMap<String, Vec<String>>,
    elements: &Map<String, Value>,
    visited: &mut BTreeSet<String>,
    deepest: &mut usize,
    issues: &mut Vec<String>,
) {
    if trail.contains(id) {
        issues.push(format!("/elements/{id}: cycle detected"));
        return;
    }
    if visited.contains(id) {
        return;
    }
    visited.insert(id.to_string());
    *deepest = (*deepest).max(depth);
    if depth > MAX_DEPTH {
        return;
    }
    let mut next_trail = trail.clone();
    next_trail.insert(id.to_string());
    if let Some(children) = child_refs.get(id) {
        for child in children {
            if elements.contains_key(child) {
                walk(
                    child,
                    depth + 1,
                    &mut next_trail,
                    child_refs,
                    elements,
                    visited,
                    deepest,
                    issues,
                );
            }
        }
    }
}

/// `validateUiSpec(value).ok` — the shape the publisher stores.
pub fn normalize_ui_spec(value: &Value) -> Option<UiSpec> {
    validate_ui_spec(value).ok()
}

/// `normalizeUiSurface`: validates a persisted surface, `None` when unusable.
pub fn normalize_ui_surface(payload: &Value, now: i64) -> Option<UiSurface> {
    let obj = payload.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).map(str::trim)?;
    if id.is_empty() || id.chars().count() > MAX_SURFACE_ID_LENGTH {
        return None;
    }
    let revision = finite(obj.get("revision"))
        .map(|value| (value.floor() as i64).max(1) as u32)
        .unwrap_or(1);
    let status = if obj.get("status").and_then(Value::as_str) == Some("ready") {
        UiSurfaceStatus::Ready
    } else {
        UiSurfaceStatus::Draft
    };
    let created_at = finite(obj.get("createdAt"))
        .map(|value| value as i64)
        .unwrap_or(now);
    let spec = validate_ui_spec(obj.get("spec")?).ok()?;
    Some(UiSurface {
        id: id.to_string(),
        revision,
        status,
        spec,
        created_at,
    })
}

/// `normalizeUiParts`: keeps only valid surfaces, capped per answer.
pub fn normalize_ui_parts(payload: &Value, now: i64) -> Option<Vec<UiPart>> {
    let items = payload.as_array()?;
    let parts: Vec<UiPart> = items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            if obj.get("kind").and_then(Value::as_str) != Some(UiPart::KIND) {
                return None;
            }
            let surface = normalize_ui_surface(obj.get("surface")?, now)?;
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(&surface.id)
                .to_string();
            Some(UiPart::new(id, surface))
        })
        .take(MAX_SURFACES_PER_ANSWER)
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

/// `markSurfacesReady`: flips every draft to `ready` once the answer is done.
pub fn mark_surfaces_ready(parts: &[UiPart]) -> Vec<UiPart> {
    parts
        .iter()
        .map(|part| {
            if part.surface.status == UiSurfaceStatus::Ready {
                return part.clone();
            }
            let mut next = part.clone();
            next.surface.status = UiSurfaceStatus::Ready;
            next
        })
        .collect()
}

// ── Plain-text description ─────────────────────────────────────────────────

/// `describeUiSpec`'s default character budget.
pub const MAX_DESCRIPTION_CHARACTERS: usize = 2_400;
/// Rows included in a table description.
pub const MAX_DESCRIBED_TABLE_ROWS: usize = 16;

fn clip(value: &str, max: usize) -> String {
    let trimmed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > max {
        let mut out: String = chars[..max.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    } else {
        trimmed
    }
}

fn describe_sparkline(points: &[&Value]) -> String {
    let numbers: Vec<f64> = points
        .iter()
        .filter_map(|point| finite(Some(point)))
        .collect();
    if numbers.len() < 2 {
        return String::new();
    }
    format!(
        ", trend {} → {}",
        format_chart_value(numbers[0], ChartValueFormat::Compact),
        format_chart_value(numbers[numbers.len() - 1], ChartValueFormat::Compact)
    )
}

fn describe_metric(props: &Map<String, Value>) -> String {
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_object)
                .map(|item| {
                    let value = finite(item.get("value")).unwrap_or(0.0);
                    let format = item
                        .get("format")
                        .and_then(Value::as_str)
                        .and_then(ChartValueFormat::parse)
                        .unwrap_or(ChartValueFormat::Number);
                    let unit = item
                        .get("unit")
                        .and_then(Value::as_str)
                        .map(|unit| format!(" {unit}"))
                        .unwrap_or_default();
                    let delta = item
                        .get("delta")
                        .and_then(Value::as_object)
                        .map(|delta| {
                            let delta_value = finite(delta.get("value")).unwrap_or(0.0);
                            let sign = if delta_value > 0.0 { "+" } else { "" };
                            let suffix = delta.get("suffix").and_then(Value::as_str).unwrap_or("%");
                            format!(
                                " ({sign}{}{suffix})",
                                format_chart_value(delta_value, ChartValueFormat::Number)
                            )
                        })
                        .unwrap_or_default();
                    let sparkline: Vec<&Value> = item
                        .get("sparkline")
                        .and_then(Value::as_array)
                        .map(|points| points.iter().collect())
                        .unwrap_or_default();
                    let trend = describe_sparkline(&sparkline);
                    format!(
                        "{} {}{unit}{delta}{trend}",
                        clip(item.get("label").and_then(Value::as_str).unwrap_or(""), 40),
                        format_chart_value(value, format)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    format!("Metrics: {items}")
}

fn describe_table(props: &Map<String, Value>) -> String {
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .map(|title| format!(" \"{}\"", clip(title, 60)))
        .unwrap_or_default();
    let columns = props
        .get("columns")
        .and_then(Value::as_array)
        .map(|columns| {
            columns
                .iter()
                .filter_map(Value::as_str)
                .map(|column| clip(column, 30))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .unwrap_or_default();
    let rows = props
        .get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .take(MAX_DESCRIBED_TABLE_ROWS)
                .map(|row| {
                    row.as_array()
                        .map(|cells| {
                            cells
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|cell| clip(cell, 60))
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    let more = props
        .get("rows")
        .and_then(Value::as_array)
        .filter(|rows| rows.len() > MAX_DESCRIBED_TABLE_ROWS)
        .map(|_| "; …")
        .unwrap_or_default();
    format!("Table{title} ({columns}): {rows}{more}")
}

fn describe_compare(props: &Map<String, Value>) -> String {
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .map(|title| format!(" \"{}\"", clip(title, 60)))
        .unwrap_or_default();
    let options = props
        .get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(Value::as_str)
                .map(|option| clip(option, 30))
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default();
    let criteria = props
        .get("criteria")
        .and_then(Value::as_array)
        .map(|criteria| {
            criteria
                .iter()
                .filter_map(Value::as_object)
                .map(|criterion| {
                    let values = criterion
                        .get("values")
                        .and_then(Value::as_array)
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|value| clip(value, 40))
                                .collect::<Vec<_>>()
                                .join(" / ")
                        })
                        .unwrap_or_default();
                    format!(
                        "{}: {values}",
                        clip(
                            criterion.get("label").and_then(Value::as_str).unwrap_or(""),
                            40
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    format!("Compare{title} ({options}): {criteria}")
}

fn describe_actions(props: &Map<String, Value>) -> String {
    let prompts = props
        .get("prompts")
        .and_then(Value::as_array)
        .map(|prompts| {
            prompts
                .iter()
                .filter_map(Value::as_object)
                .map(|prompt| {
                    format!(
                        "\"{}\"",
                        clip(
                            prompt.get("label").and_then(Value::as_str).unwrap_or(""),
                            40
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    format!("Suggested follow-ups: {prompts}")
}

fn describe_timeline(props: &Map<String, Value>) -> String {
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .map(|title| format!(" \"{}\"", clip(title, 60)))
        .unwrap_or_default();
    let is_steps = props.get("variant").and_then(Value::as_str) == Some("steps");
    let steps = props
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_object)
                .enumerate()
                .map(|(index, item)| {
                    let marker = if is_steps {
                        format!("{}. ", index + 1)
                    } else {
                        String::new()
                    };
                    let meta = item
                        .get("meta")
                        .and_then(Value::as_str)
                        .map(|meta| format!(" ({})", clip(meta, 40)))
                        .unwrap_or_default();
                    let detail = item
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(|detail| format!(" — {}", clip(detail, 160)))
                        .unwrap_or_default();
                    let state = match item.get("state").and_then(Value::as_str) {
                        Some("done") => " ✓",
                        Some("current") => " →",
                        _ => "",
                    };
                    format!(
                        "{marker}{}{meta}{detail}{state}",
                        clip(item.get("label").and_then(Value::as_str).unwrap_or(""), 80)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    format!("Timeline{title}: {steps}")
}

fn describe_generated(props: &Map<String, Value>) -> String {
    format!(
        "Visual \"{}\": {}",
        clip(props.get("title").and_then(Value::as_str).unwrap_or(""), 80),
        clip(
            props.get("fallback").and_then(Value::as_str).unwrap_or(""),
            MAX_GENERATED_FALLBACK_LENGTH
        )
    )
}

/// Depth-first, display-ordered description. `Stack` contributes ordering only.
pub fn describe_ui_spec(spec: &UiSpec, max_characters: Option<usize>) -> String {
    let max_characters = max_characters.unwrap_or(MAX_DESCRIPTION_CHARACTERS);
    let mut lines: Vec<String> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();

    fn walk(id: &str, spec: &UiSpec, visited: &mut BTreeSet<String>, lines: &mut Vec<String>) {
        if !visited.insert(id.to_string()) {
            return;
        }
        let Some(node) = spec.elements.get(id) else {
            return;
        };
        let props = node.props.as_object();
        match node.node_type {
            UiNodeType::Stack => {
                if let Some(children) = props
                    .and_then(|props| props.get("children"))
                    .and_then(Value::as_array)
                {
                    for child in children.iter().filter_map(Value::as_str) {
                        walk(child, spec, visited, lines);
                    }
                }
            }
            UiNodeType::Text => {
                if let Some(text) = props
                    .and_then(|props| props.get("text"))
                    .and_then(Value::as_str)
                {
                    if !text.trim().is_empty() {
                        lines.push(clip(text, 600));
                    }
                }
            }
            UiNodeType::Chart => {
                if let Ok(chart) = serde_json::from_value::<ChartData>(node.props.clone()) {
                    lines.push(describe_chart(&chart, None));
                }
            }
            UiNodeType::Metric => {
                if let Some(props) = props {
                    lines.push(describe_metric(props));
                }
            }
            UiNodeType::Table => {
                if let Some(props) = props {
                    lines.push(describe_table(props));
                }
            }
            UiNodeType::Compare => {
                if let Some(props) = props {
                    lines.push(describe_compare(props));
                }
            }
            UiNodeType::Actions => {
                if let Some(props) = props {
                    lines.push(describe_actions(props));
                }
            }
            UiNodeType::Timeline => {
                if let Some(props) = props {
                    lines.push(describe_timeline(props));
                }
            }
            UiNodeType::Generated => {
                if let Some(props) = props {
                    lines.push(describe_generated(props));
                }
            }
        }
    }

    walk(&spec.root, spec, &mut visited, &mut lines);

    let joined = lines.join("\n");
    let chars: Vec<char> = joined.chars().collect();
    if chars.len() > max_characters {
        let mut out: String = chars[..max_characters.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    } else {
        joined
    }
}

// ── Sandbox frame document (pure builder) ──────────────────────────────────

/// File the runtime is written to, next to the chart engine.
pub const FRAME_FILE: &str = "frame.html";
/// Content-Security-Policy of the generated-surface frame.
///
/// `'self'` loads the runtime asset and `'unsafe-inline'` runs the authored
/// script; inline execution is inherent to the sandbox contract, and the real
/// boundary is the opaque origin plus `connect-src 'none'`.
pub const FRAME_CSP: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'";

/// Builds the static bootstrap document with the runtime inlined.
///
/// The document is loaded by URL, never as a `blob:`/`data:` document: those
/// inherit the app CSP, whose `script-src 'self'` blocks the frame script and
/// makes the host time out. `FRAME_STYLES` lives in the UI crate; the builder
/// only wires the shell.
pub fn build_frame_document(runtime: &str, styles: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"{FRAME_CSP}\">\n<style id=\"covenant-frame-styles\">{styles}</style>\n<style id=\"covenant-generated-css\"></style>\n</head>\n<body>\n<div id=\"covenant-content\"></div>\n<script>{runtime}</script>\n</body>\n</html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chart() -> ChartData {
        serde_json::from_value(json!({
            "title": "Revenue by month",
            "kind": "line",
            "categories": ["Jan", "Feb", "Mar"],
            "series": [{"label": "Revenue", "values": [12, 18, 15]}],
            "unit": "USD k"
        }))
        .unwrap()
    }

    fn theme() -> ChartTheme {
        ChartTheme {
            palette: vec!["#8899aa".to_string(), "#aa9988".to_string()],
            text: "#eee".to_string(),
            muted: "#999".to_string(),
            grid: "rgba(255,255,255,0.06)".to_string(),
            border: "rgba(255,255,255,0.1)".to_string(),
            surface: "#111".to_string(),
            font_family: "system-ui".to_string(),
            font_size: 10.0,
            radius: 6.0,
            dark: true,
        }
    }

    fn spec_with(elements: Value, root: &str) -> Value {
        json!({ "version": UI_SPEC_VERSION, "root": root, "elements": elements })
    }

    fn issues_of(value: &Value) -> Vec<String> {
        validate_ui_spec(value).err().unwrap_or_default()
    }

    #[test]
    fn chart_contract_accepts_aligned_data() {
        assert!(validate_chart(&json!(chart()), "chart").is_empty());

        let misaligned = json!({
            "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
            "series": [{"label": "Revenue", "values": [1, 2]}]
        });
        assert!(validate_chart(&misaligned, "chart")
            .join(" ")
            .contains("must align"));

        // Non-finite values are rejected, null gaps are fine.
        assert!(!validate_chart(
            &json!({
                "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
                "series": [{"label": "Revenue", "values": [1, null, 3]}]
            }),
            "chart"
        )
        .iter()
        .any(|issue| issue.contains("values")));
        assert!(validate_chart(
            &json!({
                "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
                "series": [{"label": "Revenue", "values": [1, "x", 3]}]
            }),
            "chart"
        )
        .join(" ")
        .contains("finite number"));

        assert!(validate_chart(
            &json!({
                "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
                "series": [
                    {"label": "Revenue", "values": [1, 2, 3]},
                    {"label": "Revenue", "values": [3, 2, 1]}
                ]
            }),
            "chart"
        )
        .join(" ")
        .contains("duplicate series label"));
    }

    #[test]
    fn chart_contract_enforces_pie_rules() {
        let negative = json!({
            "title": "Split", "kind": "pie", "categories": ["A", "B", "C"],
            "series": [{"label": "A", "values": [-1, 2, 3]}]
        });
        assert!(validate_chart(&negative, "chart")
            .join(" ")
            .contains("negative"));

        let two = json!({
            "title": "Split", "kind": "pie", "categories": ["A", "B", "C"],
            "series": [
                {"label": "A", "values": [1, 2, 3]},
                {"label": "B", "values": [1, 2, 3]}
            ]
        });
        assert!(validate_chart(&two, "chart")
            .join(" ")
            .contains("exactly one series"));

        let zero = json!({
            "title": "Split", "kind": "donut", "categories": ["A"],
            "series": [{"label": "A", "values": [0]}]
        });
        assert!(validate_chart(&zero, "chart")
            .join(" ")
            .contains("at least one non-zero value"));

        let stacked = json!({
            "title": "Split", "kind": "donut", "categories": ["A"],
            "series": [{"label": "A", "values": [1]}],
            "stacked": true, "zoom": true
        });
        let issues = validate_chart(&stacked, "chart").join(" ");
        assert!(issues.contains("stacked: not supported for donut charts"));
        assert!(issues.contains("zoom: not supported for donut charts"));

        let missing = json!({
            "title": "Split", "kind": "pie", "categories": ["A", "B"],
            "series": [{"label": "A", "values": [1, null]}]
        });
        assert!(validate_chart(&missing, "chart")
            .join(" ")
            .contains("cannot contain missing values"));
    }

    #[test]
    fn chart_contract_rejects_unknown_forms_and_axes() {
        let issues = validate_chart(
            &json!({
                "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
                "series": [{"label": "Revenue", "values": [1, 2, 3], "as": "scatter", "axis": "top"}]
            }),
            "chart",
        )
        .join(" ");
        assert!(issues.contains("as: must be one of"));
        assert!(issues.contains("axis: must be one of"));
    }

    #[test]
    fn chart_is_described_for_text_consumers() {
        let text = describe_chart(&chart(), None);
        assert!(text.contains("Revenue by month"));
        assert!(text.contains("Jan 12 USD k"));
        assert!(text.starts_with("Chart \"Revenue by month\" (line, USD k)"));
        assert!(text.contains("categories: Jan, Feb, Mar"));
        assert!(text.contains("Revenue: Jan 12 USD k, Feb 18 USD k, Mar 15 USD k"));

        let pie: ChartData = serde_json::from_value(json!({
            "title": "Split", "kind": "donut", "categories": ["A", "B"],
            "series": [{"label": "Share", "values": [1, null]}]
        }))
        .unwrap();
        assert_eq!(
            describe_chart(&pie, None),
            "Chart \"Split\" (donut). A 1, B no data"
        );

        assert_eq!(
            format_chart_value(1_200.0, ChartValueFormat::Compact),
            "1.2K"
        );
        assert_eq!(
            format_chart_value(2_000_000.0, ChartValueFormat::Compact),
            "2M"
        );
        assert_eq!(format_chart_value(12.5, ChartValueFormat::Percent), "12.5%");
        assert_eq!(format_chart_value(12.0, ChartValueFormat::Number), "12");
        assert_eq!(
            format_chart_value_with_unit(12.0, ChartValueFormat::Number, Some("ms")),
            "12 ms"
        );
        assert_eq!(clamp_chart_height(None), DEFAULT_CHART_HEIGHT);
        assert_eq!(clamp_chart_height(Some(10.0)), MIN_CHART_HEIGHT);
        assert_eq!(clamp_chart_height(Some(9_999.0)), MAX_CHART_HEIGHT);
        assert_eq!(clamp_chart_height(Some(200.4)), 200);
    }

    #[test]
    fn plot_is_neutral_and_mixes_forms() {
        let plot = build_chart_option(&chart(), &theme());
        assert_eq!(plot.kind, ChartKind::Line);
        assert_eq!(plot.series.len(), 1);
        assert_eq!(plot.series[0].form, ChartSeriesKind::Line);
        assert_eq!(plot.series[0].axis, ChartAxis::Left);
        assert_eq!(plot.axes.len(), 1);
        assert!(!plot.legend);
        assert!(!plot.zoom);
        assert_eq!(plot.colors.len(), 1);
        assert_eq!(plot.categories, vec!["Jan", "Feb", "Mar"]);
        assert_eq!(plot.tooltip.trigger, ChartTooltipTrigger::Axis);
        assert_eq!(plot.height, DEFAULT_CHART_HEIGHT);

        let mixed: ChartData = serde_json::from_value(json!({
            "title": "Revenue", "kind": "bar", "categories": ["Jan", "Feb", "Mar"],
            "series": [
                {"label": "Revenue", "values": [12, 18, 15]},
                {"label": "Growth", "values": [4, 6, 5], "as": "line", "axis": "right"}
            ]
        }))
        .unwrap();
        let plot = build_chart_option(&mixed, &theme());
        assert_eq!(plot.series[0].form, ChartSeriesKind::Bar);
        assert_eq!(plot.series[1].form, ChartSeriesKind::Line);
        assert_eq!(plot.series[1].axis, ChartAxis::Right);
        assert_eq!(plot.axes.len(), 2);
        assert!(!plot.axes[1].show_split_line);
        assert!(plot.legend);
        assert_eq!(plot.colors.len(), 2);
        assert_eq!(plot.series[0].border_radius, vec![6.0, 6.0, 0.0, 0.0]);
    }

    #[test]
    fn zoom_and_highlight_are_opt_in() {
        let plain = build_chart_option(&chart(), &theme());
        assert!(!plain.zoom);
        assert_eq!(plain.highlight_index, None);

        let zoomed: ChartData = serde_json::from_value(json!({
            "title": "Revenue", "kind": "line", "categories": ["Jan", "Feb", "Mar"],
            "series": [{"label": "Revenue", "values": [12, 18, 15]}],
            "zoom": true, "highlight": "Feb", "height": 999
        }))
        .unwrap();
        let plot = build_chart_option(&zoomed, &theme());
        assert!(plot.zoom);
        assert_eq!(plot.highlight_index, Some(1));
        assert_eq!(plot.height, MAX_CHART_HEIGHT);
        assert_eq!(chart_highlight_color(&theme()), "rgba(136, 153, 170, 0.1)");

        let area: ChartData = serde_json::from_value(json!({
            "title": "Load", "kind": "area", "categories": ["a", "b"],
            "series": [
                {"label": "one", "values": [1, 2]},
                {"label": "two", "values": [2, 3]}
            ],
            "stacked": true
        }))
        .unwrap();
        let plot = build_chart_option(&area, &theme());
        assert_eq!(plot.series[0].form, ChartSeriesKind::Area);
        assert!(plot.series[0].stacked);
        assert_eq!(plot.series[0].area_opacity, Some(0.16));
    }

    #[test]
    fn pie_plot_builds_slices() {
        let pie: ChartData = serde_json::from_value(json!({
            "title": "Split", "kind": "pie", "categories": ["A", "B"],
            "series": [{"label": "Share", "values": [1, 2]}]
        }))
        .unwrap();
        let plot = build_chart_option(&pie, &theme());
        assert_eq!(plot.slices.len(), 2);
        assert_eq!(plot.slices[1].label, "B");
        assert_eq!(plot.slices[1].value, Some(2.0));
        assert_eq!(plot.tooltip.trigger, ChartTooltipTrigger::Item);
        assert!(!plot.legend);
        assert!(!plot.zoom);
    }

    #[test]
    fn spec_validation_accepts_a_bounded_tree() {
        let good = spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["chart"]}},
                "chart": {"type": "Chart", "props": chart()}
            }),
            "root",
        );
        let spec = validate_ui_spec(&good).expect("valid spec");
        assert_eq!(spec.root, "root");
        assert_eq!(spec.elements.len(), 2);
        assert_eq!(spec.version, UI_SPEC_VERSION);
        assert!(normalize_ui_spec(&good).is_some());
    }

    #[test]
    fn spec_validation_rejects_structural_mistakes() {
        assert!(issues_of(&spec_with(
            json!({"root": {"type": "Html", "props": {}}}),
            "root"
        ))
        .join(" ")
        .contains("unknown node type"));

        let good = spec_with(
            json!({"root": {"type": "Text", "props": {"text": "hi"}}}),
            "root",
        );
        let mut missing_root = good.clone();
        missing_root["root"] = json!("nope");
        assert!(issues_of(&missing_root)
            .join(" ")
            .contains("does not exist"));

        assert!(issues_of(&spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["a"]}},
                "a": {"type": "Text", "props": {"text": "one"}},
                "b": {"type": "Text", "props": {"text": "two"}}
            }),
            "root"
        ))
        .join(" ")
        .contains("not reachable"));

        assert!(issues_of(&spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["a", "b"]}},
                "a": {"type": "Stack", "props": {"children": ["c"]}},
                "b": {"type": "Stack", "props": {"children": ["c"]}},
                "c": {"type": "Text", "props": {"text": "shared"}}
            }),
            "root"
        ))
        .join(" ")
        .contains("one parent"));

        assert!(issues_of(&spec_with(
            json!({
                "__proto__": {"type": "Text", "props": {"text": "y"}},
                "root": {"type": "Text", "props": {"text": "x"}}
            }),
            "root"
        ))
        .join(" ")
        .contains("reserved id"));

        assert!(issues_of(&spec_with(
            json!({"root": {"type": "Text", "props": {"text": "x", "onClick": "steal()"}}}),
            "root"
        ))
        .join(" ")
        .contains("unsupported property"));

        // Version, self-reference and cycles.
        let mut bad_version = good.clone();
        bad_version["version"] = json!("ui-v2");
        assert!(issues_of(&bad_version)
            .join(" ")
            .contains("must be \"ui-v1\""));
        assert!(issues_of(&spec_with(
            json!({"root": {"type": "Stack", "props": {"children": ["root"]}}}),
            "root"
        ))
        .join(" ")
        .contains("cannot contain itself"));
        assert!(!issues_of(&json!({"version": UI_SPEC_VERSION})).is_empty());
        assert!(!issues_of(&json!("nope")).is_empty());
    }

    #[test]
    fn spec_validation_bounds_size_depth_and_counts() {
        let columns: Vec<String> = (0..8).map(|index| format!("c{index}")).collect();
        let rows: Vec<Vec<String>> = (0..50)
            .map(|_| (0..8).map(|_| "x".repeat(160)).collect())
            .collect();
        let big = spec_with(
            json!({"root": {"type": "Table", "props": {"columns": columns, "rows": rows}}}),
            "root",
        );
        assert!(issues_of(&big).join(" ").contains("byte limit"));

        // Depth 8 chain exceeds the limit of 6.
        let chain = spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["n1"]}},
                "n1": {"type": "Stack", "props": {"children": ["n2"]}},
                "n2": {"type": "Stack", "props": {"children": ["n3"]}},
                "n3": {"type": "Stack", "props": {"children": ["n4"]}},
                "n4": {"type": "Stack", "props": {"children": ["n5"]}},
                "n5": {"type": "Stack", "props": {"children": ["n6"]}},
                "n6": {"type": "Stack", "props": {"children": ["t"]}},
                "t": {"type": "Text", "props": {"text": "deep"}}
            }),
            "root",
        );
        assert!(issues_of(&chain).join(" ").contains("nesting depth"));

        // Twenty-five nodes exceed the 24-node cap.
        let mut elements = serde_json::Map::new();
        let ids: Vec<String> = (0..25).map(|index| format!("n{index}")).collect();
        elements.insert(
            "root".to_string(),
            json!({"type": "Stack", "props": {"children": ids}}),
        );
        for (index, id) in ids.iter().enumerate() {
            elements.insert(
                id.clone(),
                json!({"type": "Text", "props": {"text": format!("node {index}")}}),
            );
        }
        assert!(issues_of(&spec_with(Value::Object(elements), "root"))
            .join(" ")
            .contains("at most 24 nodes"));
    }

    #[test]
    fn spec_accepts_sparklines_row_actions_and_timelines() {
        let spec = spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["metrics", "table", "steps"]}},
                "metrics": {
                    "type": "Metric",
                    "props": {"items": [{"label": "ARR", "value": 1.2, "sparkline": [1, 2, null, 3]}]}
                },
                "table": {
                    "type": "Table",
                    "props": {
                        "columns": ["Run", "Status"],
                        "rows": [["nightly-1", "Passed"]],
                        "rowAction": {"label": "Explain", "prompt": "Why did {row} end as {row.1}?"}
                    }
                },
                "steps": {
                    "type": "Timeline",
                    "props": {
                        "variant": "steps",
                        "items": [
                            {"label": "Back up", "state": "done", "meta": "2 min"},
                            {"label": "Migrate", "state": "current", "detail": "Runs while you read this"}
                        ]
                    }
                }
            }),
            "root",
        );
        assert!(issues_of(&spec).is_empty(), "{:?}", issues_of(&spec));
        let parsed = validate_ui_spec(&spec).unwrap();
        let text = describe_ui_spec(&parsed, None);
        assert!(text.contains("Metrics: ARR 1.2, trend 1 → 3"), "{text}");
        assert!(text
            .contains("Timeline: 1. Back up (2 min) ✓; 2. Migrate — Runs while you read this →"));
        assert!(text.contains("Table (Run | Status): nightly-1 | Passed"));
    }

    #[test]
    fn spec_rejects_malformed_sparklines_and_row_actions() {
        let issues = issues_of(&spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["metrics", "table"]}},
                "metrics": {
                    "type": "Metric",
                    "props": {"items": [{"label": "ARR", "value": 1, "sparkline": [3]}]}
                },
                "table": {
                    "type": "Table",
                    "props": {
                        "columns": ["Run"],
                        "rows": [["nightly-1"]],
                        "rowAction": {"label": "", "prompt": ""}
                    }
                }
            }),
            "root",
        ))
        .join(" ");
        assert!(issues.contains("sparkline: at least two points"));
        assert!(issues.contains("rowAction/label"));
        assert!(issues.contains("rowAction/prompt"));

        let timeline = spec_with(
            json!({"root": {"type": "Timeline", "props": {
                "items": (0..9).map(|index| json!({"label": format!("step {index}")})).collect::<Vec<_>>(),
                "state": "done"
            }}}),
            "root",
        );
        let issues = issues_of(&timeline).join(" ");
        assert!(issues.contains("at most 8 steps"));
        assert!(issues.contains("unsupported property"));

        let duplicate = spec_with(
            json!({"root": {"type": "Compare", "props": {
                "options": ["A", "A"],
                "criteria": [{"label": "Cost", "values": ["1", "2"]}]
            }}}),
            "root",
        );
        assert!(issues_of(&duplicate).join(" ").contains("duplicate option"));

        let misaligned = spec_with(
            json!({"root": {"type": "Compare", "props": {
                "options": ["A", "B"],
                "criteria": [{"label": "Cost", "values": ["1"]}]
            }}}),
            "root",
        );
        assert!(issues_of(&misaligned)
            .join(" ")
            .contains("one value per option is required (2)"));

        let actions = spec_with(
            json!({"root": {"type": "Actions", "props": {"prompts": []}}}),
            "root",
        );
        assert!(issues_of(&actions)
            .join(" ")
            .contains("at least one prompt is required"));
    }

    #[test]
    fn surfaces_normalize_for_replay() {
        let good = spec_with(
            json!({"root": {"type": "Text", "props": {"text": "hello"}}}),
            "root",
        );
        let surface = normalize_ui_surface(
            &json!({"id": "surface-1", "revision": 2, "status": "ready", "createdAt": 1, "spec": good}),
            99,
        )
        .expect("valid surface");
        assert_eq!(surface.status, UiSurfaceStatus::Ready);
        assert_eq!(surface.revision, 2);
        assert_eq!(surface.created_at, 1);

        assert!(normalize_ui_surface(
            &json!({"id": "surface-1", "revision": 1, "spec": {"version": "ui-v1", "root": "x"}}),
            0
        )
        .is_none());
        assert!(normalize_ui_surface(&json!({"id": "", "spec": good}), 0).is_none());
        assert!(normalize_ui_surface(&json!({"id": "s", "spec": good}), 0).is_some());

        // Revision floors at 1, status defaults to draft, createdAt to now.
        let draft = normalize_ui_surface(&json!({"id": "s", "spec": good}), 42).unwrap();
        assert_eq!(draft.revision, 1);
        assert_eq!(draft.status, UiSurfaceStatus::Draft);
        assert_eq!(draft.created_at, 42);

        let parts = normalize_ui_parts(
            &json!([
                {"id": "p1", "kind": "surface", "surface": {"id": "s1", "revision": 1, "spec": good}},
                {"id": "p2", "kind": "surface", "surface": {"id": "s2", "revision": 1, "spec": {"root": "missing"}}},
                {"id": "p3", "kind": "text", "text": "ignored"}
            ]),
            0,
        )
        .expect("one valid part");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].id, "p1");
        assert_eq!(parts[0].kind, "surface");
        assert!(normalize_ui_parts(&json!([]), 0).is_none());
        assert!(normalize_ui_parts(&json!("nope"), 0).is_none());

        let ready = mark_surfaces_ready(&parts);
        assert_eq!(ready[0].surface.status, UiSurfaceStatus::Ready);
        assert_eq!(
            mark_surfaces_ready(&ready)[0].surface.status,
            UiSurfaceStatus::Ready
        );
    }

    #[test]
    fn description_falls_back_to_the_root_text() {
        let spec = spec_with(
            json!({
                "root": {"type": "Stack", "props": {"children": ["a", "b"]}},
                "a": {"type": "Text", "props": {"text": "first   line"}},
                "b": {"type": "Text", "props": {"text": "second line"}}
            }),
            "root",
        );
        let parsed = validate_ui_spec(&spec).unwrap();
        assert_eq!(describe_ui_spec(&parsed, None), "first line\nsecond line");
        assert_eq!(describe_ui_spec(&parsed, Some(8)), "first l…");
        // A missing root yields an empty description rather than panicking.
        let mut broken = parsed.clone();
        broken.root = "missing".to_string();
        assert_eq!(describe_ui_spec(&broken, None), "");
    }

    #[test]
    fn generated_sources_are_validated() {
        let source = json!({
            "title": "Reading time",
            "html": "<p>Hello</p>",
            "css": "p { color: var(--chat-assistant-text) }",
            "javascript": "document.body.dataset.ready = \"1\"",
            "fallback": "You read 125 minutes this week."
        });
        assert!(validate_generated_source(&source, "generated").is_empty());
        let mut missing_fallback = source.as_object().cloned().unwrap_or_default();
        missing_fallback.insert("fallback".to_string(), json!(""));
        assert!(
            validate_generated_source(&Value::Object(missing_fallback), "generated")
                .join(" ")
                .contains("fallback")
        );
        assert!(validate_generated_source(
            &json!({"title": "T", "html": "x", "fallback": "f",
                "fields": [{"name": "goal", "label": "Goal", "type": "select"}]}),
            "generated"
        )
        .join(" ")
        .contains("needs at least one option"));
        assert!(validate_generated_source(
            &json!({"title": "T", "html": "x", "fallback": "f",
            "fields": [{"name": "constructor", "label": "L", "type": "text"}]}),
            "g"
        )
        .join(" ")
        .contains("reserved"));
        assert!(validate_generated_source(
            &json!({"title": "T", "html": "x", "fallback": "f",
            "fields": [{"name": "bad name", "label": "L", "type": "text"}]}),
            "g"
        )
        .join(" ")
        .contains("letters, digits and underscores"));
        assert!(validate_generated_source(&json!("nope"), "g")
            .join(" ")
            .contains("expected an object"));

        assert!(is_generated_state(&json!({"minutes": 30})));
        assert!(!is_generated_state(&json!([1, 2])));
        assert!(!is_generated_state(&json!({"big": "x".repeat(20_000)})));
        assert_eq!(clamp_generated_height(None), DEFAULT_GENERATED_HEIGHT);
        assert_eq!(clamp_generated_height(Some(1.0)), MIN_GENERATED_HEIGHT);
        assert_eq!(clamp_generated_height(Some(9_999.0)), MAX_GENERATED_HEIGHT);
    }

    #[test]
    fn generated_node_uses_the_structural_validator() {
        let spec = spec_with(
            json!({"root": {"type": "Generated", "props": {
                "title": "Test", "html": "<script>alert(1)</script>", "fallback": "Text"
            }}}),
            "root",
        );
        // Structural validation accepts the markup; the sandbox DOM validator
        // (UI crate) is what rejects `<script>`.
        assert!(issues_of(&spec).is_empty());

        let missing_fallback = spec_with(
            json!({"root": {"type": "Generated", "props": {"title": "T", "html": "<p>x</p>"}}}),
            "root",
        );
        assert!(issues_of(&missing_fallback).join(" ").contains("fallback"));
    }

    #[test]
    fn row_actions_interpolate_cells() {
        let row = vec![
            "nightly-2411".to_string(),
            "Passed".to_string(),
            "1m 42s".to_string(),
        ];
        assert_eq!(
            row_action_prompt("Why did {row} fail?", &row, 3),
            "Why did nightly-2411 fail?"
        );
        assert_eq!(
            row_action_prompt("Explain row {index}", &row, 1),
            "Explain row 1"
        );
        assert_eq!(
            row_action_prompt("Duration of {row.2}?", &row, 2),
            "Duration of 1m 42s?"
        );
        assert_eq!(
            row_action_prompt("{row.9} / {other}", &row, 1),
            "{row.9} / {other}"
        );
        assert_eq!(row_action_prompt("Row {row} {index}", &[], 1), "Row  1");
        assert_eq!(
            row_action_prompt("{row.0} and {row}", &row, 1),
            "nightly-2411 and nightly-2411"
        );
    }

    #[test]
    fn sparklines_never_draw_through_a_gap() {
        let path = build_sparkline_path(&[Some(1.0), Some(2.0), Some(3.0), Some(4.0)]);
        assert_eq!(SPARKLINE_VIEWBOX, "0 0 100 24");
        assert!(path.line.starts_with("M0 "), "{}", path.line);
        assert!(path.line.ends_with("100 2"), "{}", path.line);
        assert!(path.line.contains("M0 22 L33.33 15.33"));

        let gap = build_sparkline_path(&[Some(1.0), None, Some(3.0)]);
        assert_eq!(gap.line.matches('M').count(), 2);

        let flat = build_sparkline_path(&[Some(5.0), Some(5.0), Some(5.0)]);
        assert_eq!(flat.line, "M0 12 L50 12 L100 12");

        let empty = build_sparkline_path(&[]);
        assert!(empty.line.is_empty());
        assert!(empty.area.is_empty());
        assert_eq!(empty.last, None);

        let single = build_sparkline_path(&[Some(7.0)]);
        assert_eq!(single.line, "M0 12");
        assert_eq!(single.area, "");
        assert_eq!(single.last, Some(SparklinePoint { x: 0.0, y: 12.0 }));

        let last = build_sparkline_path(&[Some(10.0), Some(4.0), Some(8.0)]);
        assert_eq!(last.last, Some(SparklinePoint { x: 100.0, y: 8.67 }));

        let area = build_sparkline_path(&[Some(1.0), Some(3.0)]);
        assert!(area.area.ends_with(" L100 24 L0 24 Z"), "{}", area.area);

        assert_eq!(
            normalize_sparkline(&[Some(1.0)]),
            None,
            "a one-point sparkline is not a sparkline"
        );
        assert_eq!(normalize_sparkline(&[None, None]), None);
        let long: Vec<Option<f64>> = (0..40).map(|index| Some(index as f64)).collect();
        assert_eq!(
            normalize_sparkline(&long).map(|points| points.len()),
            Some(MAX_SPARKLINE_POINTS)
        );
        assert_eq!(
            normalize_sparkline(&[Some(f64::NAN), Some(2.0)]),
            Some(vec![None, Some(2.0)])
        );
    }

    #[test]
    fn frame_document_is_isolated() {
        assert_eq!(FRAME_FILE, "frame.html");
        let document = build_frame_document("/* runtime-bundle */", ".cv-card { gap: 4px }");
        assert!(document.contains("<script>/* runtime-bundle */</script>"));
        assert!(!document.contains("<script src="));
        assert_eq!(document.matches("<script").count(), 1);
        assert!(document.contains("default-src 'none'"));
        assert!(document.contains("connect-src 'none'"));
        assert!(document.contains("frame-src 'none'"));
        assert!(document.contains("base-uri 'none'"));
        assert!(document.contains("script-src 'self' 'unsafe-inline'"));
        assert!(document.contains("style-src 'unsafe-inline'"));
        assert!(document.contains("<div id=\"covenant-content\"></div>"));
        assert!(document.contains("<style id=\"covenant-generated-css\"></style>"));
        assert!(document.contains(&format!("content=\"{FRAME_CSP}\"")));
        assert!(FRAME_CSP
            .split(';')
            .map(str::trim)
            .any(|directive| directive == "script-src 'self' 'unsafe-inline'"));
    }
}
