//! The scene of one picture: the draw list of its model under the live values, and the hit
//! regions of its objects.
//!
//! The drawing rules follow `snet_protocol::picture::render_svg` (the offline preview of the vendor
//! file), with the live values applied where the property ids say so:
//!
//! * 1–4 position and size (a move shifts the object and everything under it);
//! * 24 / 25 fill ratio of a level bar (percent), 28 / 29 fill and bar colour;
//! * 100 text (a language point maps to the text), 103 font size, 107 / 108 text colours;
//! * 120 visibility (0 hides), 131 blink (non-zero blinks);
//! * a value box shows the live value of its point (`<id>/widget:value`).
//!
//! Colours are COLORREF (`B<<16 | G<<8 | R`) in the model and `0xRRGGBB` here.

use super::dynamic::{Dyn, DynState};
use super::model::{Model, Node, Rect, Widget};

/// `0xRRGGBB`.
pub type Rgb = u32;

/// A COLORREF value (as stored in the picture) as `0xRRGGBB`.
pub fn colorref(value: f64) -> Rgb {
    let raw = value.round().clamp(0.0, 16_777_215.0) as u32;
    ((raw & 0xff) << 16) | (raw & 0xff00) | ((raw >> 16) & 0xff)
}

/// Text alignment inside the box of a text shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Centre,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    Solid {
        color: Rgb,
        alpha: f32,
    },
    /// The vendor's three-stop gradient (dark, light, dark), across (`horizontal`) or down.
    Gradient {
        light: Rgb,
        dark: Rgb,
        horizontal: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub color: Rgb,
    /// Width in picture pixels.
    pub width: f32,
    /// Dash pattern in picture pixels (empty = solid).
    pub dash: Vec<f32>,
    pub alpha: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Box `x, y, w, h`, with a corner radius.
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
    },
    /// A chain of points, closed or open.
    Poly { points: Vec<[f32; 2]>, closed: bool },
    /// Text laid out in the box `x, y, w, h`, vertically centred.
    Text {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        align: Align,
        text: String,
        size_px: f32,
        family: String,
        bold: bool,
        color: Rgb,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    pub shape: Shape,
    pub fill: Option<Fill>,
    pub stroke: Option<Stroke>,
    /// Drawn only in the on phase of the blink.
    pub blink: bool,
    /// Bounds `x, y, w, h` in picture coordinates, for culling.
    pub bounds: [f32; 4],
}

/// An object that reacts to the pointer or has a problem to report.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub label: String,
    /// Bounds `x, y, w, h` in picture coordinates.
    pub bounds: [f32; 4],
    /// Event kinds the object reacts to (`left_click`, …).
    pub events: Vec<String>,
    /// Lines describing values that could not be shown (unavailable or unsupported).
    pub reasons: Vec<String>,
}

/// Grey of a placeholder text (a dash where a live value is missing).
const MISSING_GREY: Rgb = 0x9a9a9a;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    pub objects: usize,
    pub blinking: usize,
    pub unavailable: usize,
    pub unsupported: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub width: f32,
    pub height: f32,
    pub draws: Vec<Draw>,
    pub hits: Vec<Hit>,
    pub stats: Stats,
}

impl Scene {
    /// The object a click on this point resolves: the topmost one with a click event.
    pub fn click_at(&self, point: (f32, f32)) -> Option<&Hit> {
        self.hits
            .iter()
            .rev()
            .find(|hit| !hit.events.is_empty() && inside(hit.bounds, point))
    }

    /// The topmost object under the point that has a problem to report.
    pub fn problem_at(&self, point: (f32, f32)) -> Option<&Hit> {
        self.hits
            .iter()
            .rev()
            .find(|hit| !hit.reasons.is_empty() && inside(hit.bounds, point))
    }

    /// Whether any object blinks (the page only toggles the blink phase then).
    pub fn has_blink(&self) -> bool {
        self.stats.blinking > 0
    }
}

/// Which click event a click resolves: a left click, else a left press.
pub fn pick_click(events: &[String]) -> Option<&str> {
    ["left_click", "left_down"]
        .into_iter()
        .find(|wanted| events.iter().any(|event| event.as_str() == *wanted))
}

/// Build the scene of a model under the live values.
pub fn build(model: &Model, state: &DynState) -> Scene {
    let mut builder = Builder {
        state,
        draws: Vec::new(),
        hits: Vec::new(),
        stats: Stats::default(),
    };
    for root in &model.roots {
        builder.node(root, (0.0, 0.0), false);
    }
    Scene {
        width: model.width as f32,
        height: model.height as f32,
        draws: builder.draws,
        hits: builder.hits,
        stats: builder.stats,
    }
}

