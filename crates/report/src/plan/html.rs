//! The report of a plan as one page without scripts or external files.

use std::fmt::Write;

use netweevil_scenario::charts::Chart;
use netweevil_scenario::compare::{
    Difference, DifferenceItem, Indicator, IndicatorValue, ItemState,
};
use serde_json::{Map, Value};

use super::table::{extent, positions, state_name};
use super::{PlanResult, ScenarioResult};
use crate::{code_html, escape_html, push_definition};

/// Scenarios with a colour of their own in a chart. More than these stay in
/// the tables.
const SERIES: usize = 8;
const CHART_ROWS: usize = 16;
const LISTED_ITEMS: usize = 20;
const MAP_WIDTH: f64 = 420.0;
const MAP_HEIGHT: f64 = 320.0;

const STYLE: &str = r#"
:root{color-scheme:light dark;--ink:#16232e;--muted:#55636f;--rule:#dde3e8;--paper:#fff;--code:#f3f5f7;
--up:#ec4647;--down:#257de0;--s0:#257de0;--s1:#f47230;--s2:#00b894;--s3:#f2a600;--s4:#ee7fac;--s5:#008a17;--s6:#6a4ce2;--s7:#ec4647;
font-family:ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;font-size:15px;line-height:1.5;}
@media (prefers-color-scheme:dark){:root{--ink:#e6ebef;--muted:#a3b0bb;--rule:#34414c;--paper:#12191f;--code:#1d262e;
--up:#eb6263;--down:#338ced;--s0:#338ced;--s1:#e76624;--s2:#00a888;--s3:#d28e05;--s4:#e24d8b;--s5:#0aac23;--s6:#9887ef;--s7:#eb6263;}}
body{margin:0;background:var(--paper);color:var(--ink);}
main{max-width:1040px;margin:0 auto;padding:32px 20px 56px;}
h1{font-size:24px;margin:0 0 4px;}h2{font-size:19px;margin:0 0 12px;}h3{font-size:15px;margin:24px 0 8px;}
section{border-top:1px solid var(--rule);padding:20px 0 8px;margin-top:20px;}
p{margin:0 0 12px;max-width:70ch;}.note,figcaption,small{color:var(--muted);}small{font-size:13px;}
dl{display:grid;grid-template-columns:max-content 1fr;gap:6px 20px;margin:0;}dt{color:var(--muted);}dd{margin:0;overflow-wrap:anywhere;}
ul{margin:0 0 12px;padding-left:20px;}
code,pre{font-family:ui-monospace,"SFMono-Regular",Menlo,Consolas,monospace;font-size:13px;background:var(--code);border-radius:3px;}
code{padding:.1em .3em;}pre{padding:12px;overflow:auto;max-height:360px;}
.scroll{overflow-x:auto;margin-bottom:8px;}table{border-collapse:collapse;font-size:14px;}
th,td{text-align:left;padding:6px 16px 6px 0;border-bottom:1px solid var(--rule);vertical-align:top;}
th.n{white-space:normal;max-width:190px;}th{color:var(--muted);font-weight:500;}.n{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap;}
figure{margin:0;}.maps{display:flex;flex-wrap:wrap;gap:24px;}svg{max-width:100%;height:auto;display:block;}
svg text{fill:var(--muted);font-size:12px;}.key{display:flex;flex-wrap:wrap;gap:4px 16px;margin:0 0 8px;font-size:13px;color:var(--muted);}
.key i{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:6px;}
"#;

/// The page for one or more analyses of a plan.
pub fn render_plan_html(results: &[PlanResult]) -> String {
    let mut html = String::new();
    let plan = results.first().map(|result| &result.plan);
    let title = plan.map_or("Plan", |plan| plan.label.as_deref().unwrap_or(&plan.id));
    let title = escape_html(title);
    let _ = write!(
        html,
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>Plan report: {title}</title><style>{STYLE}</style></head><body><main>\
         <h1>{title}</h1><p class=\"note\">Comparison of scenarios with a baseline.</p>"
    );
    if let Some(result) = results.first() {
        html.push_str("<section><h2>Scenarios</h2><dl>");
        let first = std::iter::once(&result.baseline).chain(&result.scenarios);
        for scenario in first {
            let version = scenario.scenario["version"].as_u64();
            let version = version.map_or(String::new(), |version| format!(", version {version}"));
            push_definition(
                &mut html,
                scenario.title(),
                &format!("{}{version}", code_html(&scenario.id)),
            );
        }
        html.push_str("</dl></section>");
    }
    for result in results {
        analysis(&mut html, result);
    }
    if let Some(result) = results.first() {
        rerun(&mut html, result, results);
    }
    html.push_str("</main></body></html>\n");
    html
}

fn analysis(html: &mut String, result: &PlanResult) {
    let plan = &result.plan;
    let endpoint = match plan.analysis_label {
        Some(_) => format!(" <small>{}</small>", code_html(&plan.analysis)),
        None => String::new(),
    };
    let _ = write!(
        html,
        "<section><h2>Analysis: {}{endpoint}</h2>",
        escape_html(plan.analysis_title())
    );
    for scenario in result.scenarios.iter().filter(|s| s.status >= 400) {
        let error = scenario.error.as_ref();
        let message = error
            .and_then(|error| error["error"].as_str())
            .unwrap_or("no result");
        let _ = write!(
            html,
            "<p><strong>{}</strong> has no result: {}</p>",
            escape_html(scenario.title()),
            escape_html(message)
        );
    }
    if !result.indicators.is_empty() {
        indicator_table(html, result);
    }
    if !result.spread.is_empty() {
        spread_table(html, result);
    }
    for chart in &result.charts {
        if chart.kind == "bar" {
            bars(html, chart, result);
        } else {
            columns(html, chart, result);
        }
    }
    maps(html, result);
    for scenario in &result.scenarios {
        for (list, found) in scenario.lists() {
            items(html, scenario, list, found);
        }
    }
    for scenario in &result.scenarios {
        facts(html, scenario);
    }
    html.push_str("</section>");
}

/// A number with a fitting count of decimals.
fn number(value: f64) -> String {
    let size = value.abs();
    let decimals = match size {
        _ if size >= 100.0 || value.fract() == 0.0 => 0,
        _ if size >= 1.0 => 1,
        _ => 3,
    };
    let text = format!("{size:.decimals$}");
    let (whole, rest) = text.split_once('.').unwrap_or((&text, ""));
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if !rest.is_empty() {
        grouped.push('.');
        grouped.push_str(rest);
    }
    if value < 0.0 && text.bytes().any(|digit| (b'1'..=b'9').contains(&digit)) {
        grouped.insert(0, '\u{2212}');
    }
    grouped
}

fn signed(value: f64) -> String {
    let text = number(value);
    if value > 0.0 {
        format!("+{text}")
    } else {
        text
    }
}

fn verdict(indicator: &Indicator, value: &IndicatorValue) -> &'static str {
    match (indicator.better.as_str(), value.change) {
        ("lower", Some(change)) if change < 0.0 => ", better",
        ("lower", Some(change)) if change > 0.0 => ", worse",
        ("higher", Some(change)) if change > 0.0 => ", better",
        ("higher", Some(change)) if change < 0.0 => ", worse",
        _ => "",
    }
}

/// `people_within_900_s` as words.
fn words(name: &str) -> String {
    escape_html(&name.replace('_', " "))
}

/// The title of an indicator in words, without the unit that its name ends
/// with: the unit has a place of its own.
fn indicator_words(title: &str, unit: &str) -> String {
    let (name, rest) = title.split_once(", ").unwrap_or((title, ""));
    let name = match name
        .strip_suffix(unit)
        .and_then(|name| name.strip_suffix('_'))
    {
        Some(short) if !unit.is_empty() => short,
        _ => name,
    };
    let separator = if rest.is_empty() { "" } else { ", " };
    format!("{name}{separator}{rest}").replace('_', " ")
}

fn scenario_title<'a>(result: &'a PlanResult, id: &'a str) -> &'a str {
    let found = result.scenarios.iter().find(|scenario| scenario.id == id);
    found.map_or(id, ScenarioResult::title)
}

fn indicator_table(html: &mut String, result: &PlanResult) {
    html.push_str(
        "<h3>Indicators</h3><div class=\"scroll\"><table><thead><tr><th>Indicator</th>\
         <th class=\"n\">Baseline</th>",
    );
    for scenario in &result.scenarios {
        let _ = write!(
            html,
            "<th class=\"n\">{}</th>",
            escape_html(scenario.title())
        );
    }
    html.push_str("</tr></thead><tbody>");
    let cell = |value: Option<f64>| value.map_or_else(|| "\u{2013}".into(), number);
    for indicator in &result.indicators {
        let unit = if indicator.unit.is_empty() {
            String::new()
        } else {
            format!(" <small>{}</small>", escape_html(&indicator.unit))
        };
        let _ = write!(
            html,
            "<tr><td>{}{unit}</td><td class=\"n\">{}</td>",
            escape_html(&indicator_words(&indicator.title(), &indicator.unit)),
            cell(indicator.baseline)
        );
        for value in &indicator.values {
            let change = value.change.filter(|change| *change != 0.0).map(|change| {
                let percent = value.change_percent;
                let percent = percent.map_or(String::new(), |p| format!(" ({} %)", signed(p)));
                format!(
                    "<br><small>{}{percent}{}</small>",
                    signed(change),
                    verdict(indicator, value)
                )
            });
            let _ = write!(
                html,
                "<td class=\"n\">{}{}</td>",
                cell(value.value),
                change.unwrap_or_default()
            );
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table></div>");
    html.push_str(
        "<p class=\"note\">The change of a mean counts the items that both results have.</p>",
    );
}

/// Horizontal bars from a common zero: one group for each indicator, one bar
/// for each scenario.
fn bars(html: &mut String, chart: &Chart, result: &PlanResult) {
    let series = &chart.series[..chart.series.len().min(SERIES)];
    let rows = (0..chart.axis.len())
        .filter(|&row| {
            series
                .iter()
                .any(|one| one.values[row].is_some_and(|v| v != 0.0))
        })
        .take(CHART_ROWS)
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return;
    }
    let values = |row: usize| series.iter().filter_map(move |one| one.values[row]);
    let largest = rows
        .iter()
        .flat_map(|&row| values(row))
        .fold(0.0_f64, |a, b| a.max(b.abs()));
    const LABELS: f64 = 290.0;
    const BAR: f64 = 12.0;
    // Half the width for each sign, or all of it when there is one sign.
    let signs = rows.iter().flat_map(|&row| values(row));
    let (negative, positive) = signs.fold((false, false), |(below, above), value| {
        (below || value < 0.0, above || value > 0.0)
    });
    let one_sign = if negative && positive { 270.0 } else { 540.0 };
    let width = LABELS + 540.0;
    let group = series.len() as f64 * (BAR + 2.0) + 12.0;
    let height = rows.len() as f64 * group + 8.0;
    let zero = if negative { LABELS + one_sign } else { LABELS };
    let _ = write!(html, "<h3>{}</h3>", escape_html(&chart.title));
    legend(
        html,
        series
            .iter()
            .map(|one| scenario_title(result, &one.scenario)),
    );
    let _ = write!(
        html,
        "<figure><svg viewBox=\"0 0 {:.0} {height:.0}\" width=\"{:.0}\" role=\"img\" aria-label=\"{}\">",
        width,
        width,
        escape_attribute(&chart.title)
    );
    for (index, &row) in rows.iter().enumerate() {
        let top = index as f64 * group + 8.0;
        let found = result
            .indicators
            .iter()
            .find(|one| one.title() == chart.axis[row]);
        let unit = found.map_or("", |one| one.unit.as_str());
        let mut label = indicator_words(&chart.axis[row], unit);
        if label.chars().count() > 44 {
            label = label.chars().take(43).collect::<String>() + "\u{2026}";
        }
        let middle = top + (group - 12.0) / 2.0 + 4.0;
        let _ = write!(
            html,
            "<text x=\"0\" y=\"{middle:.1}\">{}</text>",
            escape_html(&label)
        );
        for (slot, one) in series.iter().enumerate() {
            let Some(value) = one.values[row] else {
                continue;
            };
            // The number beside the bar needs room inside the picture.
            let length = value.abs() / largest * (one_sign - 64.0);
            let y = top + slot as f64 * (BAR + 2.0);
            let side = if value < 0.0 { -1.0 } else { 1.0 };
            let end = zero + side * length;
            let radius = side * length.min(4.0);
            let anchor = if value < 0.0 { "end" } else { "start" };
            let _ = write!(
                html,
                "<path fill=\"var(--s{slot})\" d=\"M{zero:.1} {y:.1}H{:.1}Q{end:.1} {y:.1} {end:.1} {:.1}V{:.1}Q{end:.1} {:.1} {:.1} {:.1}H{zero:.1}Z\"><title>{}: {} %</title></path>\
                 <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"{anchor}\">{} %</text>",
                end - radius,
                y + radius.abs(),
                y + BAR - radius.abs(),
                y + BAR,
                end - radius,
                y + BAR,
                escape_html(scenario_title(result, &one.scenario)),
                signed(value),
                end + side * 6.0,
                y + BAR - 2.0,
                signed(value)
            );
        }
    }
    let _ = write!(
        html,
        "<line x1=\"{zero}\" x2=\"{zero}\" y1=\"0\" y2=\"{height:.0}\" stroke=\"var(--muted)\"/></svg></figure>"
    );
    if chart.series.len() > SERIES || chart.axis.len() > rows.len() {
        let _ = write!(
            html,
            "<p class=\"note\">Shown are {} of {} indicators and {} of {} scenarios: those with a change, in the order of the table.</p>",
            rows.len(),
            chart.axis.len(),
            series.len(),
            chart.series.len()
        );
    }
}

/// A histogram for each scenario, on one scale.
fn columns(html: &mut String, chart: &Chart, result: &PlanResult) {
    let shown = chart.series.iter().take(SERIES);
    let largest = shown
        .clone()
        .flat_map(|one| one.values.iter().flatten())
        .fold(0.0_f64, |a, b| a.max(*b));
    if largest == 0.0 || chart.axis.len() < 3 {
        return;
    }
    let _ = write!(
        html,
        "<h3>{}</h3><div class=\"maps\">",
        escape_html(&chart.title.replace('_', " "))
    );
    const WIDTH: f64 = 300.0;
    const HEIGHT: f64 = 120.0;
    for one in shown {
        let slot = WIDTH / one.values.len() as f64;
        let title = escape_html(scenario_title(result, &one.scenario));
        let _ = write!(
            html,
            "<figure><figcaption>{title}</figcaption><svg viewBox=\"0 0 {WIDTH} {:.0}\" width=\"{WIDTH}\" role=\"img\" aria-label=\"{}\">",
            HEIGHT + 34.0,
            escape_attribute(&one.scenario)
        );
        for (bin, count) in one.values.iter().enumerate() {
            let count = count.unwrap_or(0.0);
            if count == 0.0 {
                continue;
            }
            let height = (count / largest * (HEIGHT - 16.0)).max(1.0);
            let (from, to) = (&chart.axis[bin], &chart.axis[bin + 1]);
            let _ = write!(
                html,
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{height:.1}\" fill=\"var(--s0)\"><title>{from} to {to} {}: {} items</title></rect>",
                bin as f64 * slot + 1.0,
                HEIGHT - height,
                slot - 2.0,
                escape_html(&chart.unit),
                number(count)
            );
            if count == largest {
                let _ = write!(
                    html,
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{}</text>",
                    (bin as f64 + 0.5) * slot,
                    HEIGHT - height - 4.0,
                    number(count)
                );
            }
        }
        let last = chart.axis.last().map_or("", String::as_str);
        let _ = write!(
            html,
            "<line x1=\"0\" x2=\"{WIDTH}\" y1=\"{HEIGHT}\" y2=\"{HEIGHT}\" stroke=\"var(--muted)\"/>\
             <text x=\"0\" y=\"{y}\">{}</text><text x=\"{:.0}\" y=\"{y}\" text-anchor=\"middle\">0 {}</text>\
             <text x=\"{WIDTH}\" y=\"{y}\" text-anchor=\"end\">{last}</text></svg></figure>",
            chart.axis[0].replace('-', "\u{2212}"),
            WIDTH / 2.0,
            escape_html(&chart.unit),
            y = HEIGHT + 16.0
        );
    }
    html.push_str("</div><p class=\"note\">Items without a change are left out.</p>");
}

fn legend<'a>(html: &mut String, names: impl Iterator<Item = &'a str>) {
    let names = names.collect::<Vec<_>>();
    if names.len() < 2 {
        return;
    }
    html.push_str("<div class=\"key\">");
    for (slot, name) in names.iter().enumerate() {
        let _ = write!(
            html,
            "<span><i style=\"background:var(--s{slot})\"></i>{}</span>",
            escape_html(name)
        );
    }
    html.push_str("</div>");
}

/// The change of the first value of an item.
fn first_change(item: &DifferenceItem, measure: &str) -> Option<f64> {
    item.change.get(measure).and_then(Value::as_f64)
}

/// A map for each scenario, on one extent.
fn maps(html: &mut String, result: &PlanResult) {
    let all = result
        .scenarios
        .iter()
        .flat_map(|scenario| scenario.lists().flat_map(|(_, found)| &found.items))
        .flat_map(|item| item.geometry.iter().chain(&item.baseline_geometry));
    let Some(bounds) = extent(all) else {
        return;
    };
    // Equal metres on both axes.
    let shrink = ((bounds.min_y + bounds.max_y) / 2.0).to_radians().cos();
    // At least some hundred metres, also for one point.
    let width = ((bounds.max_x - bounds.min_x) * shrink).max(4e-3);
    let height = (bounds.max_y - bounds.min_y).max(4e-3);
    let scale = ((MAP_WIDTH - 24.0) / width).min((MAP_HEIGHT - 48.0) / height);
    let left = (MAP_WIDTH - width * scale) / 2.0;
    let top = (MAP_HEIGHT - 24.0 - height * scale) / 2.0;
    let project = |[lon, lat]: [f64; 2]| {
        // Measured from the centre, so that a small extent is in the middle.
        let x = (lon - (bounds.min_x + bounds.max_x) / 2.0) * shrink;
        let y = (bounds.min_y + bounds.max_y) / 2.0 - lat;
        (
            left + (width / 2.0 + x) * scale,
            top + (height / 2.0 + y) * scale,
        )
    };
    let metres = 111_320.0 / scale;
    html.push_str(
        "<h3>Difference maps</h3><div class=\"key\">\
         <span><i style=\"background:var(--up)\"></i>Higher than the baseline, or lost (dashed)</span>\
         <span><i style=\"background:var(--down)\"></i>Lower than the baseline, or gained (dashed)</span>\
         <span><i style=\"background:var(--muted)\"></i>Other change, or the place on the baseline (thin)</span></div>\
         <div class=\"maps\">",
    );
    let lists = result.scenarios.iter().flat_map(|scenario| {
        let lists = scenario.lists();
        lists.map(move |(list, found)| (scenario, list, found))
    });
    for (scenario, list, found) in lists {
        if found.items.iter().all(|item| item.geometry.is_none()) {
            continue;
        }
        let largest = found
            .items
            .iter()
            .filter_map(|item| first_change(item, &found.measure))
            .fold(0.0_f64, |a, b| a.max(b.abs()));
        let title = list_title(scenario, list);
        let _ = write!(
            html,
            "<figure><figcaption>{title}: {} changed, {} gained, {} lost</figcaption>\
             <svg viewBox=\"0 0 {MAP_WIDTH} {MAP_HEIGHT}\" width=\"{MAP_WIDTH}\" role=\"img\" aria-label=\"Difference map\">",
            found.changed, found.gained, found.lost
        );
        let before = found
            .items
            .iter()
            .filter_map(|item| item.baseline_geometry.as_ref());
        for geometry in before {
            shape(html, geometry, &project, "var(--muted)", 1.0, false, "");
        }
        // The largest changes are first in the list and on top in the map.
        for item in found.items.iter().rev() {
            let Some(geometry) = &item.geometry else {
                continue;
            };
            let change = first_change(item, &found.measure);
            let (colour, dashed) = match item.state {
                ItemState::Lost => ("var(--up)", true),
                ItemState::Gained => ("var(--down)", true),
                ItemState::Changed => match change {
                    Some(change) if change > 0.0 => ("var(--up)", false),
                    Some(change) if change < 0.0 => ("var(--down)", false),
                    _ => ("var(--muted)", false),
                },
            };
            let size = change
                .filter(|_| largest > 0.0)
                .map_or(1.0, |c| c.abs() / largest);
            let mut tip = key_text(&item.key);
            let _ = match change {
                Some(change) => write!(tip, ": {} {}", signed(change), words(&found.measure)),
                None => write!(tip, ": {}", state_name(item.state)),
            };
            shape(
                html,
                geometry,
                &project,
                colour,
                1.5 + 3.0 * size,
                dashed,
                &tip,
            );
        }
        // A bar of a round length.
        let target = metres * 120.0;
        let power = 10_f64.powf(target.log10().floor());
        let step = [5.0, 2.0, 1.0]
            .into_iter()
            .find(|step| step * power <= target);
        let length = step.unwrap_or(1.0) * power;
        let label = if length >= 1000.0 {
            format!("{} km", number(length / 1000.0))
        } else {
            format!("{} m", number(length))
        };
        let (from, to, y) = (12.0, 12.0 + length / metres, MAP_HEIGHT - 10.0);
        let _ = write!(
            html,
            "<path d=\"M{from} {y}H{to:.1}\" stroke=\"var(--muted)\" stroke-width=\"2\"/>\
             <text x=\"{:.1}\" y=\"{:.1}\">{label}</text></svg></figure>",
            to + 8.0,
            y + 4.0
        );
    }
    html.push_str(
        "</div><p class=\"note\">North is up. Wide lines and large dots are large changes.</p>",
    );
}

fn shape(
    html: &mut String,
    geometry: &Value,
    project: &dyn Fn([f64; 2]) -> (f64, f64),
    colour: &str,
    width: f64,
    dashed: bool,
    tip: &str,
) {
    let kind = geometry["type"].as_str().unwrap_or("");
    let dash = if dashed {
        " stroke-dasharray=\"5 4\""
    } else {
        ""
    };
    let tip = if tip.is_empty() {
        String::new()
    } else {
        format!("<title>{tip}</title>")
    };
    if kind.ends_with("Point") {
        positions(geometry, &mut |point| {
            let (x, y) = project(point);
            let fill = if dashed { "var(--paper)" } else { colour };
            let _ = write!(
                html,
                "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{:.1}\" fill=\"{fill}\" stroke=\"{}\" stroke-width=\"2\"{dash}>{tip}</circle>",
                3.0 + width,
                if dashed { colour } else { "var(--paper)" }
            );
        });
        return;
    }
    let mut path = String::new();
    lines(&geometry["coordinates"], &mut |line| {
        for (index, point) in line.iter().enumerate() {
            let (x, y) = project(*point);
            let _ = write!(path, "{}{x:.1} {y:.1}", if index == 0 { 'M' } else { 'L' });
        }
    });
    // A wide outline would hide a small or ragged area.
    let (fill, width) = if kind.ends_with("Polygon") {
        let fill = format!("fill=\"{colour}\" fill-opacity=\".3\" fill-rule=\"evenodd\"");
        (fill, 1.0)
    } else {
        ("fill=\"none\"".into(), width)
    };
    let _ = write!(
        html,
        "<path d=\"{path}\" {fill} stroke=\"{colour}\" stroke-width=\"{width:.1}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"{dash}>{tip}</path>"
    );
}

/// Calls `visit` for each list of positions.
fn lines(coordinates: &Value, visit: &mut dyn FnMut(&[[f64; 2]])) {
    let Some(list) = coordinates.as_array() else {
        return;
    };
    let is_line = list
        .first()
        .and_then(Value::as_array)
        .is_some_and(|point| point.first().is_some_and(Value::is_number));
    if is_line {
        let point = |point: &Value| Some([point[0].as_f64()?, point[1].as_f64()?]);
        visit(&list.iter().filter_map(point).collect::<Vec<_>>());
    } else {
        list.iter().for_each(|part| lines(part, visit));
    }
}

fn key_text(key: &Map<String, Value>) -> String {
    let parts = key.values().map(|value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    });
    escape_html(&parts.collect::<Vec<_>>().join(", "))
}

