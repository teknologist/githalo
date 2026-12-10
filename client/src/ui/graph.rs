use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use githalo::workspace::{Commit, CommitRefKind};
use gpui::{
    App, Asset, Bounds, DevicePixels, Global, IntoElement, Path, PathBuilder, Pixels, Point,
    RenderImage, Size, Styled, SvgRenderer, SvgSize, Window, canvas, fill, point, px, rgb, size,
};

use super::components::{dot, theme};

const COLOR_COUNT: usize = 8;
const SPACING: f32 = 12.;
const INSET: f32 = 8.;

pub(super) struct Graph {
    rows: Vec<GraphRow>,
    pub width: f32,
}

struct GraphRow {
    node: usize,
    color_idx: usize,
    is_head: bool,
    incoming_node: bool,
    through: Vec<(usize, usize)>,
    parents: Vec<(usize, usize)>,
}

impl Graph {
    pub(super) fn from_commits(commits: &[Commit]) -> Self {
        let mut lanes: Vec<Option<(&str, usize)>> = Vec::new();
        let mut sequence = (0..COLOR_COUNT).cycle();
        let mut width = 1;
        let rows = commits
            .iter()
            .map(|commit| {
                let is_head = commit.refs.iter().any(|r| r.kind == CommitRefKind::Head);
                let existing = lanes
                    .iter()
                    .position(|lane| lane.is_some_and(|(oid, _)| oid == commit.oid));
                let node = existing.unwrap_or_else(|| free_lane(&mut lanes));
                let color_idx = lanes[node]
                    .take()
                    .map_or_else(|| sequence.next().unwrap(), |(_, idx)| idx);
                let through = lanes
                    .iter()
                    .enumerate()
                    .filter_map(|(index, lane)| lane.map(|(_, idx)| (index, idx)))
                    .collect();
                let parents = commit
                    .parents
                    .iter()
                    .enumerate()
                    .map(|(index, parent)| {
                        if let Some((lane, (_, idx))) =
                            lanes.iter().enumerate().find_map(|(index, lane)| {
                                lane.filter(|(oid, _)| *oid == parent)
                                    .map(|lane| (index, lane))
                            })
                        {
                            return (lane, idx);
                        }
                        let (lane, idx) = if index == 0 {
                            (node, color_idx)
                        } else {
                            (free_lane(&mut lanes), sequence.next().unwrap())
                        };
                        lanes[lane] = Some((parent.as_str(), idx));
                        (lane, idx)
                    })
                    .collect();
                width = width.max(lanes.len());
                while lanes.last().is_some_and(Option::is_none) {
                    lanes.pop();
                }
                GraphRow {
                    node,
                    color_idx,
                    is_head,
                    incoming_node: existing.is_some(),
                    through,
                    parents,
                }
            })
            .collect();
        Self {
            rows,
            width: INSET * 2. + (width - 1) as f32 * SPACING,
        }
    }
}

fn free_lane<T>(lanes: &mut Vec<Option<T>>) -> usize {
    lanes.iter().position(Option::is_none).unwrap_or_else(|| {
        lanes.push(None);
        lanes.len() - 1
    })
}

struct LaneStroke {
    scale: f32,
    width: Pixels,
}

impl LaneStroke {
    fn new(scale: f32) -> Self {
        Self {
            scale,
            width: px((1.6 * scale).round().max(1.) / scale),
        }
    }

    fn snap(&self, position: Pixels) -> Pixels {
        px(self.device_pixels(position) as f32 / self.scale)
    }

    fn device_pixels(&self, length: Pixels) -> i32 {
        (f32::from(length) * self.scale).round() as i32
    }

    fn center(&self, position: Pixels) -> Pixels {
        let half = self.width / 2.;
        self.snap(position - half) + half
    }

    fn paint_vertical(
        &self,
        window: &mut Window,
        x: Pixels,
        top: Pixels,
        bottom: Pixels,
        color: u32,
    ) {
        let half = self.width / 2.;
        window.paint_quad(fill(
            Bounds::from_corners(point(x - half, top), point(x + half, bottom)),
            rgb(color),
        ));
    }

    fn branch_path(&self, start: Point<Pixels>, end: Point<Pixels>) -> Option<Path<Pixels>> {
        // Use a single cubic while an image loads or when the span exceeds the cache budget.
        let curve_end = end.y - (end.y - start.y) * 0.1;
        let handle = (curve_end - start.y) / 2.;
        let mut branch = PathBuilder::stroke(self.width);
        branch.move_to(start);
        branch.cubic_bezier_to(
            point(end.x, curve_end),
            point(start.x, start.y + handle),
            point(end.x, curve_end - handle),
        );
        branch.line_to(end);
        branch.build().ok()
    }