/// The Chinese name of an object kind (hover text).
pub fn kind_label(kind: u32) -> &'static str {
    match kind {
        1 => "直线",
        2 => "弧线",
        3 => "自由线",
        4 => "曲线",
        5 => "折线",
        11 => "矩形",
        12 => "圆角矩形",
        13 => "椭圆",
        14 => "扇形",
        15 | 18 => "弦",
        19 => "多边形",
        20 => "三角形",
        21 => "梯形",
        31 => "文本",
        41 => "图像",
        100 => "组合",
        101 => "画布",
        103 => "图库实例",
        104 => "专用控件",
        201 => "系统控件",
        1001 => "画面",
        _ => "图元",
    }
}

fn inside(bounds: [f32; 4], point: (f32, f32)) -> bool {
    point.0 >= bounds[0]
        && point.0 <= bounds[0] + bounds[2]
        && point.1 >= bounds[1]
        && point.1 <= bounds[1] + bounds[3]
}

/// The state key of an object's widget value (`<id>/widget:value`).
fn widget_key(node: &Node) -> String {
    format!("{}/widget:value", node.id)
}

/// A number with a fixed count of decimals, as a value box shows it.
pub fn format_value(value: f64, decimals: usize) -> String {
    format!("{:.*}", decimals, value)
}

struct Problem {
    text: String,
    unsupported: bool,
}

type Offset = (f64, f64);

struct Builder<'a> {
    state: &'a DynState,
    draws: Vec<Draw>,
    hits: Vec<Hit>,
    stats: Stats,
}

