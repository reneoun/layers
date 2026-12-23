//! Small charts as inline SVG, drawn on the server. No script is needed to
//! read them; `app.js` only adds the hover and focus readout. Every label is
//! text set through maud, so names from the database are always escaped.

use maud::{Html as Markup, html};

/// Width of the line chart's drawing in SVG units; it scales to its box.
const WIDE: f64 = 640.0;
const H: f64 = 220.0;
const PAD_L: f64 = 64.0;
const PAD_R: f64 = 16.0;
const PAD_T: f64 = 26.0;
const PAD_B: f64 = 28.0;

/// One part of a whole, coloured by its categorical slot (1-based).
pub struct Part<'a> {
    pub label: &'a str,
    pub value: i64,
    /// 1-8 for a series colour, 0 for the neutral "other" grey.
    pub slot: u8,
}

fn pct(v: f64) -> String {
    format!("{:.3}%", v.clamp(0.0, 100.0))
}

/// A horizontal bar against `max`, 4px rounded at the data end and square
/// at the baseline. `label` is the accessible name.
pub fn bar(value: i64, max: i64, label: &str) -> Markup {
    let share = if max > 0 {
        value.max(0) as f64 * 100.0 / max as f64
    } else {
        0.0
    };
    html! {
        svg.hbar width="100%" height="12" role="img" aria-label=(label) {
            @if value > 0 {
                // The inner svg clips, so the square cap never shows past the bar.
                svg width=(pct(share.max(0.4))) height="12" {
                    rect.fill x="0" y="2" width="100%" height="8" rx="4" {}
                    rect.fill x="0" y="2" width="4" height="8" {}
                }
            }
        }
    }
}

/// A meter: used out of total, with a lighter track of the same hue.
pub fn meter(used: u64, total: u64, label: &str) -> Markup {
    let share = if total > 0 {
        used as f64 * 100.0 / total as f64
    } else {
        0.0
    };
    let level = if share >= 90.0 {
        "critical"
    } else if share >= 75.0 {
        "warning"
    } else {
        "ok"
    };
    html! {
        svg.meter width="100%" height="10" role="img" aria-label=(label) data-level=(level) {
            rect.track x="0" y="1" width="100%" height="8" rx="4" {}
            @if used > 0 {
                svg width=(pct(share.max(0.5))) height="10" { rect.fill x="0" y="1" width="100%" height="8" rx="4" {} }
            }
        }
    }
}

/// One whole split into parts: a 28px bar with each part's share printed
/// where it fits, and a legend. Parts at zero draw nothing.
pub fn segmented(parts: &[Part], total: i64, describe: impl Fn(i64) -> String) -> Markup {
    let sum: i64 = parts.iter().map(|p| p.value.max(0)).sum::<i64>().max(total);
    let mut x = 0.0;
    let mut blocks = Vec::new();
    for p in parts.iter().filter(|p| p.value > 0) {
        let w = p.value as f64 * 100.0 / sum.max(1) as f64;
        blocks.push((x, w, p));
        x += w;
    }
    let share = |v: i64| v as f64 * 100.0 / sum.max(1) as f64;
    html! {
        figure.segbar {
            svg width="100%" height="28" role="group" aria-label="Split of the total size" {
                @for (x, w, p) in &blocks {
                    @let tip = format!("{}: {} ({:.0}%)", p.label, describe(p.value), share(p.value));
                    svg x=(pct(*x)) width=(pct(*w)) height="28" tabindex="0" role="img" aria-label=(tip) data-tip=(tip) {
                        rect class=(format!("s{}", p.slot)) x="0" y="0" width="100%" height="28" rx="4" {}
                        @if *w >= 9.0 {
                            text x="8" y="18" class=(if p.slot == 4 { "on-light" } else { "on-dark" }) { (format!("{:.0}%", share(p.value))) }
                        }
                    }
                }
            }
            figcaption.legend {
                @for (_, _, p) in &blocks {
                    span { i class=(format!("key s{}", p.slot)) aria-hidden="true" {} (p.label) " " span.muted { (describe(p.value)) } }
                }
            }
        }
    }
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Epoch seconds as `2026-12-21 14:05` (UTC).
pub fn datetime(t: i64) -> String {
    let (y, m, d) = civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s % 3600 / 60)
}

