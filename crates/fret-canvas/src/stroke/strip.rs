use std::f64::consts::PI;

use fret_render::{StrokeLineCap, StrokeLineJoin};

use super::super::GradientInterpolation;
use super::super::geometry::{
    Bounds, Wide, cross, distance, dot, lerp, narrow, normal, offset, sub, unit, wide,
};
use super::super::path::arc_steps;
use super::{Center, StrokePaint, StrokeVertex, Style};

type Section = [u32; 4];

pub(super) struct Strip<'mesh, 'ramp> {
    vertices: &'mesh mut Vec<StrokeVertex>,
    indices: &'mesh mut Vec<u32>,
    style: Style<'ramp>,
    pub bounds: Option<Bounds>,
    pub overflowed: bool,
}

impl<'mesh, 'ramp> Strip<'mesh, 'ramp> {
    pub fn new(
        vertices: &'mesh mut Vec<StrokeVertex>,
        indices: &'mesh mut Vec<u32>,
        style: Style<'ramp>,
    ) -> Self {
        Self {
            vertices,
            indices,
            style,
            bounds: None,
            overflowed: false,
        }
    }

    pub fn run(&mut self, points: &[Center], start: Option<Section>, end: Option<Section>) {
        let [first, second, ..] = points else {
            return;
        };
        let [before, last] = [points[points.len() - 2], points[points.len() - 1]];
        let attenuation = self.style.attenuation;
        if self.style.options.line_cap == StrokeLineCap::Butt && start.is_none() && end.is_none() {
            let length = if points.len() == 2 {
                distance(first.point, last.point)
            } else {
                last.arc - first.arc
            };
            self.style.attenuation *= (length / self.style.feather).min(1.0) as f32;
        }
        let mut previous = start.unwrap_or_else(|| self.cap(*first, second.point, true));
        for window in points.windows(3) {
            let [before, joint, after] = [window[0], window[1], window[2]];
            let (incoming, outgoing) = self.join(before, joint, joint, after);
            self.span(previous, incoming, [before.arc, joint.arc]);
            previous = outgoing;
        }
        let end = end.unwrap_or_else(|| self.cap(last, before.point, false));
        self.span(previous, end, [before.arc, last.arc]);
        self.style.attenuation = attenuation;
    }

    pub fn join(
        &mut self,
        previous: Center,
        from: Center,
        to: Center,
        next: Center,
    ) -> (Section, Section) {
        let incoming = direction(previous.point, from.point);
        let outgoing = direction(to.point, next.point);
        let [before, after] = [normal(incoming), normal(outgoing)];
        let turn = cross(incoming, outgoing);
        let cosine = dot(incoming, outgoing).clamp(-1.0, 1.0);
        let bisector = if cosine > -1.0 + 1e-12 {
            offset(before, after, 1.0).map(|coord| coord / (1.0 + cosine))
        } else {
            [0.0; 2]
        };
        let trim = 0.5 * distance(previous.point, from.point).min(distance(to.point, next.point));
        let cut = self.style.outer
            * dot(bisector, incoming)
                .abs()
                .max(dot(bisector, outgoing).abs());
        let separate_inner = cut > trim || bisector == [0.0; 2];

        let left_is_outer = turn >= 0.0;
        let arrange = |outer: Wide, inside: Wide| {
            if left_is_outer {
                [outer.map(|coord| -coord), inside]
            } else {
                [inside.map(|coord| -coord), outer]
            }
        };
        let magnitude = distance([0.0; 2], bisector);
        let miter = self.style.options.line_join == StrokeLineJoin::Miter
            && magnitude >= 0.5
            && magnitude <= f64::from(self.style.options.miter_limit).max(1.0);
        if !separate_inner && (miter || cosine > 0.0 && turn.abs() < 1e-10) {
            let sides = arrange(bisector, bisector);
            let incoming = self.section(
                from.point,
                sides,
                self.style.color(self.style.fraction(from.arc)),
            );
            let outgoing = if from.arc == to.arc {
                incoming
            } else {
                self.section(
                    to.point,
                    sides,
                    self.style.color(self.style.fraction(to.arc)),
                )
            };
            return (incoming, outgoing);
        }

        let color = self.style.color(self.style.fraction(from.arc));
        let before_sides = arrange(before, if separate_inner { before } else { bisector });
        let after_sides = arrange(after, if separate_inner { after } else { bisector });
        let incoming_section = self.section(from.point, before_sides, color);
        let outer_end = self.section(from.point, after_sides, color);
        let outgoing_section = if from.arc == to.arc {
            outer_end
        } else {
            self.section(
                to.point,
                after_sides,
                self.style.color(self.style.fraction(to.arc)),
            )
        };
        let (inner_index, outer_index, anchor_index, outward) = if left_is_outer {
            (1, 0, 2, before.map(|coord| -coord))
        } else {
            (2, 3, 1, before)
        };
        let start = [incoming_section[inner_index], incoming_section[outer_index]];
        let end = [outer_end[inner_index], outer_end[outer_index]];
        let anchor = if separate_inner && self.style.inner > 0.0 {
            self.vertex(from.point, color)
        } else {
            incoming_section[anchor_index]
        };
        if miter {
            let radial = arrange(bisector, bisector)[if left_is_outer { 0 } else { 1 }];
            let tip = self.radial(from.point, radial, anchor, color);
            self.fan_slice(anchor, start, tip);
            self.fan_slice(anchor, tip, end);
        } else if self.style.options.line_join == StrokeLineJoin::Round {
            let sweep = if turn == 0.0 { PI } else { turn.atan2(cosine) };
            self.round_fan(from.point, outward, sweep, [start, end], anchor, color);
        } else if magnitude == 0.0 {
            let outer = self.vertex(
                offset(from.point, incoming, self.style.feather * 0.5),
                [0.0; 4],
            );
            self.fan_slice(anchor, start, [anchor, outer]);
            self.fan_slice(anchor, [anchor, outer], end);
        } else {
            self.fan_slice(anchor, start, end);
        }
        (incoming_section, outgoing_section)
    }