impl Builder<'_> {
    fn dyn_of(&self, node: &Node, prop: u32) -> Option<&Dyn> {
        self.state.get(node.link_key(prop)?)
    }

    /// The live number of a linked property.
    fn dyn_num(&self, node: &Node, prop: u32) -> Option<f64> {
        match self.dyn_of(node, prop) {
            Some(Dyn::Num(value)) => Some(*value),
            _ => None,
        }
    }

    /// The live number when there is one, else the stored one.
    fn value(&self, node: &Node, prop: u32) -> Option<f64> {
        self.dyn_num(node, prop).or_else(|| node.num(prop))
    }

    /// Problems of a node: linked values that have no number or text to show.
    fn problems(&self, node: &Node) -> Vec<Problem> {
        let mut out = Vec::new();
        for link in node.links.iter().filter(|link| !link.is_binding()) {
            if let Some(Dyn::Missing {
                reason,
                unsupported,
            }) = self.state.get(&link.key)
            {
                out.push(Problem {
                    text: format!("属性 {}：{reason}", link.prop),
                    unsupported: *unsupported,
                });
            }
        }
        if matches!(
            node.widget,
            Some(Widget::ValueBox { .. } | Widget::Bar { .. })
        ) {
            if let Some(Dyn::Missing {
                reason,
                unsupported,
            }) = self.state.get(&widget_key(node))
            {
                out.push(Problem {
                    text: format!("数值：{reason}"),
                    unsupported: *unsupported,
                });
            }
        }
        out
    }

    fn node(&mut self, node: &Node, offset: Offset, blink_parent: bool) {
        // Hidden at run time: the visibility link says 0, or it is hidden at design time and
        // has no live value to show it.
        let visible = match self.dyn_num(node, 120) {
            Some(value) => value != 0.0,
            None => !(node.num(120) == Some(0.0) && node.has_link(120)),
        };
        if !visible {
            return;
        }

        // A linked position moves the object and everything under it by the same amount.
        let dx = self.dyn_num(node, 1).map_or(0.0, |x| x - node.geom.x);
        let dy = self.dyn_num(node, 2).map_or(0.0, |y| y - node.geom.y);
        let shift = (offset.0 + dx, offset.1 + dy);
        let g = Rect {
            x: node.geom.x + shift.0,
            y: node.geom.y + shift.1,
            w: self.dyn_num(node, 3).unwrap_or(node.geom.w),
            h: self.dyn_num(node, 4).unwrap_or(node.geom.h),
        };

        let blink_own = match self.dyn_num(node, 131) {
            Some(value) => value != 0.0,
            None => node.num(131).unwrap_or(0.0) != 0.0,
        };
        let blink = blink_parent || blink_own;

        let problems = self.problems(node);
        self.stats.objects += 1;
        if blink_own {
            self.stats.blinking += 1;
        }
        for problem in &problems {
            if problem.unsupported {
                self.stats.unsupported += 1;
            } else {
                self.stats.unavailable += 1;
            }
        }
        let events: Vec<String> = node.events.iter().map(|event| event.kind.clone()).collect();
        if !events.is_empty() || !problems.is_empty() {
            self.hits.push(Hit {
                id: node.id.clone(),
                label: format!("{} #{}", kind_label(node.kind), node.id),
                bounds: self.hit_bounds(node, g, shift),
                events,
                reasons: problems.into_iter().map(|p| p.text).collect(),
            });
        }

        match node.kind {
            1001 | 100 | 103 => self.children(node, shift, blink),
            101 => {
                let color = self.value(node, 28).map_or(0, colorref);
                self.push(
                    rect_shape(g, 0.0),
                    Some(Fill::Solid { color, alpha: 1.0 }),
                    None,
                    blink,
                );
                self.children(node, shift, blink);
            }
            11 => self.rect_object(node, g, blink),
            12 => {
                let radius = (g.w.min(g.h) / 4.0) as f32;
                let fill = self.fill_for(node, 12);
                let stroke = self.stroke_for(node, 0.0);
                self.push(rect_shape(g, radius), fill, stroke, blink);
            }
            13 => {
                let (cx, cy, rx, ry) = ellipse_box(g);
                let fill = self.fill_for(node, 13);
                let stroke = self.stroke_for(node, 1.0);
                self.push(
                    Shape::Poly {
                        points: ellipse_points(cx, cy, rx, ry),
                        closed: true,
                    },
                    fill,
                    stroke,
                    blink,
                );
            }
            2 | 14 | 15 | 18 => self.arc_object(node, g, blink),
            19 => {
                let points = shifted(&node.points, shift);
                let fill = self.fill_for(node, 19);
                let stroke = self.stroke_for(node, 0.0);
                self.push(
                    Shape::Poly {
                        points,
                        closed: true,
                    },
                    fill,
                    stroke,
                    blink,
                );
            }
            20 => {
                let points: Vec<[f32; 2]> = (0..3)
                    .map(|i| {
                        let x = node.num(1000 + i).unwrap_or(0.0) + shift.0;
                        let y = node.num(1003 + i).unwrap_or(0.0) + shift.1;
                        [x as f32, y as f32]
                    })
                    .collect();
                let fill = self.fill_for(node, 20);
                let stroke = self.stroke_for(node, 1.0);
                self.push(
                    Shape::Poly {
                        points,
                        closed: true,
                    },
                    fill,
                    stroke,
                    blink,
                );
            }
            21 => {
                let fill = self.fill_for(node, 21);
                let stroke = self.stroke_for(node, 0.0);
                self.push(rect_shape(g, 0.0), fill, stroke, blink);
            }
            1 => {
                if let Some([x1, y1, x2, y2]) = node.line {
                    let points = vec![
                        [(x1 + shift.0) as f32, (y1 + shift.1) as f32],
                        [(x2 + shift.0) as f32, (y2 + shift.1) as f32],
                    ];
                    self.polyline(node, points, 1.0, blink);
                }
            }
            5 => {
                let points = shifted(&node.points, shift);
                self.polyline(node, points, 1.0, blink);
            }
            31 => self.text_object(node, g, blink),
            41 => self.placeholder(g, 3.0, blink),
            104 => self.widget(node, g, blink),
            201 => {
                let (x, y, w, h) = boxed(g);
                self.push(
                    rect_shape(g, 0.0),
                    Some(Fill::Solid {
                        color: 0x1a1a2a,
                        alpha: 1.0,
                    }),
                    Some(Stroke {
                        color: 0x8888ff,
                        width: 1.0,
                        dash: vec![6.0, 6.0],
                        alpha: 1.0,
                    }),
                    blink,
                );
                let id = node
                    .num(310)
                    .map_or_else(|| "?".to_owned(), |v| format!("{}", v as i64));
                self.push(
                    Shape::Text {
                        x: x + 8.0,
                        y,
                        w: (w - 8.0).max(0.0),
                        h,
                        align: Align::Left,
                        text: format!("[系统控件 {id}]"),
                        size_px: 13.0,
                        family: "宋体".to_owned(),
                        bold: false,
                        color: 0x8888ff,
                    },
                    None,
                    None,
                    blink,
                );
            }
            _ => {}
        }
    }

    fn children(&mut self, node: &Node, shift: Offset, blink: bool) {
        for child in &node.children {
            self.node(child, shift, blink);
        }
    }

    fn push(&mut self, shape: Shape, fill: Option<Fill>, stroke: Option<Stroke>, blink: bool) {
        let bounds = shape_bounds(&shape);
        self.draws.push(Draw {
            shape,
            fill,
            stroke,
            blink,
            bounds,
        });
    }

    /// Bounds of the hit region: the box, or the extent of the points of a line or polyline.
    fn hit_bounds(&self, node: &Node, g: Rect, shift: Offset) -> [f32; 4] {
        let points: Vec<[f32; 2]> = match node.kind {
            1 => node.line.map_or_else(Vec::new, |[x1, y1, x2, y2]| {
                vec![
                    [(x1 + shift.0) as f32, (y1 + shift.1) as f32],
                    [(x2 + shift.0) as f32, (y2 + shift.1) as f32],
                ]
            }),
            5 | 19 => shifted(&node.points, shift),
            _ => {
                return [g.x as f32, g.y as f32, g.w as f32, g.h as f32];
            }
        };
        match extent(&points) {
            Some([x, y, w, h]) => [x - 3.0, y - 3.0, w + 6.0, h + 6.0],
            None => [g.x as f32, g.y as f32, g.w as f32, g.h as f32],
        }
    }

    fn rect_object(&mut self, node: &Node, g: Rect, blink: bool) {
        let (x, y, w, h) = boxed(g);
        let fill = self.fill_for(node, 11);
        let default_width = if node.props.contains_key(&84) {
            1.0
        } else {
            0.0
        };
        let stroke = self.stroke_for(node, default_width);
        self.push(rect_shape(g, 0.0), fill, stroke, blink);

        // Vertical level bar: ratio of 24 (percent) filled from the bottom.
        if node.has_link(24) {
            if let (Some(percent), Some(bar)) = (self.value(node, 24), self.value(node, 29)) {
                let ratio = (percent / 100.0).clamp(0.0, 1.0) as f32;
                self.push(
                    Shape::Rect {
                        x,
                        y: y + h * (1.0 - ratio),
                        w,
                        h: h * ratio,
                        radius: 0.0,
                    },
                    Some(Fill::Solid {
                        color: colorref(bar),
                        alpha: 1.0,
                    }),
                    None,
                    blink,
                );
            }
        }
        // Horizontal level bar: ratio of 25, from the left (or the right when 23 is 5).
        if node.has_link(25) {
            if let (Some(percent), Some(bar)) = (self.value(node, 25), self.value(node, 29)) {
                let ratio = (percent / 100.0).clamp(0.0, 1.0) as f32;
                let width = w * ratio;
                let left = if node.num(23) == Some(5.0) {
                    x + w - width
                } else {
                    x
                };
                self.push(
                    Shape::Rect {
                        x: left,
                        y,
                        w: width,
                        h,
                        radius: 0.0,
                    },
                    Some(Fill::Solid {
                        color: colorref(bar),
                        alpha: 1.0,
                    }),
                    None,
                    blink,
                );
            }
        }

        // Raised or sunken 3D border (135 style, 136 width, 138 shadow colour).
        if let Some(style) = node.num(135).map(|v| v as i64).filter(|v| *v != 0) {
            let width = node.num(136).unwrap_or(1.0).max(1.0) as f32;
            let shadow = node.num(138).map_or(0x808080, colorref);
            let white = 0xffffff;
            let (top, bottom) = if style == 2 || style == 4 {
                (shadow, white)
            } else {
                (white, shadow)
            };
            let half = width / 2.0;
            let (l, t, r, b) = (x + half, y + half, x + w - half, y + h - half);
            let stroke = |color| Stroke {
                color,
                width,
                dash: Vec::new(),
                alpha: 1.0,
            };
            self.push(
                Shape::Poly {
                    points: vec![[l, b], [l, t], [r, t]],
                    closed: false,
                },
                None,
                Some(stroke(top)),
                blink,
            );
            self.push(
                Shape::Poly {
                    points: vec![[r, t], [r, b], [l, b]],
                    closed: false,
                },
                None,
                Some(stroke(bottom)),
                blink,
            );
        }
    }

    fn arc_object(&mut self, node: &Node, g: Rect, blink: bool) {
        let (cx, cy, rx, ry) = ellipse_box(g);
        let start = node.num(5).unwrap_or(0.0);
        let end = node.num(6).unwrap_or(0.0);
        let mut points = arc_points(cx, cy, rx, ry, start, end);
        match node.kind {
            // A pie closes through its centre; a chord closes straight across.
            14 => {
                points.push([cx as f32, cy as f32]);
                let fill = self.fill_for(node, 14);
                let stroke = self.stroke_for(node, 1.0);
                self.push(
                    Shape::Poly {
                        points,
                        closed: true,
                    },
                    fill,
                    stroke,
                    blink,
                );
            }
            15 | 18 => {
                let fill = self.fill_for(node, node.kind);
                let stroke = self.stroke_for(node, 0.0);
                self.push(
                    Shape::Poly {
                        points,
                        closed: true,
                    },
                    fill,
                    stroke,
                    blink,
                );
            }
            _ => {
                let stroke = self.stroke_for(node, 1.0);
                self.push(
                    Shape::Poly {
                        points,
                        closed: false,
                    },
                    None,
                    stroke,
                    blink,
                );
            }
        }
    }

    /// A polyline, with the pipe highlight (80 = 10) drawn over it in the 85 colour.
    fn polyline(&mut self, node: &Node, points: Vec<[f32; 2]>, default_width: f64, blink: bool) {
        let stroke = self.stroke_for(node, default_width);
        if node.num(80) == Some(10.0) {
            let width = node.num(81).unwrap_or(1.0);
            let highlight = Stroke {
                color: node.num(85).map_or(0xffffff, colorref),
                width: (width * 0.4).max(0.5) as f32,
                dash: Vec::new(),
                alpha: 0.6,
            };
            self.push(
                Shape::Poly {
                    points: points.clone(),
                    closed: false,
                },
                None,
                Some(highlight),
                blink,
            );
        }
        self.push(
            Shape::Poly {
                points,
                closed: false,
            },
            None,
            stroke,
            blink,
        );
    }

    fn text_object(&mut self, node: &Node, g: Rect, blink: bool) {
        let text = match self.dyn_of(node, 100) {
            Some(Dyn::Text(text)) => text.clone(),
            Some(Dyn::Num(value)) => format!("{value}"),
            // A text that cannot be computed keeps the stored text (the reason is on hover).
            _ => node.text(100).unwrap_or("").to_owned(),
        };
        let text = text.replace("&&", "&");

        if let (Some(background), Some(0.0)) = (node.num(108), node.num(105)) {
            self.push(
                rect_shape(g, 0.0),
                Some(Fill::Solid {
                    color: colorref(background),
                    alpha: 1.0,
                }),
                None,
                blink,
            );
        }
        if text.is_empty() {
            return;
        }
        let size_pt = self.value(node, 103).unwrap_or(10.0);
        let color = self.value(node, 107).map_or(0, colorref);
        let align = match node.num(117).map(|v| v as i64) {
            Some(4) => Align::Centre,
            Some(2) => Align::Right,
            _ => Align::Left,
        };
        let family = node.text(101).unwrap_or("宋体").to_owned();
        self.push(
            Shape::Text {
                x: g.x as f32,
                y: g.y as f32,
                w: g.w as f32,
                h: g.h as f32,
                align,
                text,
                size_px: (size_pt * 96.0 / 72.0) as f32,
                family,
                bold: node.num(110) == Some(1.0),
                color,
            },
            None,
            None,
            blink,
        );
    }

    fn widget(&mut self, node: &Node, g: Rect, blink: bool) {
        let (x, y, w, h) = boxed(g);
        match &node.widget {
            Some(Widget::Button {
                caption,
                text_color,
                face_color,
                font_pt,
                font,
            }) => {
                // Face, white outline, dark bottom and right edge (the vendor button look).
                self.push(
                    rect_shape(g, 0.0),
                    Some(Fill::Solid {
                        color: colorref(f64::from(*face_color)),
                        alpha: 1.0,
                    }),
                    Some(Stroke {
                        color: 0xffffff,
                        width: 1.0,
                        dash: Vec::new(),
                        alpha: 1.0,
                    }),
                    blink,
                );
                self.push(
                    Shape::Poly {
                        points: vec![[x, y + h], [x + w, y + h], [x + w, y]],
                        closed: false,
                    },
                    None,
                    Some(Stroke {
                        color: 0x404040,
                        width: 1.5,
                        dash: Vec::new(),
                        alpha: 1.0,
                    }),
                    blink,
                );
                let family = if font.is_empty() { "宋体" } else { font };
                self.push(
                    Shape::Text {
                        x,
                        y,
                        w,
                        h,
                        align: Align::Centre,
                        text: caption.clone(),
                        size_px: (font_pt * 96.0 / 72.0 * 0.75) as f32,
                        family: family.to_owned(),
                        bold: false,
                        color: colorref(f64::from(*text_color)),
                    },
                    None,
                    None,
                    blink,
                );
            }
            Some(Widget::ValueBox {
                decimals,
                unit,
                font_size,
                value_color,
                background,
                ..
            }) => {
                if let Some(background) = background {
                    self.push(
                        rect_shape(g, 0.0),
                        Some(Fill::Solid {
                            color: colorref(f64::from(*background)),
                            alpha: 1.0,
                        }),
                        None,
                        blink,
                    );
                }
                // No live value: a dash in grey, never a zero.
                let (value_text, value_colour) = match self.state.get(&widget_key(node)) {
                    Some(Dyn::Num(value)) => (
                        format_value(*value, *decimals),
                        colorref(f64::from(*value_color)),
                    ),
                    _ => ("——".to_owned(), MISSING_GREY),
                };
                let size_px = (font_size * 96.0 / 72.0 * 0.8) as f32;
                let colour = colorref(f64::from(*value_color));
                self.push(
                    Shape::Text {
                        x,
                        y,
                        w: w * 0.55,
                        h,
                        align: Align::Right,
                        text: value_text,
                        size_px,
                        family: "Arial".to_owned(),
                        bold: false,
                        color: value_colour,
                    },
                    None,
                    None,
                    blink,
                );
                if !unit.is_empty() {
                    self.push(
                        Shape::Text {
                            x: x + w * 0.58,
                            y,
                            w: w * 0.42,
                            h,
                            align: Align::Left,
                            text: unit.clone(),
                            size_px: size_px * 0.7,
                            family: "Arial".to_owned(),
                            bold: false,
                            color: colour,
                        },
                        None,
                        None,
                        blink,
                    );
                }
            }
            Some(Widget::Bar { full_scale }) => {
                self.placeholder(g, 4.0, blink);
                if let (Some(value), true) = (self.dyn_widget_num(node), *full_scale > 0.0) {
                    let ratio = (value / full_scale).clamp(0.0, 1.0) as f32;
                    self.push(
                        Shape::Rect {
                            x,
                            y,
                            w: w * ratio,
                            h,
                            radius: 0.0,
                        },
                        Some(Fill::Solid {
                            color: 0x3cb371,
                            alpha: 0.85,
                        }),
                        None,
                        blink,
                    );
                }
            }
            Some(Widget::Unknown) | None => self.placeholder(g, 4.0, blink),
        }
    }

    fn dyn_widget_num(&self, node: &Node) -> Option<f64> {
        match self.state.get(&widget_key(node)) {
            Some(Dyn::Num(value)) => Some(*value),
            _ => None,
        }
    }

    /// The magenta dashed frame the vendor shows for an object it cannot draw (an image, a
    /// widget without its record).
    fn placeholder(&mut self, g: Rect, dash: f32, blink: bool) {
        self.push(
            rect_shape(g, 0.0),
            None,
            Some(Stroke {
                color: 0xff00ff,
                width: 1.0,
                dash: vec![dash, dash],
                alpha: 1.0,
            }),
            blink,
        );
    }

    fn fill_for(&self, node: &Node, kind: u32) -> Option<Fill> {
        if node.num(21) == Some(4.0) {
            if let (Some(light), Some(dark)) = (node.num(41), node.num(42)) {
                return Some(Fill::Gradient {
                    light: colorref(light),
                    dark: colorref(dark),
                    horizontal: node.num(40).unwrap_or(8.0) == 8.0,
                });
            }
        }
        if node.num(22) == Some(1.0) && node.num(21) == Some(1.0) {
            return None;
        }
        match self.value(node, 28) {
            Some(value) => Some(Fill::Solid {
                color: colorref(value),
                alpha: 1.0,
            }),
            None if kind == 11 && node.num(23) == Some(5.0) => None,
            None => Some(Fill::Solid {
                color: 0,
                alpha: 1.0,
            }),
        }
    }

    fn stroke_for(&self, node: &Node, default_width: f64) -> Option<Stroke> {
        // 80 line style: 6 = no line. 81 width, 84 colour, 80 dash pattern (2–5).
        if node.num(80) == Some(6.0) {
            return None;
        }
        let width = node.num(81).unwrap_or(default_width);
        if width <= 0.0 {
            return None;
        }
        let width = width.max(0.5) as f32;
        let unit = width.max(1.0);
        let pattern: &[f32] = match node.num(80).map(|v| v as i64) {
            Some(2) => &[4.0, 2.0],
            Some(3) => &[1.0, 2.0],
            Some(4) => &[4.0, 2.0, 1.0, 2.0],
            Some(5) => &[4.0, 2.0, 1.0, 2.0, 1.0, 2.0],
            _ => &[],
        };
        Some(Stroke {
            color: node.num(84).map_or(0, colorref),
            width,
            dash: pattern.iter().map(|d| d * unit).collect(),
            alpha: 1.0,
        })
    }
}