/// The title of a scenario, and of its links for the second list.
fn list_title(scenario: &ScenarioResult, list: &str) -> String {
    let title = escape_html(scenario.title());
    if list == "edges" {
        format!("{title}, links")
    } else {
        title
    }
}

/// The indicators of a simulation over several seeds: the mean change, its
/// 95 % interval and the paired test.
fn spread_table(html: &mut String, result: &PlanResult) {
    let seeds = result.spread.first().map_or(0, |spread| spread.seeds);
    let _ = write!(
        html,
        "<h3>Spread over {seeds} seeds</h3><div class=\"scroll\"><table><thead><tr><th>Indicator</th>\
         <th>Scenario</th><th class=\"n\">Mean change</th><th class=\"n\">95 % interval</th>\
         <th class=\"n\">p</th><th>Significant</th></tr></thead><tbody>"
    );
    for spread in &result.spread {
        for value in &spread.values {
            let test = &value.change;
            let unit = if spread.unit.is_empty() {
                String::new()
            } else {
                format!(" <small>{}</small>", escape_html(&spread.unit))
            };
            let _ = write!(
                html,
                "<tr><td>{}{unit}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{} to {}</td>\
                 <td class=\"n\">{}</td><td>{}</td></tr>",
                escape_html(&indicator_words(&spread.name, &spread.unit)),
                escape_html(scenario_title(result, &value.scenario)),
                signed(test.mean),
                signed(test.low_95),
                signed(test.high_95),
                number(test.p_value),
                if test.significant { "yes" } else { "no" }
            );
        }
    }
    html.push_str("</tbody></table></div>");
    html.push_str(
        "<p class=\"note\">Each seed of a scenario is compared with the same seed of the baseline \
         (paired t test). Significant: p below 0.05.</p>",
    );
}