    fn cap(&mut self, center: Center, neighbor: Wide, start: bool) -> Section {
        let outward = direction(neighbor, center.point);
        let side = normal(if start {
            outward.map(|coord| -coord)
        } else {
            outward
        });
        let sides = [side.map(|coord| -coord), side];
        let color = self.style.color(self.style.fraction(center.arc));
        if self.style.options.line_cap == StrokeLineCap::Round {
            let section = self.section(center.point, sides, color);
            let anchor = self.vertex(center.point, color);
            let sweep = if start { -PI } else { PI };
            self.round_fan(
                center.point,
                sides[0],
                sweep,
                [[section[1], section[0]], [section[2], section[3]]],
                anchor,
                color,
            );
            return section;
        }

        let extension = if self.style.options.line_cap == StrokeLineCap::Square {
            f64::from(self.style.options.width) * 0.5
        } else {
            0.0
        };
        let half_feather = self.style.feather * 0.5;
        let square = self.style.options.line_cap == StrokeLineCap::Square;
        let core_offset = if square {
            (extension - half_feather).max(0.0)
        } else {
            -half_feather.min(distance(center.point, neighbor) * 0.5)
        };
        let core = self.section(offset(center.point, outward, core_offset), sides, color);
        let fringe = self.section(
            offset(center.point, outward, extension + half_feather),
            sides,
            [0.0; 4],
        );
        self.connect(core, fringe);
        if square && core_offset > 0.0 {
            let body = self.section(center.point, sides, color);
            self.connect(body, core);
            body
        } else {
            core
        }
    }

    fn section(&mut self, point: Wide, [left, right]: [Wide; 2], color: [f32; 4]) -> Section {
        let left_outer = self.vertex(offset(point, left, self.style.outer), [0.0; 4]);
        let left_inner = self.vertex(offset(point, left, self.style.inner), color);
        let right_inner = if self.style.inner == 0.0 {
            left_inner
        } else {
            self.vertex(offset(point, right, self.style.inner), color)
        };
        let right_outer = self.vertex(offset(point, right, self.style.outer), [0.0; 4]);
        [left_outer, left_inner, right_inner, right_outer]
    }

    fn round_fan(
        &mut self,
        center: Wide,
        direction: Wide,
        sweep: f64,
        [first, last]: [[u32; 2]; 2],
        anchor: u32,
        color: [f32; 4],
    ) {
        let count = arc_steps(self.style.outer, sweep, self.style.tolerance);
        let mut previous = first;
        for step in 1..count {
            let (sin, cos) = (sweep * step as f64 / count as f64).sin_cos();
            let radial = [
                direction[0] * cos - direction[1] * sin,
                direction[0] * sin + direction[1] * cos,
            ];
            let next = self.radial(center, radial, anchor, color);
            self.fan_slice(anchor, previous, next);
            previous = next;
        }
        self.fan_slice(anchor, previous, last);
    }

    fn radial(&mut self, center: Wide, direction: Wide, anchor: u32, color: [f32; 4]) -> [u32; 2] {
        let inner = if self.style.inner == 0.0 {
            anchor
        } else {
            self.vertex(offset(center, direction, self.style.inner), color)
        };
        let outer = self.vertex(offset(center, direction, self.style.outer), [0.0; 4]);
        [inner, outer]
    }