fn boxed(g: Rect) -> (f32, f32, f32, f32) {
    (g.x as f32, g.y as f32, g.w as f32, g.h as f32)
}

fn rect_shape(g: Rect, radius: f32) -> Shape {
    let (x, y, w, h) = boxed(g);
    Shape::Rect { x, y, w, h, radius }
}

fn ellipse_box(g: Rect) -> (f64, f64, f64, f64) {
    (g.x + g.w / 2.0, g.y + g.h / 2.0, g.w / 2.0, g.h / 2.0)
}

fn ellipse_points(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<[f32; 2]> {
    let count = (std::f64::consts::PI * rx.abs().max(ry.abs()))
        .ceil()
        .clamp(24.0, 256.0) as usize;
    (0..count)
        .map(|k| {
            let theta = std::f64::consts::TAU * k as f64 / count as f64;
            [
                (cx + rx * theta.cos()) as f32,
                (cy - ry * theta.sin()) as f32,
            ]
        })
        .collect()
}

/// Points of an arc from `start` to `end` (degrees, counter-clockwise, y up as the vendor stores
/// it), sweeping in the positive direction.
fn arc_points(cx: f64, cy: f64, rx: f64, ry: f64, start: f64, end: f64) -> Vec<[f32; 2]> {
    let sweep = (end - start).rem_euclid(360.0);
    let count = ((sweep / 4.0).ceil() as usize).clamp(8, 180);
    (0..=count)
        .map(|k| {
            let theta = (start + sweep * k as f64 / count as f64).to_radians();
            [
                (cx + rx * theta.cos()) as f32,
                (cy - ry * theta.sin()) as f32,
            ]
        })
        .collect()
}

fn shifted(points: &[(f64, f64)], shift: Offset) -> Vec<[f32; 2]> {
    points
        .iter()
        .map(|(x, y)| [(x + shift.0) as f32, (y + shift.1) as f32])
        .collect()
}

/// Box `[x, y, w, h]` of a point set, if it has any point.
fn extent(points: &[[f32; 2]]) -> Option<[f32; 4]> {
    let first = points.first()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first[0], first[1], first[0], first[1]);
    for point in points {
        min_x = min_x.min(point[0]);
        min_y = min_y.min(point[1]);
        max_x = max_x.max(point[0]);
        max_y = max_y.max(point[1]);
    }
    Some([min_x, min_y, max_x - min_x, max_y - min_y])
}