/// Epoch seconds as `2026-12-21` (UTC).
pub fn date(t: i64) -> String {
    let (y, m, d) = civil(t.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Round tick values that cover `0..=max`: 1, 2 or 5 times a power of ten.
pub fn ticks(max: f64, want: usize) -> Vec<f64> {
    if max <= 0.0 || !max.is_finite() {
        return vec![0.0];
    }
    let raw = max / want.max(1) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let mut out = vec![];
    let mut v = 0.0;
    while v <= max + step * 0.001 {
        out.push(v);
        v += step;
    }
    if *out.last().unwrap() < max {
        out.push(v);
    }
    out
}

/// Ticks for byte values: round numbers in the unit the labels use (KB, MB...).
pub fn byte_ticks(max: f64, want: usize) -> Vec<f64> {
    let mut unit = 1.0;
    while max / unit >= 1024.0 && unit < 1024f64.powi(4) {
        unit *= 1024.0;
    }
    ticks(max / unit, want)
        .into_iter()
        .map(|t| t * unit)
        .collect()
}

/// A single-series line over time, with a wash under it, and an optional
/// projected end drawn dashed and labelled as a projection.
/// Values are bytes. `fmt` prints a value; `label` names the chart for screen readers.
pub fn line(
    points: &[(i64, i64)],
    projection: Option<(i64, i64)>,
    label: &str,
    fmt: impl Fn(i64) -> String,
) -> Markup {
    line_sized(WIDE, points, projection, label, fmt)
}

/// The same chart drawn `w` units wide. SVG text scales with the drawing,
/// so a narrow screen gets a narrower drawing instead of tiny labels.
pub fn line_sized(
    w: f64,
    points: &[(i64, i64)],
    projection: Option<(i64, i64)>,
    label: &str,
    fmt: impl Fn(i64) -> String,
) -> Markup {
    #[allow(non_snake_case)]
    let W = w;
    if points.is_empty() {
        return html! {};
    }
    let t0 = points[0].0;
    let t1 = projection
        .map_or(points.last().unwrap().0, |p| p.0)
        .max(t0 + 1);
    let top = points
        .iter()
        .map(|p| p.1)
        .chain(projection.map(|p| p.1))
        .max()
        .unwrap_or(0)
        .max(1) as f64;
    let ys = byte_ticks(top, 4);
    let ymax = *ys.last().unwrap();
    let x = |t: i64| PAD_L + (t - t0) as f64 / (t1 - t0) as f64 * (W - PAD_L - PAD_R);
    let y = |v: i64| PAD_T + (1.0 - v as f64 / ymax) * (H - PAD_T - PAD_B);
    let path: String = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            format!(
                "{}{:.1},{:.1}",
                if i == 0 { "M" } else { "L" },
                x(p.0),
                y(p.1)
            )
        })
        .collect();
    let base = y(0);
    let area = format!(
        "{path}L{:.1},{base:.1}L{:.1},{base:.1}Z",
        x(points.last().unwrap().0),
        x(t0)
    );
    let last = *points.last().unwrap();
    // Hit areas: from halfway to the previous point to halfway to the next.
    let mut hits = Vec::new();
    for (i, p) in points.iter().enumerate() {
        let left = if i == 0 {
            PAD_L
        } else {
            (x(points[i - 1].0) + x(p.0)) / 2.0
        };
        let right = if i + 1 == points.len() {
            x(p.0) + 6.0
        } else {
            (x(p.0) + x(points[i + 1].0)) / 2.0
        };
        hits.push((left, (right - left).max(2.0), p));
    }
    let x_ticks = {
        let mut v = vec![t0];
        if t1 - t0 > 2 * 86_400 {
            v.push(t0 + (t1 - t0) / 2);
        }
        v.push(t1);
        v
    };
    let span_days = t1 - t0 > 2 * 86_400;
    let when = |t: i64| if span_days { date(t) } else { datetime(t) };
    html! {
        svg.linechart viewBox=(format!("0 0 {W} {H}")) width="100%" role="img" aria-label=(label) {
            @for v in &ys {
                @let yy = PAD_T + (1.0 - v / ymax) * (H - PAD_T - PAD_B);
                line.grid x1=(PAD_L) x2=(W - PAD_R) y1=(format!("{yy:.1}")) y2=(format!("{yy:.1}")) {}
                text.tick x=(PAD_L - 6.0) y=(format!("{:.1}", yy + 4.0)) text-anchor="end" { (fmt(*v as i64)) }
            }
            line.axis x1=(PAD_L) x2=(W - PAD_R) y1=(format!("{base:.1}")) y2=(format!("{base:.1}")) {}
            @for (i, t) in x_ticks.iter().enumerate() {
                text.tick x=(format!("{:.1}", x(*t))) y=(H - 8.0)
                    text-anchor=(if i == 0 { "start" } else if i + 1 == x_ticks.len() { "end" } else { "middle" }) { (when(*t)) }
            }
            path.area d=(area) {}
            path.series d=(path) {}
            @if let Some((pt, pv)) = projection {
                line.projection x1=(format!("{:.1}", x(last.0))) y1=(format!("{:.1}", y(last.1)))
                    x2=(format!("{:.1}", x(pt))) y2=(format!("{:.1}", y(pv))) {}
                // Above the plot, right-aligned, so it never crosses the line.
                text.proj x=(format!("{:.1}", W - PAD_R)) y="14" text-anchor="end" {
                    "projection (dashed): " (fmt(pv)) " on " (date(pt))
                }
            }
            line.crosshair x1="0" x2="0" y1=(PAD_T) y2=(format!("{base:.1}")) {}
            circle.end cx=(format!("{:.1}", x(last.0))) cy=(format!("{:.1}", y(last.1))) r="4" {}
            @for (left, width, p) in &hits {
                @let tip = format!("{} · {} UTC", fmt(p.1), datetime(p.0));
                rect.hit x=(format!("{left:.1}")) y=(PAD_T) width=(format!("{width:.1}")) height=(format!("{:.1}", base - PAD_T))
                    tabindex="0" data-tip=(tip) data-x=(format!("{:.1}", x(p.0))) aria-label=(tip) {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_escaped() {
        let evil = "<script>alert(1)</script>\"'&";
        let out = bar(5, 10, evil).into_string();
        assert!(!out.contains("<script>"), "{out}");
        assert!(out.contains("&lt;script&gt;"), "{out}");
        let parts = [
            Part {
                label: evil,
                value: 3,
                slot: 1,
            },
            Part {
                label: "x",
                value: 0,
                slot: 2,
            },
        ];
        let out = segmented(&parts, 3, |v| v.to_string()).into_string();
        assert!(!out.contains("<script>") && out.contains("&quot;"), "{out}");
        assert!(
            !out.contains("class=\"s2\""),
            "a zero part draws nothing: {out}"
        );
        let out = line(&[(0, 1), (3600, 2)], None, evil, |v| format!("<b>{v}")).into_string();
        assert!(!out.contains("<script>") && !out.contains("<b>"), "{out}");
        let out = meter(1, 2, evil).into_string();
        assert!(!out.contains("<script>"));
    }

    #[test]
    fn bars_and_meters_scale() {
        assert!(
            bar(50, 100, "x")
                .into_string()
                .contains("width=\"50.000%\"")
        );
        assert!(
            !bar(0, 100, "x").into_string().contains("rect"),
            "zero draws no bar"
        );
        assert!(bar(5, 0, "x").into_string().contains("0.400%"));
        let m = meter(95, 100, "x").into_string();
        assert!(
            m.contains("data-level=\"critical\"") && m.contains("95.000%"),
            "{m}"
        );
        assert!(
            meter(10, 100, "x")
                .into_string()
                .contains("data-level=\"ok\"")
        );
    }

    #[test]
    fn segmented_prints_shares_that_fit() {
        let parts = [
            Part {
                label: "a",
                value: 90,
                slot: 1,
            },
            Part {
                label: "b",
                value: 5,
                slot: 2,
            },
            Part {
                label: "c",
                value: 5,
                slot: 0,
            },
        ];
        let out = segmented(&parts, 100, |v| v.to_string()).into_string();
        assert!(out.contains(">90%<"), "{out}");
        assert!(!out.contains(">5%<"), "too narrow for a label: {out}");
        assert!(out.contains("b: 5 (5%)"), "tooltip carries it: {out}");
    }

    #[test]
    fn dates_and_ticks() {
        assert_eq!(datetime(0), "1970-01-01 00:00");
        assert_eq!(datetime(1_766_325_900), "2025-12-21 14:05");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(ticks(0.0, 4), vec![0.0]);
        assert_eq!(ticks(100.0, 4), vec![0.0, 25.0, 50.0, 75.0, 100.0]);
        let t = ticks(1234.0, 4);
        assert!(*t.last().unwrap() >= 1234.0 && t.len() <= 6, "{t:?}");
        let mb = 1024.0 * 1024.0;
        assert_eq!(
            byte_ticks(19.0 * mb, 4),
            vec![0.0, 5.0 * mb, 10.0 * mb, 15.0 * mb, 20.0 * mb]
        );
        assert_eq!(byte_ticks(100.0, 4), vec![0.0, 25.0, 50.0, 75.0, 100.0]);
    }

    #[test]
    fn line_draws_projection_only_when_given() {
        let pts: Vec<(i64, i64)> = (0..4).map(|i| (i * 3600, 100 + i)).collect();
        let plain = line(&pts, None, "t", |v| v.to_string()).into_string();
        assert!(!plain.contains("projection"));
        assert_eq!(plain.matches("class=\"hit\"").count(), 4);
        let proj = line(&pts, Some((10 * 3600, 200)), "t", |v| v.to_string()).into_string();
        assert!(
            proj.contains("class=\"projection\"") && proj.contains("projection (dashed): 200"),
            "{proj}"
        );
        assert!(
            line(&[], None, "t", |v| v.to_string())
                .into_string()
                .is_empty()
        );
    }
}