    fn fan_slice(
        &mut self,
        anchor: u32,
        [inner_start, outer_start]: [u32; 2],
        [inner_end, outer_end]: [u32; 2],
    ) {
        self.triangle([anchor, inner_start, inner_end]);
        self.quad(inner_start, outer_start, outer_end, inner_end);
    }

    fn span(&mut self, from: Section, to: Section, arcs: [f64; 2]) {
        let StrokePaint::Ramp(ramp) = self.style.options.paint else {
            self.connect(from, to);
            return;
        };
        let [start, end] = arcs.map(|arc| self.style.fraction(arc));
        if start == end {
            self.connect(from, to);
            return;
        }

        let mode = ramp.interpolation();
        let stops = ramp.stops();
        let mut stop = stops.partition_point(|stop| stop.offset <= start);
        let mut previous = from;
        let fraction = |amount: f32| {
            (f64::from(amount) - f64::from(start)) / (f64::from(end) - f64::from(start))
        };
        let mut last_amount = start;
        while let Some(right) = stops.get(stop) {
            let amount = right.offset;
            if mode == GradientInterpolation::Oklab
                && let Some(left) = stop.checked_sub(1).map(|index| stops[index])
                && left.color != right.color
            {
                const STEPS: u32 = 32;
                let left = f64::from(left.offset);
                let step = (f64::from(amount) - left) / f64::from(STEPS);
                let first =
                    (((f64::from(last_amount) - left) / step).floor() as u32 + 1).min(STEPS);
                for index in first..STEPS {
                    let sample = (left + step * f64::from(index)) as f32;
                    if sample >= amount.min(end) {
                        break;
                    }
                    if sample > last_amount {
                        let next = self.interpolated_section(
                            from,
                            to,
                            fraction(sample),
                            self.style.color(sample),
                        );
                        self.connect(previous, next);
                        previous = next;
                        last_amount = sample;
                    }
                }
            }
            if amount > end {
                break;
            }
            let first_stop = stop;
            while stops.get(stop).is_some_and(|stop| stop.offset == amount) {
                stop += 1;
            }
            let hard_edge = stop - first_stop > 1 || mode == GradientInterpolation::Step;
            if amount == end && !hard_edge {
                break;
            }
            let color_at = if hard_edge {
                amount.next_down()
            } else {
                amount
            };
            let before =
                self.interpolated_section(from, to, fraction(amount), self.style.color(color_at));
            self.connect(previous, before);
            if amount == end {
                return;
            }
            previous = if hard_edge {
                self.interpolated_section(from, to, fraction(amount), self.style.color(amount))
            } else {
                before
            };
            last_amount = amount;
        }
        self.connect(previous, to);
    }

    fn interpolated_section(
        &mut self,
        from: Section,
        to: Section,
        amount: f64,
        color: [f32; 4],
    ) -> Section {
        std::array::from_fn(|index| {
            let start = wide(self.vertices[from[index] as usize].position);
            let end = wide(self.vertices[to[index] as usize].position);
            self.vertex(
                lerp(start, end, amount),
                if index == 0 || index == 3 {
                    [0.0; 4]
                } else {
                    color
                },
            )
        })
    }

    fn connect(&mut self, from: Section, to: Section) {
        for index in 0..3 {
            self.quad(from[index], from[index + 1], to[index + 1], to[index]);
        }
    }

    fn vertex(&mut self, position: Wide, color: [f32; 4]) -> u32 {
        let index = match u32::try_from(self.vertices.len()) {
            Ok(index) => index,
            Err(_) => {
                self.overflowed = true;
                return 0;
            }
        };
        let position = narrow(position);
        self.overflowed |= !position.into_iter().all(f32::is_finite);
        let point = wide(position);
        if let Some(bounds) = &mut self.bounds {
            bounds.include(point);
        } else {
            self.bounds = Some(Bounds {
                min: point,
                max: point,
            });
        }
        self.vertices.push(StrokeVertex { position, color });
        index
    }

    fn quad(&mut self, first: u32, second: u32, third: u32, fourth: u32) {
        self.triangle([first, second, third]);
        self.triangle([first, third, fourth]);
    }

    fn triangle(&mut self, mut triangle: [u32; 3]) {
        let [first, second, third] =
            triangle.map(|index| wide(self.vertices[index as usize].position));
        let area = cross(sub(second, first), sub(third, first));
        if area == 0.0 || !area.is_finite() {
            return;
        }
        if area < 0.0 {
            triangle.swap(1, 2);
        }
        self.indices.extend_from_slice(&triangle);
    }
}

fn direction(start: Wide, end: Wide) -> Wide {
    unit(sub(end, start)).unwrap_or([1.0, 0.0])
}