fn shape_bounds(shape: &Shape) -> [f32; 4] {
    match shape {
        Shape::Rect { x, y, w, h, .. } | Shape::Text { x, y, w, h, .. } => [*x, *y, *w, *h],
        Shape::Poly { points, .. } => extent(points).unwrap_or([0.0, 0.0, 0.0, 0.0]),
    }
}

#[cfg(test)]
mod tests {
    use super::super::dynamic::Dyn;
    use super::super::model::fixtures::{link, object, prop, sample};
    use super::super::model::Model;
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn state(entries: &[(&str, Dyn)]) -> DynState {
        DynState {
            values: entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect::<BTreeMap<_, _>>(),
            stale: Vec::new(),
        }
    }

    fn build_sample(entries: &[(&str, Dyn)]) -> Scene {
        let model = Model::parse(&sample()).expect("sample parses");
        build(&model, &state(entries))
    }

    fn solid(draw: &Draw) -> Option<Rgb> {
        match draw.fill {
            Some(Fill::Solid { color, .. }) => Some(color),
            _ => None,
        }
    }

    #[test]
    fn colorref_is_blue_green_red_and_becomes_rgb() {
        assert_eq!(colorref(0x0000ff as f64), 0xff0000, "COLORREF red");
        assert_eq!(colorref(0x00ff00 as f64), 0x00ff00);
        assert_eq!(colorref(0xff0000 as f64), 0x0000ff, "COLORREF blue");
        assert_eq!(colorref(0x123456 as f64), 0x563412);
        assert_eq!(colorref(-5.0), 0);
    }