    fn paint_branch(
        &self,
        window: &mut Window,
        cx: &mut App,
        start: Point<Pixels>,
        end: Point<Pixels>,
        color: u32,
    ) {
        let image_top = self.snap(start.y);
        let sprite = BranchSprite {
            span: self.device_pixels(end.x - start.x),
            height: self.device_pixels(end.y - image_top),
            stroke: self.device_pixels(self.width),
            color,
        };
        if let Some(image) = sprite.image(window, cx) {
            let left = start.x.min(end.x) - self.width / 2. - px(1. / self.scale);
            let bounds = Bounds::new(point(left, image_top), sprite.size().to_pixels(self.scale));
            if window
                .paint_image(bounds, bounds, Default::default(), image, 0, false)
                .is_ok()
            {
                return;
            }
        }
        if let Some(path) = self.branch_path(start, end) {
            window.paint_path(path, rgb(color));
        }
    }
}

fn branch_segments(
    start: Point<Pixels>,
    end: Point<Pixels>,
) -> [(Point<Pixels>, Point<Pixels>); 2] {
    // Repeating each control point gives zero curvature where the two cubics
    // meet and where they join the vertical lanes. The tail aligns the end cap.
    let curve_end = end.y - (end.y - start.y) * 0.1;
    let handle = (curve_end - start.y) / 4.;
    [
        (
            point(start.x, start.y + handle),
            point((start.x + end.x) / 2., (start.y + curve_end) / 2.),
        ),
        (point(end.x, curve_end - handle), point(end.x, curve_end)),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BranchSprite {
    span: i32,
    height: i32,
    stroke: i32,
    color: u32,
}

impl BranchSprite {
    fn size(self) -> Size<DevicePixels> {
        // One transparent pixel on each side of the stroke keeps sampling inside the tile.
        size(
            DevicePixels(self.span.abs() + self.stroke + 2),
            DevicePixels(self.height),
        )
    }

    fn image(self, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
        // Keep even a history with an octopus merge or a stream of resizes bounded.
        if self.span.unsigned_abs() > 160
            || !(1..=96).contains(&self.height)
            || !(1..=8).contains(&self.stroke)
        {
            return None;
        }
        if cx.try_global::<BranchSpriteBudget>().is_none() {
            cx.set_global(BranchSpriteBudget::default());
        }
        if !cx.global::<BranchSpriteBudget>().admit(self) {
            return None;
        }
        window.use_asset::<Self>(&self, cx).flatten()
    }

    fn rasterize(self, renderer: &SvgRenderer) -> Option<Arc<RenderImage>> {
        let padding = 1. + self.stroke as f32 / 2.;
        let start_x = padding + (-self.span).max(0) as f32;
        let end_x = padding + self.span.max(0) as f32;
        let height = self.height;
        let [(control_a, mid), (control_b, turn_end)] = branch_segments(
            point(px(start_x), px(0.)),
            point(px(end_x), px(height as f32)),
        );
        let [a, mx, my, b, ty] =
            [control_a.y, mid.x, mid.y, control_b.y, turn_end.y].map(f32::from);
        let dimensions = self.size();
        let width = i32::from(dimensions.width);
        let stroke = self.stroke;
        let color = self.color;
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">
                <path d="M {start_x} 0 C {start_x} {a} {start_x} {a} {mx} {my} C {end_x} {b} {end_x} {b} {end_x} {ty} L {end_x} {height}"
                    fill="none" stroke="#{color:06x}" stroke-width="{stroke}"/>
            </svg>"##
        );
        let svg = renderer.parse_svg(svg.as_bytes()).ok()?;
        renderer
            .render_parsed(&svg, SvgSize::ExactSize(dimensions))
            .ok()
    }
}

impl Asset for BranchSprite {
    type Source = Self;
    type Output = Option<Arc<RenderImage>>;

    fn load(source: Self, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        let in_flight = cx.global::<BranchSpriteBudget>().in_flight.clone();
        in_flight.fetch_add(1, Ordering::Relaxed);
        async move {
            let image = source.rasterize(&renderer);
            in_flight.fetch_sub(1, Ordering::Relaxed);
            image
        }
    }
}

#[derive(Default)]
struct BranchSpriteBudget {
    admitted: RefCell<HashSet<BranchSprite>>,
    pixels: Cell<i32>,
    in_flight: Arc<AtomicUsize>,
}

impl Global for BranchSpriteBudget {}

impl BranchSpriteBudget {
    fn admit(&self, sprite: BranchSprite) -> bool {
        let mut admitted = self.admitted.borrow_mut();
        if admitted.contains(&sprite) {
            return true;
        }
        let size = sprite.size();
        let pixels = self.pixels.get() + i32::from(size.width) * i32::from(size.height);
        // Bound both the retained atlas entries and the work queued by a dense viewport.
        if admitted.len() >= 192
            || pixels > 512 * 1024
            || self.in_flight.load(Ordering::Relaxed) >= 8
        {
            return false;
        }
        admitted.insert(sprite);
        self.pixels.set(pixels);
        true
    }
}

pub(super) fn cell(graph: Option<Rc<Graph>>, row_index: usize, width: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let t = theme();
            let colors = t.graph_colors;
            let mid = bounds.center().y;
            let Some(graph) = &graph else {
                dot(
                    window,
                    point(bounds.left() + px(INSET), mid),
                    px(6.5),
                    rgb(colors[0]).into(),
                );
                return;
            };
            let row = &graph.rows[row_index];
            let spacing = px(SPACING * (width - INSET * 2.) / (graph.width - INSET * 2.).max(1.));
            // GPUI snaps quads to device pixels and preserves path coordinates.
            // Snap the shared stroke edges before drawing either primitive.
            let stroke = LaneStroke::new(window.scale_factor());
            let top = stroke.snap(bounds.top());
            let bottom = stroke.snap(bounds.bottom());
            let at = |lane| stroke.center(bounds.left() + px(INSET) + spacing * lane as f32);
            let row_color = colors[row.color_idx % colors.len()];
            for &(lane, idx) in &row.through {
                stroke.paint_vertical(window, at(lane), top, bottom, colors[idx % colors.len()]);
            }
            let x = at(row.node);
            if row.incoming_node {
                stroke.paint_vertical(window, x, top, mid, row_color);
            }
            for &(lane, idx) in &row.parents {
                let color = colors[idx % colors.len()];
                let parent_x = at(lane);
                if parent_x == x {
                    stroke.paint_vertical(window, x, mid, bottom, color);
                } else {
                    stroke.paint_branch(window, cx, point(x, mid), point(parent_x, bottom), color);
                }
            }
            if row.is_head {
                dot(window, point(x, mid), px(10.5), rgb(row_color).into());
                dot(window, point(x, mid), px(7.0), rgb(t.panel).into());
                dot(window, point(x, mid), px(3.8), rgb(row_color).into());
            } else {
                dot(window, point(x, mid), px(9.0), rgb(t.panel).into());
                dot(window, point(x, mid), px(6.5), rgb(row_color).into());
            }
        },
    )
    .w(px(width))
    .h_full()
    .flex_shrink_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_land_on_both_pixel_aligned_edges_of_the_next_row() {
        for scale in [1., 1.25, 1.5, 2.] {
            let stroke = LaneStroke::new(scale);
            let seam = stroke.snap(px(71.3));
            let left = stroke.center(px(18.35));
            let right = stroke.center(px(41.6));
            for (start_x, end_x) in [(left, right), (right, left)] {
                let path = stroke
                    .branch_path(point(start_x, px(54.3)), point(end_x, seam))
                    .unwrap();
                let half = stroke.width / 2.;
                for edge in [end_x - half, end_x + half] {
                    let device_x = f32::from(edge) * scale;
                    assert!((device_x - device_x.round()).abs() < 0.001);
                    assert!(path.vertices.iter().any(|vertex| {
                        let at = vertex.xy_position;
                        (at.x - edge).abs() < px(0.001) && (at.y - seam).abs() < px(0.001)
                    }));
                }
            }
        }
    }

    #[test]
    fn branch_sprite_preserves_antialiasing_and_connects_at_full_width() {
        let renderer = SvgRenderer::new(Arc::new(()));
        for (span, height, stroke) in [(12, 17, 2), (-15, 20, 2), (24, 34, 3)] {
            let sprite = BranchSprite {
                span,
                height,
                stroke,
                color: 0x785afa,
            };
            let image = sprite.rasterize(&renderer).unwrap();
            let (pixels, _) = image.as_bytes(0).unwrap().as_chunks::<4>();
            let width = i32::from(sprite.size().width) as usize;
            let coverage: HashSet<u8> = pixels
                .iter()
                .map(|pixel| pixel[3])
                .filter(|&alpha| (1..255).contains(&alpha))
                .collect();
            assert!(coverage.len() > 4, "{coverage:?}");

            let end = 1 + span.max(0) as usize;
            let last_row = &pixels[(height as usize - 1) * width..];
            for (x, pixel) in last_row.iter().enumerate() {
                let expected = if (end..end + stroke as usize).contains(&x) {
                    255
                } else {
                    0
                };
                assert_eq!(pixel[3], expected);
            }
        }
    }

    #[test]
    fn branch_sprite_budget_limits_new_work_and_keeps_existing_entries() {
        let budget = BranchSpriteBudget::default();
        let sprite = BranchSprite {
            span: 12,
            height: 17,
            stroke: 2,
            color: 0x785afa,
        };
        assert!(budget.admit(sprite));
        budget.in_flight.store(8, Ordering::Relaxed);
        assert!(!budget.admit(BranchSprite { span: 24, ..sprite }));
        assert!(budget.admit(sprite));
        budget.in_flight.store(0, Ordering::Relaxed);

        let wide = BranchSprite {
            span: 160,
            height: 96,
            ..sprite
        };
        let mut color = 0;
        while budget.admit(BranchSprite { color, ..wide }) {
            color += 1;
            assert!(color < 192);
        }
        assert!(color > 0);
        assert!(budget.pixels.get() <= 512 * 1024);
        assert!(budget.admit(sprite));
    }
}