fn items(html: &mut String, scenario: &ScenarioResult, list: &str, found: &Difference) {
    if found.items.is_empty() {
        return;
    }
    let shown = &found.items[..found.items.len().min(LISTED_ITEMS)];
    let all = found.items.len() + found.items_omitted;
    let _ = write!(
        html,
        "<h3>Largest differences: {}</h3><div class=\"scroll\"><table><thead><tr><th>Item</th><th>State</th>\
         <th class=\"n\">Baseline</th><th class=\"n\">Scenario</th><th class=\"n\">Change</th></tr></thead><tbody>",
        list_title(scenario, list)
    );
    let cell = |values: &Map<String, Value>, format: fn(f64) -> String| {
        let value = values.get(&found.measure).and_then(Value::as_f64);
        value.map_or_else(|| "\u{2013}".into(), format)
    };
    for item in shown {
        let _ = write!(
            html,
            "<tr><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
            key_text(&item.key),
            state_name(item.state),
            cell(&item.baseline, number),
            cell(&item.scenario, number),
            cell(&item.change, signed)
        );
    }
    let _ = write!(
        html,
        "</tbody></table></div><p class=\"note\">Values: {}. Listed are {} of {all} items that differ.</p>",
        words(&found.measure),
        shown.len()
    );
}

/// What the scenario changed, and what went wrong.
fn facts(html: &mut String, scenario: &ScenarioResult) {
    let info = &scenario.scenario;
    let mut lines = Vec::new();
    for change in info["changes"].as_array().into_iter().flatten() {
        let mut line = code_html(change["change"].as_str().unwrap_or(""));
        let _ = write!(line, " {}", words(change["kind"].as_str().unwrap_or("")));
        for (member, unit) in [("edges", "edges"), ("turns", "turns"), ("items", "items")] {
            if let Some(count) = change[member].as_f64().filter(|count| *count > 0.0) {
                let _ = write!(line, ", {} {unit}", number(count));
            }
        }
        lines.push(line);
    }
    for conflict in info["conflicts"].as_array().into_iter().flatten() {
        let text = |name: &str| code_html(conflict[name].as_str().unwrap_or(""));
        lines.push(format!(
            "Conflict: {} wins over {} on {}",
            text("winner"),
            text("loser"),
            text("property")
        ));
    }
    for (member, label) in [
        ("warnings", "Warning"),
        ("inactive", "Not active at the time of the request"),
        ("not_applicable", "Does not count for this analysis"),
    ] {
        for entry in info[member].as_array().into_iter().flatten() {
            lines.push(format!(
                "{label}: {}",
                escape_html(entry.as_str().unwrap_or(""))
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    let _ = write!(
        html,
        "<h3>Changes: {}</h3><ul><li>{}</li></ul>",
        escape_html(scenario.title()),
        lines.join("</li><li>")
    );
}

fn rerun(html: &mut String, result: &PlanResult, results: &[PlanResult]) {
    let base = &result.rerun["base"];
    html.push_str("<section><h2>Run it again</h2><dl>");
    for (member, label) in [
        ("software", "Software"),
        ("dataset_id", "Dataset"),
        ("topology", "Topology bundle"),
        ("traffic_set", "Traffic set"),
    ] {
        if let Some(text) = base[member].as_str().filter(|text| !text.is_empty()) {
            push_definition(html, label, &code_html(text));
        }
    }
    for (profile, compiled) in base["profiles"].as_object().into_iter().flatten() {
        let compiled = compiled.as_str().unwrap_or("");
        push_definition(html, &format!("Profile {profile}"), &code_html(compiled));
    }
    html.push_str("</dl><p>Each block is a body of <code>POST /v1/plans/run</code>.</p>");
    for result in results {
        let mut body = result.rerun.clone();
        if let Some(body) = body.as_object_mut() {
            body.remove("base");
            let text = serde_json::to_string_pretty(&body).unwrap_or_default();
            let _ = write!(
                html,
                "<details><summary>{}</summary><pre>{}</pre></details>",
                escape_html(&result.plan.analysis),
                escape_html(&text)
            );
        }
    }
    html.push_str("</section>");
}

fn escape_attribute(text: &str) -> String {
    escape_html(text).replace('"', "&quot;")
}