    #[test]
    fn a_design_time_hidden_object_is_not_drawn_without_a_live_value() {
        let scene = build_sample(&[]);
        assert!(scene.hits.iter().all(|hit| hit.id != "3"));
        // The rectangle is drawn with its stored fill (255 = red in COLORREF terms, blue in
        // the stored value): colorref(255) = 0x0000ff stored as 0xff0000.
        let rect = scene
            .draws
            .iter()
            .find(|draw| matches!(draw.shape, Shape::Rect { w, .. } if w == 100.0))
            .expect("rect drawn");
        assert_eq!(solid(rect), Some(colorref(255.0)));
    }

    #[test]
    fn a_live_visibility_brings_the_hidden_object_back() {
        let scene = build_sample(&[("3/7:120", Dyn::Num(1.0))]);
        let shown = scene
            .draws
            .iter()
            .filter(|draw| matches!(draw.shape, Shape::Rect { w, .. } if w == 5.0))
            .count();
        assert_eq!(
            shown, 1,
            "the small object is drawn when its visibility says 1"
        );
    }

    #[test]
    fn live_fill_colour_replaces_the_stored_one() {
        let scene = build_sample(&[("1/7:28", Dyn::Num(0x00ff00 as f64))]);
        let rect = scene
            .draws
            .iter()
            .find(|draw| matches!(draw.shape, Shape::Rect { w, .. } if w == 100.0))
            .expect("rect drawn");
        assert_eq!(solid(rect), Some(colorref(0x00ff00 as f64)));
    }

