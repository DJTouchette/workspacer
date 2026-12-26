//! A small area graph of one 0–100% metric over a fixed stretch of time: a
//! filled line, a baseline, and a dot on the newest reading. The scale never
//! stretches to fit, so two graphs side by side compare; where a reading is
//! unknown the line stops instead of dropping to zero.
use super::*;
use gpui::{Bounds, Pixels, canvas, linear_color_stop, linear_gradient, point};

const STROKE: f32 = 1.5;
const DOT: f32 = 5.;

/// One reading: when, as a share of the width, and how much, as a share of
/// the height. Both 0 to 1.
type Mark = (f32, f32);

/// The readings that belong on one line: split at each unknown and at each
/// silence longer than `gap` (ms), placed in the `span` ms before the last.
fn runs(readings: &[(i64, Option<f64>)], span: i64, gap: i64) -> Vec<Vec<Mark>> {
    let Some(&(end, _)) = readings.last() else {
        return Vec::new();
    };
    let mut runs: Vec<Vec<Mark>> = Vec::new();
    let mut before = None;
    for &(at, value) in readings {
        let Some(value) = value else {
            before = None;
            continue;
        };
        let x = 1. - (end - at) as f32 / span.max(1) as f32;
        if x < 0. {
            continue;
        }
        if before.is_none_or(|before| at - before > gap) {
            runs.push(Vec::new());
        }
        before = Some(at);
        if let Some(run) = runs.last_mut() {
            run.push((x, (value / 100.).clamp(0., 1.) as f32));
        }
    }
    runs
}

/// Each mark's slope for a curve that passes through every reading and
/// never swings past one (Fritsch–Carlson), so no peak is invented.
fn slopes(run: &[Mark]) -> Vec<f32> {
    let secants: Vec<f32> = run
        .windows(2)
        .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0).max(f32::EPSILON))
        .collect();
    (0..run.len())
        .map(|ix| {
            let before = ix.checked_sub(1).and_then(|ix| secants.get(ix));
            match (before, secants.get(ix)) {
                (Some(a), Some(b)) if a * b <= 0. => 0.,
                (Some(a), Some(b)) => 2. * a * b / (a + b),
                (Some(only), None) | (None, Some(only)) => *only,
                (None, None) => 0.,
            }
        })
        .collect()
}

/// The graph of `readings` (time in ms, percent), oldest first. It fills the
/// width it is given.
pub(in crate::ui) fn sparkline(
    readings: Vec<(i64, Option<f64>)>,
    span: i64,
    gap: i64,
    height: f32,
    color: u32,
    p: Palette,
) -> impl IntoElement {
    let runs = runs(&readings, span, gap);
    let newest = readings.last().is_some_and(|(_, value)| value.is_some());
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint(bounds, &runs, newest, color, p, window),
    )
    .w_full()
    .h(px(height))
}

fn paint(
    bounds: Bounds<Pixels>,
    runs: &[Vec<Mark>],
    newest: bool,
    color: u32,
    p: Palette,
    window: &mut Window,
) {
    let line = px(STROKE);
    let hairline = gpui::px(1.);
    window.paint_quad(gpui::fill(
        Bounds::new(
            point(bounds.left(), bounds.bottom() - hairline),
            gpui::size(bounds.size.width, hairline),
        ),
        rgb(p.border),
    ));
    // Inset by the dot and half the line, so neither is cut at an edge.
    let dot = px(DOT);
    let (left, width) = (bounds.left(), bounds.size.width - dot / 2.);
    let (floor, rise) = (bounds.bottom() - line, bounds.size.height - line - dot / 2.);
    let place = |(x, y): Mark| point(left + width * x, floor - rise * y);
    let tint = gpui::Hsla::from(rgb(color));
    for run in runs {
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else {
            continue;
        };
        let slopes = slopes(run);
        let trace = |path: &mut gpui::PathBuilder| {
            for (ix, pair) in run.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let third = (b.0 - a.0) / 3.;
                path.cubic_bezier_to(
                    place(b),
                    place((a.0 + third, a.1 + slopes[ix] * third)),
                    place((b.0 - third, b.1 - slopes[ix + 1] * third)),
                );
            }
        };
        let mut area = gpui::PathBuilder::fill();
        area.move_to(point(place(first).x, bounds.bottom()));
        area.line_to(place(first));
        trace(&mut area);
        area.line_to(point(place(last).x, bounds.bottom()));
        area.close();
        if let Ok(area) = area.build() {
            window.paint_path(
                area,
                linear_gradient(
                    180.,
                    linear_color_stop(tint.opacity(0.32), 0.),
                    linear_color_stop(tint.opacity(0.04), 1.),
                ),
            );
        }
        let mut stroke = gpui::PathBuilder::stroke(line);
        stroke.move_to(place(first));
        trace(&mut stroke);
        if let Ok(stroke) = stroke.build() {
            window.paint_path(stroke, tint);
        }
    }
    if let Some(&last) = runs.last().and_then(|run| run.last()).filter(|_| newest) {
        let center = place(last);
        window.paint_quad(
            gpui::fill(
                Bounds::new(
                    point(center.x - dot / 2., center.y - dot / 2.),
                    gpui::size(dot, dot),
                ),
                tint,
            )
            .corner_radii(dot / 2.),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_readings_and_silences_break_the_line() {
        let at = |s: i64, v: f64| (s * 1000, Some(v));
        let readings = [
            at(0, 10.),
            at(5, 20.),
            (10_000, None),
            at(15, 30.),
            at(30, 40.),
            at(90, 150.),
        ];
        let runs = runs(&readings, 100_000, 40_000);
        assert_eq!(runs.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        // The newest reading is the right edge; events 15 s apart keep
        // their distance beside history 5 s apart.
        assert_eq!(runs[2][0], (1., 1.));
        assert!((runs[1][1].0 - runs[1][0].0 - 0.15).abs() < 1e-5);
        assert!(super::runs(&[], 100, 40).is_empty());
        assert!(
            super::runs(&[(5, None)], 100, 40).is_empty(),
            "never a zero"
        );
        // Readings older than the span are off the left edge.
        assert_eq!(super::runs(&readings, 60_000, 40_000)[0].len(), 1);
    }

    #[test]
    fn the_curve_never_swings_past_a_reading() {
        let run = [(0., 0.1), (0.1, 0.1), (0.2, 0.9), (0.3, 0.9), (0.4, 0.2)];
        let slopes = slopes(&run);
        assert_eq!(&slopes[..4], [0., 0., 0., 0.]);
        assert!(slopes[4] < 0.);
        assert_eq!(super::slopes(&run[..1]), [0.]);
    }
}