    #[test]
    fn live_text_replaces_the_stored_text_and_a_missing_one_keeps_it() {
        let text_of = |scene: &Scene| {
            scene
                .draws
                .iter()
                .find_map(|draw| match &draw.shape {
                    Shape::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .expect("text drawn")
        };
        assert_eq!(
            text_of(&build_sample(&[("2/7:100", Dyn::Text("Title".into()))])),
            "Title"
        );
        let missing = Dyn::Missing {
            reason: "无实时值".into(),
            unsupported: false,
        };
        assert_eq!(text_of(&build_sample(&[("2/7:100", missing)])), "标题");
    }

    #[test]
    fn a_problem_is_reported_on_the_object_that_has_it() {
        let missing = Dyn::Missing {
            reason: "无实时值".into(),
            unsupported: false,
        };
        let scene = build_sample(&[("1/7:28", missing)]);
        let hit = scene.problem_at((60.0, 45.0)).expect("rect has a problem");
        assert_eq!(hit.id, "1");
        assert!(hit.reasons[0].contains("无实时值"), "{:?}", hit.reasons);
        assert_eq!(scene.stats.unavailable, 1);
        assert_eq!(scene.stats.unsupported, 0);
    }

    #[test]
    fn a_click_resolves_the_topmost_object_with_an_event() {
        let scene = build_sample(&[]);
        assert_eq!(
            scene.click_at((60.0, 45.0)).map(|h| h.id.as_str()),
            Some("1")
        );
        assert_eq!(scene.click_at((700.0, 500.0)), None);
        assert_eq!(pick_click(&["left_down".into()]), Some("left_down"));
        assert_eq!(
            pick_click(&["left_down".into(), "left_click".into()]),
            Some("left_click")
        );
        assert_eq!(pick_click(&["right_click".into()]), None);
    }

    #[test]
    fn a_live_position_moves_the_object_and_its_children() {
        let mut value = sample();
        value["objects"][0]["children"][0]["links"] = json!([link("1/7:28", 28), link("1/7:1", 1)]);
        let model = Model::parse(&value).expect("parses");
        let scene = build(&model, &state(&[("1/7:1", Dyn::Num(40.0))]));
        let rect = scene
            .draws
            .iter()
            .find(|draw| matches!(draw.shape, Shape::Rect { w, .. } if w == 100.0))
            .expect("rect drawn");
        assert_eq!(rect.bounds[0], 40.0);
        assert_eq!(rect.bounds[1], 20.0, "the y stays where it was");
    }

    #[test]
    fn a_linked_fill_ratio_draws_a_bar_from_the_bottom() {
        let mut value = sample();
        value["objects"][0]["children"][0]["props"] = json!([
            prop(28, json!(255)),
            prop(21, json!(1)),
            prop(24, json!(50)),
            prop(29, json!(65280))
        ]);
        value["objects"][0]["children"][0]["links"] =
            json!([link("1/7:24", 24), link("1/7:28", 28)]);
        let model = Model::parse(&value).expect("parses");
        let scene = build(&model, &state(&[("1/7:24", Dyn::Num(80.0))]));
        let bar = scene
            .draws
            .iter()
            .find(|draw| matches!(draw.shape, Shape::Rect { h, .. } if (h - 40.0).abs() < 1e-3))
            .expect("the 80 percent bar is drawn");
        if let Shape::Rect { y, .. } = bar.shape {
            assert!(
                (y - (20.0 + 50.0 - 40.0)).abs() < 1e-3,
                "bar starts at the bottom third"
            );
        }
        assert_eq!(solid(bar), Some(colorref(65280.0)));
    }

    #[test]
    fn a_blinking_object_is_flagged_and_counted() {
        let mut value = sample();
        value["objects"][0]["children"][0]["props"] = json!([prop(131, json!(1))]);
        let model = Model::parse(&value).expect("parses");
        let scene = build(&model, &state(&[]));
        assert_eq!(scene.stats.blinking, 1);
        assert!(scene.has_blink());
        assert!(scene.draws.iter().any(|draw| draw.blink));
    }

    #[test]
    fn a_value_box_shows_its_live_value_with_the_decimals_or_a_dash() {
        let mut value = sample();
        value["objects"][0]["children"] = json!([{
            "id": "9",
            "kind": 104,
            "kind_name": "spec",
            "geometry": {"x": 0, "y": 0, "w": 200, "h": 40},
            "props": [],
            "links": [],
            "events": [],
            "widget": {
                "type": "value_box", "tag": "T1", "decimals": 2, "unit": "kPa",
                "font_size": 12, "value_color": 255, "background": 0,
                "packed_index": 1, "bound_tag": null, "alarm_color": 0,
            },
            "children": [],
        }]);
        let model = Model::parse(&value).expect("parses");
        let texts = |scene: &Scene| -> Vec<String> {
            scene
                .draws
                .iter()
                .filter_map(|draw| match &draw.shape {
                    Shape::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        };
        let live = build(&model, &state(&[("9/widget:value", Dyn::Num(12.5))]));
        assert_eq!(texts(&live), vec!["12.50".to_owned(), "kPa".to_owned()]);
        let dash = build(&model, &state(&[]));
        assert_eq!(texts(&dash)[0], "——");
    }

    #[test]
    fn stats_count_objects_and_problem_kinds() {
        let unsupported = Dyn::Missing {
            reason: "脚本".into(),
            unsupported: true,
        };
        let scene = build_sample(&[("2/7:100", unsupported)]);
        // root, rect, text (the hidden object is not counted).
        assert_eq!(scene.stats.objects, 3);
        assert_eq!(scene.stats.unsupported, 1);
    }

    #[test]
    fn an_object_without_events_or_problems_is_not_a_hit() {
        let mut value = sample();
        value["objects"][0]["children"][1] = object("7", 31, 0.0, 0.0, 10.0, 10.0);
        let model = Model::parse(&value).expect("parses");
        let scene = build(&model, &state(&[]));
        assert!(scene.hits.iter().all(|hit| hit.id != "7"));
    }

    #[test]
    fn ellipses_and_arcs_are_sampled_and_pies_close_at_the_centre() {
        let points = ellipse_points(0.0, 0.0, 10.0, 10.0);
        assert!(points.len() >= 24);
        let arc = arc_points(0.0, 0.0, 10.0, 10.0, 0.0, 90.0);
        let first = arc.first().copied().unwrap_or([9.0, 9.0]);
        let last = arc.last().copied().unwrap_or([9.0, 9.0]);
        assert!((first[0] - 10.0).abs() < 1e-3 && first[1].abs() < 1e-3);
        // 90 degrees is the top of the picture: the vendor's angles are counter-clockwise with y
        // up, so the screen y (down) of the top is `cy - ry`.
        assert!(
            last[0].abs() < 1e-3 && (last[1] + 10.0).abs() < 1e-3,
            "{last:?}"
        );
    }
}
