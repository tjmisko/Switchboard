//! The board, in the macOS menu bar or on a Wayland layer surface: one dot or
//! bar per session. Everything here is portable (model, layout, hit-testing,
//! rasterizing, menu) and draws its rows from `present::cells`, as `bar` does,
//! so the board and every status bar agree on labels and statuses. `macos.rs`
//! and `wayland.rs` put a `Frame` on screen.

use crate::{
    bar::{
        card::{Card, Missing},
        palette::{Palette, Style},
    },
    model::status::{Status, Tone},
    present::{self, Cell, Feed, Projects, Shape as Kind},
};
use std::{
    cell::Cell as StepCell, io, net::SocketAddr, path::PathBuf, rc::Rc, sync::mpsc,
    time::SystemTime,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::run;
#[cfg(all(target_os = "linux", feature = "bar"))]
mod glyphs;
#[cfg(all(target_os = "linux", feature = "bar"))]
mod notify;
#[cfg(all(target_os = "linux", feature = "bar"))]
mod wayland;
#[cfg(all(target_os = "linux", feature = "bar"))]
mod x11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Wayland,
    X11,
}

// Wayland wins when both are set, as under XWayland.
pub fn host(wayland_display: Option<&str>, display: Option<&str>) -> Option<Host> {
    let set = |value: Option<&str>| value.is_some_and(|v| !v.is_empty());
    if set(wayland_display) {
        return Some(Host::Wayland);
    }
    if set(display) {
        return Some(Host::X11);
    }
    None
}

#[cfg(all(target_os = "linux", feature = "bar"))]
pub fn run() -> io::Result<()> {
    let var = |name| std::env::var(name).ok();
    match host(var("WAYLAND_DISPLAY").as_deref(), var("DISPLAY").as_deref()) {
        Some(Host::Wayland) => wayland::run(),
        Some(Host::X11) => x11::run(),
        None => Err(io::Error::other(
            "no display: set WAYLAND_DISPLAY or DISPLAY",
        )),
    }
}

/// Asked for a frame on every refresh tick; `None` keeps what the bar shows.
pub type Poll = Box<dyn FnMut() -> Option<Frame>>;
/// Receives clicks on the bar and choices from its menu.
pub type Act = Box<dyn Fn(Action)>;

/// Sessions drawn on the bar, as in Waybar; the menu lists all of them.
pub const MAX_SEGMENTS: usize = 10;
/// Pixel scale of the rasterized image; the menu bar is a Retina surface.
pub const SCALE: f64 = 2.;
/// Menu bar space for the whole item, as `SWITCHBOARD_BAR_WIDTH` is for Waybar. macOS
/// hides an item that does not fit beside the front app's menus, so this leaves slack
/// on a 1440-point screen.
const BOARD_WIDTH: f64 = 600.;
/// Padding the menu bar button adds on each side of the image.
const ITEM_PAD: f64 = 4.;
/// Space macOS keeps on each side of the item, beyond the length it is given.
const ITEM_MARGIN: f64 = 8.;

// Sizes are in points.
const HEIGHT: f64 = 22.;
const GAP: f64 = 5.;
const DOT: f64 = 15.;
const DOT_BORDER: f64 = 2.5;
const BAR_PAD: f64 = 9.;
const BAR_BORDER: f64 = 1.5;
const BAR_RADIUS: f64 = 6.;
pub const BAR_FONT: f64 = 12.;
const DIM: f64 = 0.4;
// The tray: circles for sessions with no window, set apart at the end of the row.
const TRAY_GAP: f64 = 8.;
const TRAY_DOT: f64 = 12.;
const TRAY_DOT_SMALL: f64 = 9.;
const LISTING: f64 = 0.3;

// The Linux strip, after the Waybar style; sizes are in points.
pub const STRIP_HEIGHT: f64 = 30.;
const STRIP_RULE: [u8; 3] = [0x45, 0x47, 0x5a];
const STRIP_RULE_ALPHA: f64 = 0.45;
const STRIP_BAR_MARGIN: f64 = 3.;
const STRIP_BAR_PAD: f64 = 10.;
const STRIP_BAR_PAD_Y: f64 = 4.;
const STRIP_BAR_EDGE: f64 = 1.;
const STRIP_BAR_REMOTE_EDGE: f64 = 3.;
const STRIP_BAR_RADIUS: f64 = 8.;
const STRIP_BAR_REST: f64 = 0.95;
const STRIP_BAR_DIM: f64 = 0.4;
const STRIP_BAR_GLOW_INNER: f64 = 6.;
const STRIP_BAR_GLOW_OUTER: f64 = 3.;
// Idle and attention bars: a resting edge of the border color this far over the
// fill.
const STRIP_BAR_REST_EDGE: f64 = 0.35;
const STRIP_LABEL_DOT: f64 = 10.;
const STRIP_LABEL_DOT_TEXT: [u8; 3] = [0xcd, 0xd6, 0xf4];
const STRIP_LABEL_DOT_GAP: f64 = 6.;
const STRIP_DOT: f64 = 10.;
const STRIP_DOT_MARGIN: f64 = 7.;
const STRIP_DOT_RING: f64 = 2.;
const STRIP_DOT_REST: f64 = 0.7;
const STRIP_DOT_DIM: f64 = 0.3;
const STRIP_DOT_GLOW: f64 = 6.;
const STRIP_DOT_GLOW_SPREAD: f64 = 1.;
// Beside dots a tray circle is smaller, so the two differ.
const STRIP_TRAY_DOT_SMALL: f64 = 7.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dots,
    Bars,
    Labels,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Mode> {
        match text {
            "dots" => Some(Mode::Dots),
            "bars" => Some(Mode::Bars),
            "labels" => Some(Mode::Labels),
            _ => None,
        }
    }
}

/// The display mode file, or the platform default when it is missing or bad.
pub fn current_mode() -> Mode {
    present::mode()
        .ok()
        .and_then(|mode| Mode::parse(&mode))
        .unwrap_or(Mode::Dots)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub selector: String,
    /// The whole label, for the menu.
    pub label: String,
    /// The label fitted to the bar, for bars.
    pub short: String,
    pub status: Status,
    pub focused: bool,
    /// Suspended or stale rows are drawn at 40% opacity.
    pub dim: bool,
    pub remote: bool,
    pub tooltip: String,
    pub card: Card,
    // Characters of the label that name the project, drawn bold.
    pub project: usize,
    pub kind: Kind,
    pub clickable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    /// False when the daemon is not publishing.
    pub up: bool,
    pub sessions: Vec<Session>,
}

pub fn model(cells: &[Cell], up: bool) -> Model {
    if !up {
        return Model {
            up,
            sessions: Vec::new(),
        };
    }
    let labels: Vec<String> = cells
        .iter()
        .filter(|cell| cell.shape != Kind::Circle)
        .take(MAX_SEGMENTS)
        .map(|cell| cell.label.clone())
        .collect();
    let width = label_budget(BOARD_WIDTH);
    let mut fitted = present::fit(&labels, width).into_iter();
    let sessions = cells
        .iter()
        .map(|cell| Session {
            selector: cell.selector.clone(),
            short: fitted.next().unwrap_or_else(|| cell.label.clone()),
            label: cell.label.clone(),
            status: cell.status,
            focused: cell.focused,
            dim: cell.dim,
            remote: cell.remote,
            tooltip: cell.tooltip.clone(),
            card: Card::of(cell, Missing::Drop),
            project: cell.project.chars().count(),
            kind: cell.shape,
            clickable: cell.clickable,
        })
        .collect();
    Model { up, sessions }
}

// The sessions with a segment of their own. Many chips never push a circle off the bar.
fn drawn(model: &Model) -> Vec<&Session> {
    let (circles, chips): (Vec<_>, Vec<_>) = model
        .sessions
        .iter()
        .partition(|session| session.kind == Kind::Circle);
    chips
        .into_iter()
        .take(MAX_SEGMENTS)
        .chain(circles.into_iter().take(MAX_SEGMENTS))
        .collect()
}

fn labels_of(sessions: &[&Session]) -> Vec<String> {
    sessions
        .iter()
        .filter(|session| session.kind != Kind::Circle)
        .map(|session| session.label.clone())
        .collect()
}

// Points the tray takes: its circles, each `side` wide with `gap`, and the space before it.
fn tray_width(sessions: &[&Session], side: f64, gap: f64) -> f64 {
    let circles = sessions.iter().filter(|s| s.kind == Kind::Circle).count();
    match circles {
        0 => 0.,
        n => n as f64 * (side + gap) + TRAY_GAP,
    }
}

// Moves the tray away from the chips before it; gives the row's new width.
fn part_tray(segments: &mut [Segment], first: Option<usize>, row: f64) -> f64 {
    match first {
        Some(first) if first > 0 => {
            for segment in &mut segments[first..] {
                segment.x += TRAY_GAP;
            }
            row + TRAY_GAP
        }
        _ => row,
    }
}

// Points for bar labels: `SWITCHBOARD_BOARD_WIDTH` when set, else `width`.
fn label_budget(width: f64) -> f64 {
    std::env::var("SWITCHBOARD_BOARD_WIDTH")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(width)
}

// Labels cut with an ellipsis, longest first, until they and `overhead` points per
// label fit in `width`; none goes below three characters.
fn fit_measured(
    labels: &[String],
    width: f64,
    overhead: f64,
    measure: &dyn Fn(&str) -> f64,
) -> Vec<String> {
    let mut kept: Vec<Vec<char>> = labels.iter().map(|label| label.chars().collect()).collect();
    let mut shown: Vec<String> = labels.to_vec();
    let mut widths: Vec<f64> = shown.iter().map(|label| measure(label)).collect();
    let room = width - overhead * labels.len() as f64;
    while widths.iter().sum::<f64>() > room {
        let longest = (0..kept.len())
            .filter(|&index| kept[index].len() > 3)
            .max_by(|&a, &b| widths[a].total_cmp(&widths[b]));
        let Some(index) = longest else {
            break;
        };
        kept[index].pop();
        let text: String = kept[index].iter().collect();
        shown[index] = format!("{}…", text.trim_end());
        widths[index] = measure(&shown[index]);
    }
    shown
}

/// A horizontal span of the image, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub x: f64,
    pub width: f64,
}

/// Lay segments of the given widths in a row; returns them and the row's width.
pub fn layout(widths: &[f64], gap: f64) -> (Vec<Segment>, f64) {
    let mut x = 0.;
    let segments = widths
        .iter()
        .map(|&width| {
            let segment = Segment { x, width };
            x += width + gap;
            segment
        })
        .collect();
    (segments, (x - gap).max(0.))
}

/// The segment under `x`; a click in a gap goes to the nearer neighbour, so
/// only clicks outside the row miss.
pub fn hit(segments: &[Segment], x: f64) -> Option<usize> {
    let last = segments.last()?;
    if !(x >= segments[0].x && x < last.x + last.width) {
        return None;
    }
    let distance = |s: &Segment| (s.x - x).max(x - (s.x + s.width)).max(0.);
    (0..segments.len()).min_by(|&a, &b| distance(&segments[a]).total_cmp(&distance(&segments[b])))
}

/// Premultiplied RGBA, row 0 at the top.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// A rounded rectangle with a border, in pixels; a square with `radius` of half
/// its side is a circle.
pub struct Shape {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub border: f64,
    pub style: Style,
    pub opacity: f64,
}

impl Image {
    pub fn new(width: usize, height: usize) -> Image {
        Image {
            width,
            height,
            rgba: vec![0; width * height * 4],
        }
    }

    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let at = (y * self.width + x) * 4;
        [
            self.rgba[at],
            self.rgba[at + 1],
            self.rgba[at + 2],
            self.rgba[at + 3],
        ]
    }

    /// This image cropped or padded with transparency on the right to `width` pixels,
    /// so a status item can show it while its length eases toward the full width.
    pub fn fit_width(&self, width: usize) -> Image {
        let mut fitted = Image::new(width, self.height);
        let row = width.min(self.width) * 4;
        for y in 0..self.height {
            let from = y * self.width * 4;
            let to = y * width * 4;
            fitted.rgba[to..to + row].copy_from_slice(&self.rgba[from..from + row]);
        }
        fitted
    }

    /// Anti-aliased by the distance from each pixel center to the shape's edge.
    pub fn draw(&mut self, shape: &Shape) {
        let (half_w, half_h) = (shape.width / 2., shape.height / 2.);
        let (cx, cy) = (shape.x + half_w, shape.y + half_h);
        let x0 = ((shape.x - 1.).floor().max(0.)) as usize;
        let y0 = ((shape.y - 1.).floor().max(0.)) as usize;
        let x1 = (((shape.x + shape.width + 1.).ceil()) as usize).min(self.width);
        let y1 = (((shape.y + shape.height + 1.).ceil()) as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                let qx = (x as f64 + 0.5 - cx).abs() - (half_w - shape.radius);
                let qy = (y as f64 + 0.5 - cy).abs() - (half_h - shape.radius);
                let outside = qx.max(0.).hypot(qy.max(0.));
                let distance = outside + qx.max(qy).min(0.) - shape.radius;
                let outer = (0.5 - distance).clamp(0., 1.);
                let inner = (0.5 - distance - shape.border).clamp(0., 1.);
                if outer == 0. {
                    continue;
                }
                let at = (y * self.width + x) * 4;
                let alpha = outer * shape.opacity;
                for channel in 0..3 {
                    let color = f64::from(shape.style.border[channel]) * (outer - inner)
                        + f64::from(shape.style.fill[channel]) * inner;
                    let below = f64::from(self.rgba[at + channel]) * (1. - alpha);
                    self.rgba[at + channel] = (color * shape.opacity + below).round() as u8;
                }
                let below = f64::from(self.rgba[at + 3]) * (1. - alpha);
                self.rgba[at + 3] = (alpha * 255. + below).round() as u8;
            }
        }
    }
}

// A rectangle in pixels: x, y, width, height.
pub type Rect = [f64; 4];

impl Image {
    // Blend `color` over each pixel at the alpha `alpha` gives for its signed distance to
    // the rounded rectangle, in pixels and negative inside; `reach` bounds it outside.
    pub fn shade(
        &mut self,
        rect: Rect,
        radius: f64,
        reach: f64,
        color: [u8; 3],
        alpha: impl Fn(f64) -> f64,
    ) {
        let [x, y, width, height] = rect;
        let (half_w, half_h) = (width / 2., height / 2.);
        let radius = radius.min(half_w).min(half_h).max(0.);
        let (cx, cy) = (x + half_w, y + half_h);
        let clamp = |v: f64, max: usize| (v.max(0.) as usize).min(max);
        let x0 = clamp((x - reach - 1.).floor(), self.width);
        let y0 = clamp((y - reach - 1.).floor(), self.height);
        let x1 = clamp((x + width + reach + 1.).ceil(), self.width);
        let y1 = clamp((y + height + reach + 1.).ceil(), self.height);
        for py in y0..y1 {
            for px in x0..x1 {
                let qx = (px as f64 + 0.5 - cx).abs() - (half_w - radius);
                let qy = (py as f64 + 0.5 - cy).abs() - (half_h - radius);
                let outside = qx.max(0.).hypot(qy.max(0.));
                let distance = outside + qx.max(qy).min(0.) - radius;
                let a = alpha(distance).clamp(0., 1.);
                if a <= 0. {
                    continue;
                }
                let at = (py * self.width + px) * 4;
                for (channel, &over) in color.iter().enumerate() {
                    let below = f64::from(self.rgba[at + channel]) * (1. - a);
                    self.rgba[at + channel] = (f64::from(over) * a + below).round() as u8;
                }
                let below = f64::from(self.rgba[at + 3]) * (1. - a);
                self.rgba[at + 3] = (a * 255. + below).round() as u8;
            }
        }
    }
}

// `from` moved `part` of the way toward `to`.
fn mix(from: [u8; 3], to: [u8; 3], part: f64) -> [u8; 3] {
    [0, 1, 2].map(|c| (f64::from(from[c]) * (1. - part) + f64::from(to[c]) * part).round() as u8)
}

// How much of a pixel at signed distance `distance` lies `inset` or more inside the edge.
fn cover(distance: f64, inset: f64) -> f64 {
    (0.5 - distance - inset).clamp(0., 1.)
}

// A blurred edge at `x`: one well before it, half at it, none `blur` past it.
fn falloff(x: f64, blur: f64) -> f64 {
    if blur <= 0. {
        return cover(x, 0.);
    }
    let t = ((x + blur) / (2. * blur)).clamp(0., 1.);
    1. - t * t * (3. - 2. * t)
}

/// Cubic ease-out of progress `t`, clamped to `0..=1`: fast at first, settling gently.
pub fn ease_out(t: f64) -> f64 {
    let t = if t.is_nan() { 1. } else { t.clamp(0., 1.) };
    1. - (1. - t).powi(3)
}

/// A small status dot for the menu, `scale` pixels per point.
pub fn dot(style: Style, scale: f64) -> Image {
    const SIDE: f64 = 10.;
    let side = (SIDE * scale).ceil();
    let mut image = Image::new(side as usize, side as usize);
    image.draw(&Shape {
        x: 0.,
        y: 0.,
        width: side,
        height: side,
        radius: side / 2.,
        border: scale,
        style,
        opacity: 1.,
    });
    image
}

/// Text for the platform to draw over the image, in points.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub x: f64,
    pub text: String,
    pub color: [u8; 4],
    pub bold: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub image: Image,
    /// Points per image pixel is `1 / scale`.
    pub scale: f64,
    pub segments: Vec<Segment>,
    /// The selector each segment focuses.
    pub targets: Vec<String>,
    pub labels: Vec<Label>,
    pub tooltip: String,
    pub menu: Vec<Entry>,
    pub model: Model,
    pub mode: Mode,
}

impl Frame {
    pub fn width_points(&self) -> f64 {
        self.image.width as f64 / self.scale
    }

    // What a click at `x` does; none off the sessions, and on one that cannot be opened.
    pub fn click(&self, x: f64) -> Option<Action> {
        let selector = self.targets.get(hit(&self.segments, x)?)?;
        let inert = self
            .model
            .sessions
            .iter()
            .any(|session| &session.selector == selector && !session.clickable);
        (!inert).then(|| Action::Focus(selector.clone()))
    }

    pub fn height_points(&self) -> f64 {
        self.image.height as f64 / self.scale
    }
}

/// Draw the board. `measure` gives the width in points of bar text.
pub fn render(model: &Model, mode: Mode, scale: f64, measure: &dyn Fn(&str) -> f64) -> Frame {
    render_in(&Palette::DEFAULT, model, mode, scale, measure)
}

pub fn render_in(
    palette: &Palette,
    model: &Model,
    mode: Mode,
    scale: f64,
    measure: &dyn Fn(&str) -> f64,
) -> Frame {
    let width = label_budget(BOARD_WIDTH);
    render_within(palette, model, mode, scale, width, measure)
}

// `render_in` with bar labels cut so the whole item takes at most `width` points.
fn render_within(
    palette: &Palette,
    model: &Model,
    mode: Mode,
    scale: f64,
    width: f64,
    measure: &dyn Fn(&str) -> f64,
) -> Frame {
    struct Cell {
        text: String,
        style: Style,
        opacity: f64,
        project: usize,
        kind: Kind,
    }
    let sessions = drawn(model);
    let side = match mode {
        Mode::Dots => TRAY_DOT_SMALL,
        Mode::Bars | Mode::Labels => TRAY_DOT,
    };
    let placeholder = (!model.up)
        .then_some("Switchboard down")
        .or(model.sessions.is_empty().then_some("no sessions"));
    let mut cells: Vec<Cell> = match placeholder {
        Some(text) => vec![Cell {
            text: text.into(),
            style: palette.style(Status::Unknown, false),
            opacity: DIM,
            project: 0,
            kind: Kind::Chip,
        }],
        None => sessions
            .iter()
            .map(|s| Cell {
                text: s.short.clone(),
                style: palette.style(s.status, s.focused),
                opacity: match s.kind {
                    Kind::Listing => LISTING,
                    _ if s.dim => DIM,
                    Kind::Chip | Kind::Circle => 1.,
                },
                project: s.project,
                kind: s.kind,
            })
            .collect(),
    };
    // Bars are cut by their measured width, so each ends where the font says it fits.
    if mode != Mode::Dots && placeholder.is_none() {
        let fitted = fit_measured(
            &labels_of(&sessions),
            width - 2. * (ITEM_PAD + ITEM_MARGIN) - tray_width(&sessions, side, GAP),
            2. * BAR_PAD + GAP,
            measure,
        );
        for (cell, text) in cells.iter_mut().zip(fitted) {
            cell.text = text;
        }
    }
    let widths: Vec<f64> = cells
        .iter()
        .map(|cell| match mode {
            _ if cell.kind == Kind::Circle => side,
            Mode::Dots => DOT,
            Mode::Bars | Mode::Labels => measure(&cell.text) + 2. * BAR_PAD,
        })
        .collect();
    let (mut segments, total) = layout(&widths, GAP);
    let tray = cells.iter().position(|cell| cell.kind == Kind::Circle);
    let total = part_tray(&mut segments, tray, total);
    let mut image = Image::new(
        (total * scale).ceil() as usize,
        (HEIGHT * scale).round() as usize,
    );
    let mut labels = Vec::new();
    for (cell, segment) in cells.iter().zip(&segments) {
        let circle = cell.kind == Kind::Circle;
        let (side, border, radius) = match mode {
            _ if circle => (side, DOT_BORDER, side / 2.),
            Mode::Dots => (DOT, DOT_BORDER, DOT / 2.),
            Mode::Bars | Mode::Labels => (HEIGHT, BAR_BORDER, BAR_RADIUS),
        };
        image.draw(&Shape {
            x: segment.x * scale,
            y: (HEIGHT - side) / 2. * scale,
            width: segment.width * scale,
            height: side * scale,
            radius: radius * scale,
            border: border * scale,
            style: cell.style,
            opacity: cell.opacity,
        });
        if mode != Mode::Dots && !circle {
            let [r, g, b] = palette.text;
            labels.push(Label {
                x: segment.x + BAR_PAD,
                text: cell.text.clone(),
                color: [r, g, b, (cell.opacity * 255.).round() as u8],
                bold: cell.project,
            });
        }
    }
    let (segments, targets) = match placeholder {
        Some(_) => (Vec::new(), Vec::new()),
        None => (
            segments,
            sessions.iter().map(|s| s.selector.clone()).collect(),
        ),
    };
    Frame {
        image,
        scale,
        segments,
        targets,
        labels,
        tooltip: tooltip(model),
        menu: Vec::new(),
        model: model.clone(),
        mode,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strip {
    // In points.
    pub width: f64,
    pub height: f64,
    // The label font size.
    pub font: f64,
    // At the bottom of the output, so the rule runs along the top.
    pub bottom: bool,
}

// A strip bar's height: a line of `font`-point text, its padding and border.
fn bar_height(font: f64) -> f64 {
    (font * 7. / 6. - 1e-9).ceil() + 2. * (STRIP_BAR_PAD_Y + STRIP_BAR_EDGE)
}

// The strip's height in points for `font`-point labels, never below `STRIP_HEIGHT`.
pub fn strip_points(font: f64) -> f64 {
    (bar_height(font) + 2. * STRIP_BAR_MARGIN).max(STRIP_HEIGHT)
}

// Where a row `row` points wide starts so it is centered in `width`, on a whole pixel
// at `scale`; 0 when it does not fit.
fn center_offset(width: f64, row: f64, scale: f64) -> f64 {
    if row >= width || scale <= 0. {
        return 0.;
    }
    ((width - row) / 2. * scale).round() / scale
}

// The drawn bar or dot inside a strip segment, without its margins.
pub fn strip_box(mode: Mode, segment: Segment) -> Segment {
    let margin = match mode {
        Mode::Dots => STRIP_DOT_MARGIN,
        Mode::Bars | Mode::Labels => STRIP_BAR_MARGIN,
    };
    Segment {
        x: segment.x + margin,
        width: (segment.width - 2. * margin).max(0.),
    }
}

// The strip is not shown while the daemon is up with no sessions.
pub fn strip_hidden(model: &Model) -> bool {
    model.up && model.sessions.is_empty()
}

// The board as the Linux strip: the row on a background the strip's width, all three modes
// styled after the Waybar bars.
pub fn render_strip(
    palette: &Palette,
    model: &Model,
    mode: Mode,
    scale: f64,
    strip: Strip,
    measure: &dyn Fn(&str) -> f64,
) -> Frame {
    struct Cell {
        text: String,
        status: Status,
        focused: bool,
        dim: bool,
        remote: bool,
        project: usize,
        kind: Kind,
    }
    let sessions = drawn(model);
    let side = match mode {
        Mode::Dots => STRIP_TRAY_DOT_SMALL,
        Mode::Bars | Mode::Labels => STRIP_DOT,
    };
    let placeholder = (!model.up).then_some("Switchboard down");
    let mut cells: Vec<Cell> = match placeholder {
        Some(text) => vec![Cell {
            text: text.into(),
            status: Status::Unknown,
            focused: false,
            dim: true,
            remote: false,
            project: 0,
            kind: Kind::Chip,
        }],
        None => sessions
            .iter()
            .map(|s| Cell {
                text: s.short.clone(),
                status: s.status,
                focused: s.focused,
                dim: s.dim,
                remote: s.remote,
                project: s.project,
                kind: s.kind,
            })
            .collect(),
    };
    let dot = match mode {
        Mode::Labels => STRIP_LABEL_DOT + STRIP_LABEL_DOT_GAP,
        _ => 0.,
    };
    if mode != Mode::Dots && placeholder.is_none() {
        let overhead = 2. * (STRIP_BAR_PAD + STRIP_BAR_EDGE + STRIP_BAR_MARGIN) + dot;
        let width = label_budget(strip.width) - tray_width(&sessions, side, 2. * STRIP_DOT_MARGIN);
        let fitted = fit_measured(&labels_of(&sessions), width, overhead, measure);
        for (cell, text) in cells.iter_mut().zip(fitted) {
            cell.text = text;
        }
    }
    let any_focused = cells.iter().any(|cell| cell.focused);
    let bar_box = |text: &str| measure(text) + 2. * (STRIP_BAR_PAD + STRIP_BAR_EDGE);
    let widths: Vec<f64> = cells
        .iter()
        .map(|cell| match mode {
            _ if cell.kind == Kind::Circle => side + 2. * STRIP_DOT_MARGIN,
            Mode::Dots => STRIP_DOT + 2. * STRIP_DOT_MARGIN,
            Mode::Bars => bar_box(&cell.text) + 2. * STRIP_BAR_MARGIN,
            Mode::Labels => bar_box(&cell.text) + dot + 2. * STRIP_BAR_MARGIN,
        })
        .collect();
    let (mut segments, row) = layout(&widths, 0.);
    let tray = cells.iter().position(|cell| cell.kind == Kind::Circle);
    let row = part_tray(&mut segments, tray, row);
    let offset = center_offset(strip.width, row, scale);
    for segment in &mut segments {
        segment.x += offset;
    }
    let mut image = Image::new(
        // less a hair, so float noise does not add a column
        (strip.width * scale - 1e-6).ceil().max(0.) as usize,
        (strip.height * scale - 1e-6).ceil().max(0.) as usize,
    );
    let full = [0., 0., image.width as f64, image.height as f64];
    image.shade(full, 0., 0., palette.background, |_| 1.);
    let rule_y = if strip.bottom {
        0.
    } else {
        image.height as f64 - scale
    };
    image.shade([0., rule_y, full[2], scale], 0., 0., STRIP_RULE, |d| {
        STRIP_RULE_ALPHA * cover(d, 0.)
    });
    let mut labels = Vec::new();
    for (cell, segment) in cells.iter().zip(&segments) {
        let shades = palette.shades(cell.status);
        let focus = cell.focused && !cell.dim;
        let (shape, side) = match cell.kind {
            Kind::Circle => (Mode::Dots, side),
            Kind::Chip | Kind::Listing => (mode, STRIP_DOT),
        };
        let fade = match cell.kind {
            Kind::Listing => LISTING,
            Kind::Chip | Kind::Circle => 1.,
        };
        match shape {
            Mode::Dots => {
                let rest = any_focused && !cell.focused && cell.kind == Kind::Chip;
                let opacity = if cell.dim {
                    STRIP_DOT_DIM
                } else if rest {
                    STRIP_DOT_REST
                } else {
                    fade
                };
                let side = side * scale;
                let rect = [
                    (segment.x + STRIP_DOT_MARGIN) * scale,
                    (image.height as f64 - side) / 2.,
                    side,
                    side,
                ];
                let edge = shades.border;
                if focus {
                    let strength = if cell.status.tone() == Tone::Muted {
                        0.5
                    } else {
                        0.7
                    };
                    let (blur, spread) = (STRIP_DOT_GLOW * scale, STRIP_DOT_GLOW_SPREAD * scale);
                    image.shade(rect, side / 2., blur + spread, edge, |d| {
                        strength * falloff(d - spread, blur) * (1. - cover(d, 0.))
                    });
                }
                let ring = STRIP_DOT_RING * scale;
                image.shade(rect, side / 2., 0., edge, |d| {
                    let body = if cell.remote {
                        cover(d, 0.) - cover(d, ring)
                    } else {
                        cover(d, 0.)
                    };
                    opacity * body
                });
            }
            Mode::Labels => {
                let opacity = if cell.dim { STRIP_BAR_DIM } else { fade };
                let bar = bar_height(strip.font);
                if focus {
                    let rect = [
                        (segment.x + STRIP_BAR_MARGIN) * scale,
                        ((strip.height - bar) / 2. * scale).round(),
                        (segment.width - 2. * STRIP_BAR_MARGIN) * scale,
                        bar * scale,
                    ];
                    let line = STRIP_BAR_EDGE * scale;
                    image.shade(rect, STRIP_BAR_RADIUS * scale, 0., shades.focus, |d| {
                        cover(d, 0.) - cover(d, line)
                    });
                }
                let side = STRIP_LABEL_DOT * scale;
                let left = segment.x + STRIP_BAR_MARGIN + STRIP_BAR_EDGE + STRIP_BAR_PAD;
                let rect = [
                    (left * scale).round(),
                    ((image.height as f64 - side) / 2.).round(),
                    side,
                    side,
                ];
                let ring = 1.5 * scale;
                image.shade(rect, side / 2., 0., shades.focus, |d| {
                    let body = if cell.remote {
                        cover(d, 0.) - cover(d, ring)
                    } else {
                        cover(d, 0.)
                    };
                    opacity * body
                });
                let ink = match (cell.dim, focus) {
                    (true, _) => palette.muted.border,
                    (false, true) => STRIP_LABEL_DOT_TEXT,
                    (false, false) => palette.muted.focus,
                };
                let [r, g, b] = ink;
                labels.push(Label {
                    x: left + dot,
                    text: cell.text.clone(),
                    color: [r, g, b, (opacity * 255.).round() as u8],
                    bold: cell.project,
                });
            }
            Mode::Bars => {
                let opacity = if cell.dim { STRIP_BAR_DIM } else { fade };
                let bar = bar_height(strip.font);
                let rect = [
                    (segment.x + STRIP_BAR_MARGIN) * scale,
                    (strip.height - bar) / 2. * scale,
                    (segment.width - 2. * STRIP_BAR_MARGIN) * scale,
                    bar * scale,
                ];
                let radius = STRIP_BAR_RADIUS * scale;
                let quiet = matches!(cell.status.tone(), Tone::Idle | Tone::Attention) && !cell.dim;
                let edge_color = match (focus, quiet) {
                    (true, _) => shades.focus,
                    (false, true) => mix(shades.fill, shades.border, STRIP_BAR_REST_EDGE),
                    (false, false) => shades.border,
                };
                let (inner, outer) = match cell.status.tone() {
                    Tone::Attention => (0.40, 0.60),
                    Tone::Muted => (0.30, 0.50),
                    _ => (0.35, 0.55),
                };
                let edge = if cell.remote {
                    STRIP_BAR_REMOTE_EDGE
                } else {
                    STRIP_BAR_EDGE
                } * scale;
                if focus {
                    let blur = STRIP_BAR_GLOW_OUTER * scale;
                    image.shade(rect, radius, blur, shades.focus, |d| {
                        outer * falloff(d, blur) * (1. - cover(d, 0.))
                    });
                }
                let rest = if focus { 1. } else { STRIP_BAR_REST };
                image.shade(rect, radius, 0., shades.fill, |d| {
                    opacity * rest * cover(d, edge)
                });
                let line = STRIP_BAR_EDGE * scale;
                image.shade(rect, radius, 0., edge_color, |d| {
                    let ring = cover(d, 0.) - cover(d, line);
                    let second = if cell.remote {
                        cover(d, edge - line) - cover(d, edge)
                    } else {
                        0.
                    };
                    opacity * (ring + second)
                });
                if focus {
                    let blur = STRIP_BAR_GLOW_INNER * scale;
                    image.shade(rect, radius, 0., shades.focus, |d| {
                        inner * falloff(-d - edge, blur) * cover(d, edge)
                    });
                }
                let ink = if cell.dim {
                    palette.muted.border
                } else {
                    palette.text
                };
                let [r, g, b] = ink;
                labels.push(Label {
                    x: segment.x + STRIP_BAR_MARGIN + STRIP_BAR_EDGE + STRIP_BAR_PAD,
                    text: cell.text.clone(),
                    color: [r, g, b, (opacity * 255.).round() as u8],
                    bold: cell.project,
                });
            }
        }
    }
    let (segments, targets) = match placeholder {
        Some(_) => (Vec::new(), Vec::new()),
        None => (
            segments,
            sessions.iter().map(|s| s.selector.clone()).collect(),
        ),
    };
    Frame {
        image,
        scale,
        segments,
        targets,
        labels,
        tooltip: tooltip(model),
        menu: Vec::new(),
        model: model.clone(),
        mode,
    }
}

fn tooltip(model: &Model) -> String {
    if !model.up {
        return "Switchboard is not running".into();
    }
    match model.sessions.iter().find(|s| s.focused) {
        Some(focused) => focused.tooltip.clone(),
        None if model.sessions.is_empty() => "no sessions".into(),
        None => model
            .sessions
            .iter()
            .map(|s| s.tooltip.replace('\n', " · "))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Focus(String),
    Attention,
    ToggleMode,
    Dashboard,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub title: String,
    /// None for a disabled line.
    pub action: Option<Action>,
    pub checked: bool,
    /// The status dot shown beside a session.
    pub dot: Option<Style>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Separator,
    Item(Item),
}

/// `attention` is the hotkey to show beside Attention; `dashboard` adds the
/// Open dashboard item.
pub fn menu(model: &Model, mode: Mode, attention: Option<&str>, dashboard: bool) -> Vec<Entry> {
    menu_in(&Palette::DEFAULT, model, mode, attention, dashboard)
}

pub fn menu_in(
    palette: &Palette,
    model: &Model,
    mode: Mode,
    attention: Option<&str>,
    dashboard: bool,
) -> Vec<Entry> {
    let item = |title: &str, action: Option<Action>| {
        Entry::Item(Item {
            title: title.into(),
            action,
            checked: false,
            dot: None,
        })
    };
    let mut entries: Vec<Entry> = model
        .sessions
        .iter()
        .map(|s| {
            Entry::Item(Item {
                title: match s.kind {
                    Kind::Chip | Kind::Circle => format!("{}  ·  {}", s.label, s.status.name()),
                    Kind::Listing => s.label.clone(),
                },
                action: s.clickable.then(|| Action::Focus(s.selector.clone())),
                checked: s.focused,
                dot: Some(palette.style(s.status, s.focused)),
            })
        })
        .collect();
    if entries.is_empty() {
        entries.push(item(
            if model.up {
                "No sessions"
            } else {
                "Switchboard down"
            },
            None,
        ));
    }
    entries.push(Entry::Separator);
    entries.push(item(
        &match attention {
            Some(combo) => format!("Attention  ({combo})"),
            None => "Attention".into(),
        },
        Some(Action::Attention),
    ));
    entries.push(item(
        match mode {
            Mode::Dots => "Show bars",
            Mode::Bars => "Show labels",
            Mode::Labels => "Show dots",
        },
        Some(Action::ToggleMode),
    ));
    if dashboard {
        entries.push(item("Open dashboard", Some(Action::Dashboard)));
    }
    entries
}

/// How much of the board's width each shrink step keeps; the step after these draws dots.
const FIT_WIDTHS: [f64; 3] = [1., 0.75, 0.5];
const FIT_DOTS: usize = FIT_WIDTHS.len();
/// How long the item must stay hidden before it shrinks, so a redraw is not taken for one.
const FIT_HIDDEN_SECONDS: f64 = 0.5;
/// Hidden this long as dots, the item is hidden for a reason other than its width.
const FIT_GIVE_UP_SECONDS: f64 = 2.;
/// How long the step found for an app is trusted before the full width is tried again.
const FIT_TRUST_SECONDS: f64 = 600.;

/// What the menu bar says about the item once it has settled at a width.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub visible: bool,
    /// The x of the item's right edge on screen.
    pub right: f64,
    /// The pid of the app in front.
    pub front: i32,
    pub display: i32,
}

/// Finds the widest board the menu bar shows. macOS hides an item that does not fit
/// beside the front app's menus and does not say how much space there is, so this
/// shrinks a hidden board step by step and remembers the step that fits each app.
///
/// A hidden item still counts as visible when it is wide enough to reach the items on
/// its right. It is parked against the menus then, so its right edge is past the one a
/// shown item always has. Dots are drawn first to learn that edge.
#[derive(Debug)]
pub struct Fit {
    step: usize,
    front: i32,
    display: i32,
    edge: Option<f64>,
    hidden_since: Option<f64>,
    gave_up: bool,
    /// The step for each front app, by pid, and when it was found.
    known: std::collections::HashMap<i32, (usize, f64)>,
}

impl Default for Fit {
    fn default() -> Fit {
        Fit {
            step: FIT_DOTS,
            front: 0,
            display: 0,
            edge: None,
            hidden_since: None,
            gave_up: false,
            known: std::collections::HashMap::new(),
        }
    }
}

impl Fit {
    pub fn step(&self) -> usize {
        self.step
    }

    /// Take in how the item drawn at `step` looks at `now` seconds; `step` is then the
    /// one to draw next.
    pub fn observe(&mut self, seen: Seen, now: f64) {
        self.known
            .retain(|_, (_, found)| now - *found < FIT_TRUST_SECONDS);
        let drawn = self.step;
        if seen.display != self.display {
            *self = Fit {
                display: seen.display,
                front: seen.front,
                ..Fit::default()
            };
        } else if seen.front != self.front {
            self.front = seen.front;
            self.hidden_since = None;
            self.gave_up = false;
            if self.edge.is_some() {
                self.step = self.known.get(&seen.front).map_or(0, |(step, _)| *step);
            }
        }
        if self.step != drawn {
            return;
        }
        if self.step == FIT_DOTS {
            self.observe_dots(seen, now);
            return;
        }
        let past = self.edge.map_or(0., |edge| seen.right - edge);
        if seen.visible && past.abs() <= 1. {
            self.hidden_since = None;
            return;
        }
        if now - *self.hidden_since.get_or_insert(now) < FIT_HIDDEN_SECONDS {
            return;
        }
        self.hidden_since = None;
        // Visible but short of the edge: items came in on the right, so learn it again.
        if seen.visible && past < 0. {
            self.step = FIT_DOTS;
            return;
        }
        self.step += 1;
        self.known.insert(self.front, (self.step, now));
    }

    // Dots teach the edge. When it moved, or the item was hidden by a full-screen app
    // or a locked screen, what was found before may be wrong, so try the full width.
    fn observe_dots(&mut self, seen: Seen, now: f64) {
        if !seen.visible {
            if now - *self.hidden_since.get_or_insert(now) >= FIT_GIVE_UP_SECONDS {
                self.gave_up = true;
                self.known.remove(&self.front);
            }
            return;
        }
        self.hidden_since = None;
        let moved = self.edge.is_none_or(|edge| (seen.right - edge).abs() > 1.);
        self.edge = Some(seen.right);
        if std::mem::take(&mut self.gave_up) || moved {
            self.step = 0;
            self.known.remove(&self.front);
        }
    }
}

/// What a drawn frame depends on: feed version, display mode, publisher identity, and
/// when the project names last changed, so a rename redraws.
/// Focus is rewritten without a new version, so the focused session is part of it too,
/// and so is the `Fit` step.
type Shown = (
    Option<u64>,
    Mode,
    Option<(i32, u64)>,
    Option<SystemTime>,
    Option<String>,
    usize,
);

/// Re-reads `live.json` when it changes and renders when what is drawn changes.
pub struct Board {
    feed: PathBuf,
    attention: Option<String>,
    dashboard: bool,
    measure: Box<dyn Fn(&str) -> f64>,
    scale: f64,
    stamp: Option<crate::sys::FileStamp>,
    latest: Feed,
    shown: Option<Shown>,
    // When the sessions change shape with no new feed.
    due: Option<i64>,
    step: Rc<StepCell<usize>>,
}

impl Board {
    pub fn new(
        feed: PathBuf,
        attention: Option<String>,
        dashboard: bool,
        measure: Box<dyn Fn(&str) -> f64>,
    ) -> Board {
        Board {
            feed,
            attention,
            dashboard,
            measure,
            scale: SCALE,
            stamp: None,
            latest: Feed::default(),
            shown: None,
            due: None,
            step: Rc::default(),
        }
    }

    // Pixels per point of the frames it renders; `SCALE` until set.
    pub fn at_scale(mut self, scale: f64) -> Board {
        self.scale = scale;
        self
    }

    /// The `Fit` step to draw at, for the platform to set.
    pub fn step(&self) -> Rc<StepCell<usize>> {
        self.step.clone()
    }

    fn refresh_view(&mut self) {
        let stamp = crate::sys::file_stamp(&self.feed);
        if stamp == self.stamp && stamp.is_some() {
            return;
        }
        self.stamp = stamp;
        self.latest = stamp
            .and_then(|_| present::read(&self.feed).ok())
            .unwrap_or_default();
    }

    /// A new frame when the version, the mode, or the publisher's liveness changed.
    pub fn poll(&mut self, mode: Mode) -> Option<Frame> {
        self.refresh_view();
        let owner = present::live_owner(&self.latest);
        let key = (
            Some(self.latest.version),
            mode,
            owner.map(|o| (o.pid, o.starttime)),
            std::fs::metadata(crate::names::path())
                .and_then(|m| m.modified())
                .ok(),
            self.latest
                .rows
                .iter()
                .find(|row| row.focused)
                .map(|row| row.selector.clone()),
            self.step.get(),
        );
        let now = chrono::Utc::now().timestamp_millis();
        if self.shown.as_ref() == Some(&key) && self.due.is_none_or(|due| now < due) {
            return None;
        }
        self.shown = Some(key);
        self.due = present::next_change(&self.latest, now);
        let cells = present::cells(&self.latest, &Projects::load(), now);
        let model = model(&cells, owner.is_some());
        let (drawn, share) = match FIT_WIDTHS.get(self.step.get()) {
            Some(share) => (mode, *share),
            None => (Mode::Dots, 1.),
        };
        let mut frame = render_within(
            &Palette::DEFAULT,
            &model,
            drawn,
            self.scale,
            label_budget(BOARD_WIDTH) * share,
            &*self.measure,
        );
        frame.menu = menu(&model, mode, self.attention.as_deref(), self.dashboard);
        Some(frame)
    }
}

pub fn wire(
    mut board: Board,
    commands: mpsc::SyncSender<String>,
    dashboard: Option<SocketAddr>,
    open: impl Fn(&str) -> io::Result<()> + 'static,
) -> (Poll, Act) {
    let poll = move || board.poll(current_mode());
    let act = move |action| match action {
        Action::Focus(selector) => {
            let _ = commands.try_send(format!("focus {selector}"));
        }
        Action::Attention => {
            let _ = commands.try_send("attention".into());
        }
        Action::ToggleMode => {
            if let Err(error) = present::set_mode("toggle") {
                eprintln!("switchboard ui: display mode: {error}");
            }
        }
        Action::Dashboard => {
            if let Some(address) = dashboard
                && let Err(error) = open(&format!("http://{address}"))
            {
                eprintln!("switchboard ui: open dashboard: {error}");
            }
        }
    };
    (Box::new(poll), Box::new(act))
}

#[cfg(test)]
#[path = "../../tests/common/scratch.rs"]
mod scratch_helper;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::palette::style;
    use crate::process;
    use serde_json::json;
    use std::cell::RefCell;

    fn session(label: &str, status: &str, focused: bool) -> Session {
        Session {
            selector: format!("sel-{label}"),
            label: label.into(),
            short: label.into(),
            status: Status::from_name(status),
            focused,
            dim: status == "suspended",
            remote: false,
            tooltip: format!("{label}\n{status}"),
            card: Card::default(),
            project: 0,
            kind: Kind::Chip,
            clickable: true,
        }
    }

    fn up(sessions: Vec<Session>) -> Model {
        Model { up: true, sessions }
    }

    fn chars(text: &str) -> f64 {
        text.chars().count() as f64 * 6.
    }

    fn striped(width: usize, height: usize) -> Image {
        let mut image = Image::new(width, height);
        for (i, byte) in image.rgba.iter_mut().enumerate() {
            *byte = (i % 251) as u8 + 1;
        }
        image
    }

    #[test]
    fn should_keep_the_left_columns_when_fitting_to_a_narrower_width() {
        let image = striped(5, 3);
        let fitted = image.fit_width(2);
        assert_eq!((fitted.width, fitted.height), (2, 3));
        for y in 0..3 {
            for x in 0..2 {
                assert_eq!(fitted.pixel(x, y), image.pixel(x, y));
            }
        }
    }

    #[test]
    fn should_pad_with_transparency_when_fitting_to_a_wider_width() {
        let image = striped(2, 3);
        let fitted = image.fit_width(4);
        assert_eq!((fitted.width, fitted.height), (4, 3));
        for y in 0..3 {
            assert_eq!(fitted.pixel(1, y), image.pixel(1, y));
            assert_eq!(fitted.pixel(2, y), [0, 0, 0, 0]);
            assert_eq!(fitted.pixel(3, y), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn should_return_an_empty_image_when_fitting_to_zero_or_from_empty() {
        assert_eq!(striped(3, 2).fit_width(0).rgba.len(), 0);
        let grown = Image::new(0, 2).fit_width(3);
        assert_eq!(grown, Image::new(3, 2));
        assert_eq!(striped(3, 2).fit_width(3), striped(3, 2));
    }

    #[test]
    fn should_ease_from_zero_to_one_monotonically_when_progress_advances() {
        assert_eq!(ease_out(0.), 0.);
        assert_eq!(ease_out(1.), 1.);
        assert!(ease_out(0.5) > 0.5, "ease-out leads the linear ramp");
        let steps: Vec<f64> = (0..=20).map(|i| ease_out(f64::from(i) / 20.)).collect();
        assert!(steps.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn should_clamp_progress_when_it_is_out_of_range_or_nan() {
        assert_eq!(ease_out(-3.), 0.);
        assert_eq!(ease_out(7.), 1.);
        assert_eq!(ease_out(f64::NAN), 1.);
        assert_eq!(ease_out(f64::INFINITY), 1.);
    }

    #[test]
    fn should_place_segments_left_to_right_when_laying_out() {
        let (segments, total) = layout(&[10., 20., 10.], 4.);
        assert_eq!(segments[0], Segment { x: 0., width: 10. });
        assert_eq!(segments[1], Segment { x: 14., width: 20. });
        assert_eq!(segments[2], Segment { x: 38., width: 10. });
        assert_eq!(total, 48.);
        assert_eq!(layout(&[], 4.), (vec![], 0.));
    }

    #[test]
    fn should_find_the_segment_when_x_is_inside_one() {
        let (segments, _) = layout(&[10., 20., 10.], 4.);
        assert_eq!(hit(&segments, 0.), Some(0));
        assert_eq!(hit(&segments, 9.9), Some(0));
        assert_eq!(hit(&segments, 20.), Some(1));
        assert_eq!(hit(&segments, 47.9), Some(2));
    }

    #[test]
    fn should_pick_the_nearer_segment_when_x_is_in_a_gap() {
        let (segments, _) = layout(&[10., 20., 10.], 4.);
        assert_eq!(hit(&segments, 11.), Some(0));
        assert_eq!(hit(&segments, 13.), Some(1));
        assert_eq!(hit(&segments, 35.), Some(1));
        assert_eq!(hit(&segments, 37.5), Some(2));
    }

    #[test]
    fn should_find_no_segment_when_x_is_outside_the_row() {
        let (segments, _) = layout(&[10., 20., 10.], 4.);
        for x in [48., 100., -0.1, f64::NAN] {
            assert_eq!(hit(&segments, x), None, "{x}");
        }
        assert_eq!(hit(&[], 1.), None);
    }

    fn dot_image(style: Style, opacity: f64) -> Image {
        let mut image = Image::new(36, 36);
        image.draw(&Shape {
            x: 0.,
            y: 0.,
            width: 36.,
            height: 36.,
            radius: 18.,
            border: 6.,
            style,
            opacity,
        });
        image
    }

    #[test]
    fn should_fill_the_center_with_the_status_fill_when_drawing_a_dot() {
        let image = dot_image(style(Status::Working, false), 1.);
        assert_eq!(image.pixel(18, 18), [0x22, 0x58, 0x2f, 255]);
        assert_eq!(
            dot_image(style(Status::Idle, false), 1.).pixel(18, 18),
            [0x60, 0x4a, 0x1c, 255]
        );
        assert_eq!(
            dot_image(style(Status::Permission, false), 1.).pixel(18, 18),
            [0x5a, 0x1e, 0x1e, 255]
        );
        assert_eq!(
            dot_image(style(Status::Limited, false), 1.).pixel(18, 18),
            [0x60, 0x4a, 0x1c, 255]
        );
    }

    #[test]
    fn should_draw_the_border_when_the_pixel_is_inside_the_ring() {
        let image = dot_image(style(Status::Working, false), 1.);
        assert_eq!(image.pixel(18, 2), [0x3f, 0xb9, 0x50, 255]);
        assert_eq!(image.pixel(2, 18), [0x3f, 0xb9, 0x50, 255]);
    }

    #[test]
    fn should_use_the_focused_border_when_the_session_is_focused() {
        assert_eq!(
            dot_image(style(Status::Working, true), 1.).pixel(18, 2)[..3],
            [0x8c, 0xd5, 0x96]
        );
        assert_eq!(
            dot_image(style(Status::Idle, true), 1.).pixel(18, 2)[..3],
            [0xe4, 0xc2, 0x7a]
        );
        assert_eq!(
            dot_image(style(Status::Permission, true), 1.).pixel(18, 2)[..3],
            [0xec, 0x80, 0x80]
        );
        assert_eq!(
            dot_image(style(Status::Unknown, true), 1.).pixel(18, 2)[..3],
            [0x8b, 0x8b, 0xa8]
        );
        assert_eq!(
            dot_image(style(Status::Working, true), 1.).pixel(18, 18)[..3],
            [0x22, 0x58, 0x2f]
        );
    }

    #[test]
    fn should_treat_delegating_like_working_when_choosing_colors() {
        assert_eq!(
            style(Status::Delegating, false),
            style(Status::Working, false)
        );
    }

    #[test]
    fn should_draw_every_status_in_its_tone_colors_when_choosing_colors() {
        for focused in [false, true] {
            assert_eq!(
                style(Status::Waiting, focused),
                style(Status::Working, focused)
            );
            assert_eq!(
                style(Status::Scheduled, focused),
                style(Status::Idle, focused)
            );
            assert_eq!(
                style(Status::Limited, focused),
                style(Status::Idle, focused)
            );
            assert_eq!(
                style(Status::Suspended, focused),
                style(Status::Unknown, focused)
            );
        }
    }

    #[test]
    fn should_leave_the_corners_transparent_when_drawing_a_dot() {
        let image = dot_image(style(Status::Working, false), 1.);
        for (x, y) in [(0, 0), (35, 0), (0, 35), (35, 35)] {
            assert_eq!(image.pixel(x, y), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn should_blend_the_edge_when_the_dot_is_anti_aliased() {
        let image = dot_image(style(Status::Working, false), 1.);
        let alpha = image.pixel(4, 6)[3];
        assert!(alpha > 0 && alpha < 255, "{alpha}");
    }

    #[test]
    fn should_draw_at_forty_percent_when_the_opacity_is_dim() {
        let image = dot_image(style(Status::Working, false), DIM);
        // 0.4 of the fill, premultiplied, at 0.4 alpha
        assert_eq!(image.pixel(18, 18), [14, 35, 19, 102]);
        assert_eq!(image.pixel(0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn should_draw_a_dim_dot_when_the_session_is_suspended_or_stale() {
        let model = up(vec![
            session("a", "working", false),
            session("b", "suspended", false),
        ]);
        let frame = render(&model, Mode::Dots, 2., &chars);
        let second = frame.segments[1];
        let at = (second.x + second.width / 2.) * 2.;
        assert_eq!(frame.image.pixel(at as usize, 18)[3], 102);
        assert_eq!(frame.image.pixel(18, 18)[3], 255);
    }

    #[test]
    fn should_make_one_segment_per_session_when_rendering_dots() {
        let model = up(vec![
            session("a", "idle", true),
            session("b", "working", false),
        ]);
        let frame = render(&model, Mode::Dots, 2., &chars);
        assert_eq!(frame.segments.len(), 2);
        assert_eq!(frame.targets, ["sel-a", "sel-b"]);
        assert_eq!(frame.image.height, (HEIGHT * 2.) as usize);
        assert_eq!(frame.image.width as f64, (2. * DOT + GAP) * 2.);
        assert!(frame.labels.is_empty());
        assert_eq!(frame.image.pixel(15, 18)[..3], [0x60, 0x4a, 0x1c]);
    }

    #[test]
    fn should_size_bars_by_their_text_when_rendering_bars() {
        let model = up(vec![
            session("ab", "idle", false),
            session("abcdef", "idle", false),
        ]);
        let frame = render(&model, Mode::Bars, 2., &chars);
        assert_eq!(frame.segments[0].width, 12. + 2. * BAR_PAD);
        assert_eq!(frame.segments[1].width, 36. + 2. * BAR_PAD);
        assert_eq!(frame.labels.len(), 2);
        assert_eq!(frame.labels[0].x, BAR_PAD);
        assert_eq!(frame.labels[0].text, "ab");
        assert_eq!(frame.labels[0].color[3], 255);
    }

    #[test]
    fn should_keep_every_character_that_fits_when_a_bar_label_is_too_long() {
        let model = up(vec![session(&"a".repeat(200), "idle", false)]);
        let frame = render(&model, Mode::Bars, 2., &chars);
        let text = &frame.labels[0].text;
        let used = chars(text) + 2. * BAR_PAD + GAP + 2. * (ITEM_PAD + ITEM_MARGIN);
        assert!(text.ends_with('…'));
        assert!(
            used <= BOARD_WIDTH && used + chars("a") > BOARD_WIDTH,
            "{used}"
        );
    }

    #[test]
    fn should_keep_the_padded_item_within_its_width_when_bar_labels_are_long() {
        for count in [1, 2, 3, 7, MAX_SEGMENTS] {
            let sessions = (0..count)
                .map(|_| session(&"a".repeat(200), "idle", false))
                .collect();
            let frame = render(&up(sessions), Mode::Bars, 2., &chars);
            let item = frame.width_points() + 2. * (ITEM_PAD + ITEM_MARGIN);
            assert!(item <= BOARD_WIDTH, "{count} bars: {item}");
        }
    }

    // A menu bar as macOS behaves: an item that does not fit between the menus and the
    // `edge` is parked at the menus, and counts as visible when it reaches past the edge.
    #[derive(Clone, Copy)]
    struct MenuBar {
        front: i32,
        display: i32,
        menus: f64,
        edge: f64,
        full_screen: bool,
    }

    const WEZTERM: MenuBar = MenuBar {
        front: 1,
        display: 1,
        menus: 375.,
        edge: 1089.,
        full_screen: false,
    };

    impl MenuBar {
        fn width(step: usize) -> f64 {
            [616., 466., 316., 90.][step]
        }

        fn shows(&self, step: usize) -> bool {
            !self.full_screen && self.menus + Self::width(step) + 30. <= self.edge
        }

        fn widest(&self) -> usize {
            (0..=FIT_DOTS)
                .find(|&step| self.shows(step))
                .unwrap_or(FIT_DOTS)
        }

        // Observe every 0.2 seconds from `from` to `to`; returns how often the step changed.
        fn watch(&self, fit: &mut Fit, from: f64, to: f64) -> usize {
            let mut changes = 0;
            for tick in 0..((to - from) / 0.2) as usize {
                let step = fit.step();
                let shown = self.shows(step);
                let parked = self.menus + Self::width(step);
                let seen = Seen {
                    visible: shown || (!self.full_screen && parked > self.edge),
                    right: if shown { self.edge } else { parked },
                    front: self.front,
                    display: self.display,
                };
                fit.observe(seen, from + tick as f64 * 0.2);
                changes += usize::from(fit.step() != step);
            }
            changes
        }
    }

    #[test]
    fn should_settle_at_the_widest_step_that_shows_when_menus_take_the_space() {
        for menus in (100..1000).step_by(10) {
            let bar = MenuBar {
                menus: f64::from(menus),
                ..WEZTERM
            };
            let mut fit = Fit::default();
            bar.watch(&mut fit, 0., 10.);
            assert_eq!(fit.step(), bar.widest(), "{menus}");
            assert_eq!(bar.watch(&mut fit, 10., 60.), 0, "{menus} keeps changing");
        }
    }

    #[test]
    fn should_start_as_dots_when_the_edge_is_not_known() {
        assert_eq!(Fit::default().step(), FIT_DOTS);
    }

    #[test]
    fn should_keep_its_width_when_it_is_hidden_only_for_a_moment() {
        let mut fit = Fit::default();
        WEZTERM.watch(&mut fit, 0., 10.);
        let hidden = MenuBar {
            full_screen: true,
            ..WEZTERM
        };
        hidden.watch(&mut fit, 10., 10.41);
        WEZTERM.watch(&mut fit, 10.4, 10.81);
        hidden.watch(&mut fit, 10.8, 11.21);
        assert_eq!(fit.step(), 0);
    }

    #[test]
    fn should_return_to_the_step_that_fit_when_an_app_comes_back_to_the_front() {
        let crowded = MenuBar {
            front: 2,
            menus: 650.,
            ..WEZTERM
        };
        let mut fit = Fit::default();
        WEZTERM.watch(&mut fit, 0., 10.);
        assert_eq!(crowded.watch(&mut fit, 10., 20.), 2, "shrinks twice");
        assert_eq!(WEZTERM.watch(&mut fit, 20., 30.), 1, "grows at once");
        assert_eq!(fit.step(), 0);
        assert_eq!(crowded.watch(&mut fit, 30., 40.), 1, "goes straight back");
        assert_eq!(fit.step(), crowded.widest());
        WEZTERM.watch(&mut fit, 40., 50.);
        let later = 50. + FIT_TRUST_SECONDS;
        assert_eq!(
            crowded.watch(&mut fit, later, later + 10.),
            2,
            "tries again"
        );
    }

    #[test]
    fn should_recover_when_a_full_screen_app_or_locked_screen_hid_it() {
        let hidden = MenuBar {
            full_screen: true,
            ..WEZTERM
        };
        let mut fit = Fit::default();
        WEZTERM.watch(&mut fit, 0., 10.);
        hidden.watch(&mut fit, 10., 60.);
        assert_eq!(fit.step(), FIT_DOTS);
        WEZTERM.watch(&mut fit, 60., 70.);
        assert_eq!(fit.step(), 0);
        assert_eq!(WEZTERM.watch(&mut fit, 70., 120.), 0);
    }

    #[test]
    fn should_settle_again_when_the_edge_or_the_display_changes() {
        for edge in [800., 1000., 1200.] {
            for display in [1, 2] {
                let changed = MenuBar {
                    edge,
                    display,
                    ..WEZTERM
                };
                let mut fit = Fit::default();
                WEZTERM.watch(&mut fit, 0., 10.);
                changed.watch(&mut fit, 10., 20.);
                assert_eq!(fit.step(), changed.widest(), "{edge} {display}");
                assert_eq!(changed.watch(&mut fit, 20., 60.), 0);
            }
        }
    }

    #[test]
    fn should_draw_narrower_then_as_dots_when_the_fit_step_grows() {
        let path = scratch("fit");
        write_view(&path, 1, std::process::id() as i32);
        // "proj" fits the full width but not three quarters of it
        let wide = |text: &str| text.chars().filter(|c| *c != '…').count() as f64 * 110.;
        let mut board = Board::new(path, None, false, Box::new(wide));
        let step = board.step();
        let full = board.poll(Mode::Bars).expect("first frame");
        assert_eq!(full.labels[0].text, "proj");
        step.set(1);
        let narrower = board.poll(Mode::Bars).expect("a new step redraws");
        assert_eq!(narrower.labels[0].text, "pro…");
        assert!(board.poll(Mode::Bars).is_none());
        step.set(FIT_DOTS);
        let dots = board.poll(Mode::Bars).expect("dots");
        assert!(dots.labels.is_empty() && dots.mode == Mode::Dots);
        assert_eq!(dots.targets, full.targets);
        // the menu still offers the mode after the chosen one
        assert_eq!(titles(&dots.menu), titles(&full.menu));
    }

    #[test]
    fn should_drop_the_trailing_space_when_a_bar_label_is_cut_after_a_word() {
        let fits =
            ((BOARD_WIDTH - 2. * (ITEM_MARGIN + ITEM_PAD + BAR_PAD) - GAP) / chars("a")) as usize;
        let word = "a".repeat(fits - 1);
        let model = up(vec![session(&format!("{word} bbbbbbbb"), "idle", false)]);
        let frame = render(&model, Mode::Bars, 2., &chars);
        assert_eq!(frame.labels[0].text, format!("{word}…"));
    }

    #[test]
    fn should_mark_the_project_name_when_rendering_bars() {
        let named = Session {
            project: 4,
            ..session("proj task", "idle", false)
        };
        let frame = render(&up(vec![named]), Mode::Bars, 2., &chars);
        assert_eq!(frame.labels[0].bold, 4);
        assert_eq!(
            render(&up(vec![]), Mode::Bars, 2., &chars).labels[0].bold,
            0
        );
    }

    #[test]
    fn should_fade_the_bar_text_when_the_session_is_dim() {
        let model = up(vec![session("a", "suspended", false)]);
        assert_eq!(
            render(&model, Mode::Bars, 2., &chars).labels[0].color[3],
            102
        );
    }

    #[test]
    fn should_show_a_dim_placeholder_without_targets_when_the_daemon_is_down() {
        let down = Model {
            up: false,
            sessions: vec![],
        };
        let dots = render(&down, Mode::Dots, 2., &chars);
        assert!(dots.segments.is_empty() && dots.targets.is_empty());
        assert!(dots.image.width > 0);
        assert_eq!(dots.tooltip, "Switchboard is not running");
        let bars = render(&down, Mode::Bars, 2., &chars);
        assert_eq!(bars.labels[0].text, "Switchboard down");
        assert_eq!(
            render(&up(vec![]), Mode::Bars, 2., &chars).labels[0].text,
            "no sessions"
        );
    }

    #[test]
    fn should_describe_the_focused_session_when_it_has_a_tooltip() {
        let model = up(vec![
            session("a", "idle", false),
            session("b", "working", true),
        ]);
        assert_eq!(render(&model, Mode::Dots, 2., &chars).tooltip, "b\nworking");
        let none = up(vec![
            session("a", "idle", false),
            session("b", "working", false),
        ]);
        assert_eq!(
            render(&none, Mode::Dots, 2., &chars).tooltip,
            "a · idle\nb · working"
        );
    }

    fn titles(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Separator => "-".into(),
                Entry::Item(i) => i.title.clone(),
            })
            .collect()
    }

    #[test]
    fn should_list_sessions_in_order_then_the_actions_when_building_the_menu() {
        let model = up(vec![
            session("a", "idle", false),
            session("b", "working", true),
        ]);
        let entries = menu(&model, Mode::Dots, Some("ctrl+alt+a"), true);
        assert_eq!(
            titles(&entries),
            [
                "a  ·  idle",
                "b  ·  working",
                "-",
                "Attention  (ctrl+alt+a)",
                "Show bars",
                "Open dashboard"
            ]
        );
        let Entry::Item(first) = &entries[0] else {
            panic!()
        };
        let Entry::Item(second) = &entries[1] else {
            panic!()
        };
        assert_eq!((first.checked, second.checked), (false, true));
        assert_eq!(first.action, Some(Action::Focus("sel-a".into())));
        assert_eq!(second.dot, Some(style(Status::Working, true)));
    }

    #[test]
    fn should_offer_the_other_mode_when_building_the_menu() {
        let model = up(vec![]);
        assert!(titles(&menu(&model, Mode::Bars, None, false)).contains(&"Show labels".into()));
        assert!(titles(&menu(&model, Mode::Labels, None, false)).contains(&"Show dots".into()));
        let plain = titles(&menu(&model, Mode::Dots, None, false));
        assert!(plain.contains(&"Attention".into()));
        assert!(!plain.contains(&"Open dashboard".into()));
    }

    #[test]
    fn should_list_no_sessions_when_the_daemon_is_down() {
        let entries = menu(
            &Model {
                up: false,
                sessions: vec![],
            },
            Mode::Dots,
            None,
            true,
        );
        let focusable = entries
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Entry::Item(Item {
                        action: Some(Action::Focus(_)),
                        ..
                    })
                )
            })
            .count();
        assert_eq!(focusable, 0);
        assert_eq!(titles(&entries)[0], "Switchboard down");
    }

    #[test]
    fn should_build_the_model_from_the_presentation_when_the_view_has_targets() {
        let view = json!({"targets":[
            {"boot":"00000000000000000000000000000001","pid":42,"starttime":100,"title":"proj",
             "project":"proj","agent":"claude","cwd":"/nonexistent/proj","status":1,"focused":true},
            {"boot":"00000000000000000000000000000001","pid":43,"starttime":101,"title":"other",
             "project":"other","agent":"claude","cwd":"/nonexistent/other","status":5}]});
        let cells = present::cells(&Feed::from_json(&view), &Projects::default(), 0);
        let model = model(&cells, true);
        assert!(model.up);
        let names: Vec<_> = model.sessions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(names, ["proj", "other"]);
        assert_eq!(model.sessions[0].status, Status::Working);
        assert!(model.sessions[0].focused && !model.sessions[1].focused);
        assert!(model.sessions[1].dim && !model.sessions[0].dim);
        assert_eq!(
            model.sessions[0].selector,
            "boot:00000000000000000000000000000001:pid:42:start:100"
        );
        let down = super::model(&cells, false);
        assert!(!down.up && down.sessions.is_empty());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            scratch_helper::scratch(format!("switchboard-board-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("live.json")
    }

    fn write_view(path: &PathBuf, version: u64, publisher: i32) {
        let key = process::key_for_pid(publisher).unwrap();
        let view = json!({"version": version, "publisher_pid": key.pid, "publisher_started": key.starttime,
            "publisher_boot": format!("{:032x}", key.boot), "targets": [
            {"boot":"00000000000000000000000000000001","pid":42,"starttime":100,"title":"proj",
             "project":"proj","agent":"claude","cwd":"/nonexistent/proj","status":2}]});
        std::fs::write(path, view.to_string()).unwrap();
    }

    #[test]
    fn should_render_only_when_the_version_or_mode_changes_when_polling() {
        let path = scratch("poll");
        write_view(&path, 1, std::process::id() as i32);
        let mut board = Board::new(path.clone(), None, false, Box::new(chars));
        let first = board.poll(Mode::Dots).expect("first frame");
        assert_eq!(first.segments.len(), 1);
        assert!(board.poll(Mode::Dots).is_none());
        let bars = board.poll(Mode::Bars).expect("mode change");
        assert_eq!(bars.labels.len(), 1);
        assert!(board.poll(Mode::Bars).is_none());
        write_view(&path, 2, std::process::id() as i32);
        assert!(board.poll(Mode::Bars).is_some());
        assert!(board.poll(Mode::Bars).is_none());
    }

    #[test]
    fn should_render_when_only_the_focus_changes_when_polling() {
        let path = scratch("focus");
        write_view(&path, 1, std::process::id() as i32);
        let mut board = Board::new(path.clone(), None, false, Box::new(chars));
        assert!(board.poll(Mode::Bars).is_some());
        let text = std::fs::read_to_string(&path).unwrap();
        let mut view: serde_json::Value = serde_json::from_str(&text).unwrap();
        view["targets"][0]["focused"] = true.into();
        let focused = view.to_string();
        std::fs::write(&path, &focused).unwrap();
        let frame = board.poll(Mode::Bars).expect("focus change");
        assert!(frame.model.sessions[0].focused);
        assert!(board.poll(Mode::Bars).is_none());
        std::fs::write(&path, &text).unwrap();
        let frame = board.poll(Mode::Bars).expect("focus moved away");
        assert!(!frame.model.sessions[0].focused);
    }

    #[test]
    fn should_show_down_when_the_file_is_missing_or_the_publisher_is_dead() {
        let path = scratch("down");
        let mut board = Board::new(path.clone(), None, true, Box::new(chars));
        let missing = board.poll(Mode::Dots).expect("frame without a file");
        assert!(missing.segments.is_empty());
        assert_eq!(missing.tooltip, "Switchboard is not running");
        // a live file whose publisher started at another time is a dead publisher
        write_view(&path, 1, std::process::id() as i32);
        let text = std::fs::read_to_string(&path).unwrap();
        let key = process::key_for_pid(std::process::id() as i32).unwrap();
        let stale = text.replace(
            &format!("\"publisher_started\":{}", key.starttime),
            "\"publisher_started\":1",
        );
        std::fs::write(&path, stale).unwrap();
        let dead = board.poll(Mode::Dots).expect("frame for a dead publisher");
        assert!(dead.segments.is_empty());
        write_view(&path, 2, std::process::id() as i32);
        assert_eq!(board.poll(Mode::Dots).expect("recovered").segments.len(), 1);
    }

    #[test]
    fn should_attach_the_menu_when_polling() {
        let path = scratch("menu");
        write_view(&path, 1, std::process::id() as i32);
        let mut board = Board::new(path, Some("ctrl+alt+a".into()), true, Box::new(chars));
        let frame = board.poll(Mode::Dots).unwrap();
        assert_eq!(titles(&frame.menu)[0], "proj  ·  idle");
        assert!(titles(&frame.menu).contains(&"Attention  (ctrl+alt+a)".into()));
    }

    #[test]
    fn should_render_at_the_board_scale_when_one_is_set() {
        let path = scratch("scale");
        write_view(&path, 1, std::process::id() as i32);
        let frame = Board::new(path.clone(), None, false, Box::new(chars))
            .at_scale(1.)
            .poll(Mode::Dots)
            .unwrap();
        assert_eq!(frame.scale, 1.);
        assert_eq!(frame.image.height, HEIGHT as usize);
        let retina = Board::new(path, None, false, Box::new(chars))
            .poll(Mode::Dots)
            .unwrap();
        assert_eq!(retina.image.height, (HEIGHT * SCALE) as usize);
    }

    fn strip(width: f64) -> Strip {
        Strip {
            width,
            height: STRIP_HEIGHT,
            font: BAR_FONT,
            bottom: true,
        }
    }

    fn on_strip(model: &Model, mode: Mode) -> Frame {
        render_strip(&Palette::DEFAULT, model, mode, 2., strip(400.), &chars)
    }

    // A pixel at a point of the strip drawn at scale 2.
    fn at(frame: &Frame, x: f64, y: f64) -> [u8; 4] {
        frame.image.pixel((x * 2.) as usize, (y * 2.) as usize)
    }

    fn opaque(color: [u8; 3]) -> [u8; 4] {
        [color[0], color[1], color[2], 255]
    }

    // `color` at `alpha` over the strip background.
    fn over(color: [u8; 3], alpha: f64) -> [u8; 4] {
        let below = Palette::DEFAULT.background;
        let mix = |c: usize| {
            (f64::from(color[c]) * alpha + f64::from(below[c]) * (1. - alpha)).round() as u8
        };
        [mix(0), mix(1), mix(2), 255]
    }

    fn remote(mut session: Session) -> Session {
        session.remote = true;
        session
    }

    #[test]
    fn should_hide_the_strip_when_the_daemon_is_up_with_no_sessions() {
        assert!(strip_hidden(&up(vec![])));
        assert!(!strip_hidden(&up(vec![session("a", "idle", false)])));
        let down = Model {
            up: false,
            sessions: vec![],
        };
        assert!(!strip_hidden(&down));
    }

    #[test]
    fn should_draw_no_placeholder_on_the_strip_when_there_are_no_sessions() {
        for mode in [Mode::Dots, Mode::Bars, Mode::Labels] {
            let frame = on_strip(&up(vec![]), mode);
            assert!(frame.labels.is_empty(), "{mode:?}");
            assert!(frame.segments.is_empty() && frame.targets.is_empty());
        }
        let down = Model {
            up: false,
            sessions: vec![],
        };
        assert_eq!(
            on_strip(&down, Mode::Bars).labels[0].text,
            "Switchboard down"
        );
    }

    #[test]
    fn should_fill_the_strip_with_the_background_and_a_rule_when_rendering_the_strip() {
        let frame = on_strip(&up(vec![session("a", "idle", false)]), Mode::Bars);
        assert_eq!((frame.image.width, frame.image.height), (800, 60));
        let background = opaque(Palette::DEFAULT.background);
        assert_eq!(frame.image.pixel(799, 30), background);
        // anchored at the bottom, the rule runs along the top
        assert_ne!(frame.image.pixel(799, 0), background);
        assert_eq!(frame.image.pixel(799, 59), background);
        let top = render_strip(
            &Palette::DEFAULT,
            &up(vec![]),
            Mode::Bars,
            2.,
            Strip {
                bottom: false,
                ..strip(400.)
            },
            &chars,
        );
        assert_eq!(top.image.pixel(799, 0), background);
        assert_ne!(top.image.pixel(799, 59), background);
    }

    #[test]
    fn should_glow_around_the_focused_bar_only_when_rendering_bars() {
        let model = up(vec![
            session("a", "working", true),
            session("b", "working", false),
        ]);
        let frame = on_strip(&model, Mode::Bars);
        let background = opaque(Palette::DEFAULT.background);
        let middle = STRIP_HEIGHT / 2.;
        // a point into the 3 point margin, left of each bar
        let margin = |index: usize| at(&frame, frame.segments[index].x + 2., middle);
        assert_ne!(margin(0), background);
        assert_eq!(margin(1), background);
        let none = on_strip(
            &up(vec![
                session("a", "working", false),
                session("b", "working", false),
            ]),
            Mode::Bars,
        );
        assert_eq!(at(&none, none.segments[0].x + 2., middle), background);
        // the glow fades out within the margin: the strip's edge rows barely change
        for y in [0, 59] {
            for x in 0..frame.image.width {
                let (glowing, plain) = (frame.image.pixel(x, y), none.image.pixel(x, y));
                let most = (0..4).map(|c| glowing[c].abs_diff(plain[c])).max();
                assert!(most <= Some(1), "{x},{y}: {glowing:?} {plain:?}");
            }
        }
    }

    #[test]
    fn should_fill_the_focused_bar_fully_and_rest_the_others_when_rendering_bars() {
        let model = up(vec![
            session("abcdef", "working", true),
            session("abcdef", "working", false),
        ]);
        let frame = on_strip(&model, Mode::Bars);
        let fill = Palette::DEFAULT.working.fill;
        let center = |index: usize| {
            let segment = frame.segments[index];
            at(&frame, segment.x + segment.width / 2., STRIP_HEIGHT / 2.)
        };
        assert_eq!(center(0), opaque(fill));
        assert_eq!(center(1), over(fill, STRIP_BAR_REST));
        // the focused border is the focus color, the resting one the border color
        let edge = |index: usize| {
            let segment = frame.segments[index];
            at(
                &frame,
                segment.x + segment.width / 2.,
                STRIP_BAR_MARGIN + 0.25,
            )
        };
        assert_eq!(edge(0)[..3], Palette::DEFAULT.working.focus);
        assert_eq!(edge(1)[..3], Palette::DEFAULT.working.border);
    }

    // An idle or attention bar's edge at rest: its border color over its fill.
    fn resting(shades: crate::bar::palette::Shades) -> [u8; 3] {
        mix(shades.fill, shades.border, STRIP_BAR_REST_EDGE)
    }

    // The user's Waybar colors.
    fn waybar_palette() -> Palette {
        let mut palette = Palette::DEFAULT;
        for (role, colors) in [
            ("working", &["213f2e", "4d7d5e", "a6e3a1"][..]),
            ("idle", &["734819", "c8863c", "fab387"]),
            ("attention", &["6b1c1a", "c8453e", "e2574c"]),
            ("muted", &["313244", "6c7086", "a6adc8"]),
            ("background", &["11111b"]),
        ] {
            palette.set(role, colors).unwrap();
        }
        palette
    }

    fn luminance(pixel: [u8; 4]) -> f64 {
        0.2126 * f64::from(pixel[0]) + 0.7152 * f64::from(pixel[1]) + 0.0722 * f64::from(pixel[2])
    }

    // A bar's top edge and its middle, at scale 2.
    fn edge_and_fill(frame: &Frame, index: usize) -> ([u8; 4], [u8; 4]) {
        let segment = frame.segments[index];
        let x = segment.x + segment.width / 2.;
        (
            at(frame, x, STRIP_BAR_MARGIN + 0.25),
            at(frame, x, STRIP_HEIGHT / 2.),
        )
    }

    #[test]
    fn should_make_the_focused_edge_twice_as_strong_when_the_bar_is_idle_or_attention() {
        for palette in [Palette::DEFAULT, waybar_palette()] {
            for status in ["idle", "permission"] {
                let model = up(vec![
                    session("abcdefgh", status, true),
                    session("abcdefgh", status, false),
                ]);
                let frame = render_strip(&palette, &model, Mode::Bars, 2., strip(400.), &chars);
                let contrast = |index: usize| {
                    let (edge, fill) = edge_and_fill(&frame, index);
                    (luminance(edge) - luminance(fill)).abs()
                };
                let (focused, resting) = (contrast(0), contrast(1));
                assert!(focused >= 2. * resting, "{status}: {focused} vs {resting}");
                let (edge, fill) = edge_and_fill(&frame, 0);
                let shades = palette.shades(Status::from_name(status));
                assert_eq!(
                    (edge[..3].to_vec(), fill),
                    (shades.focus.to_vec(), opaque(shades.fill))
                );
            }
        }
    }

    #[test]
    fn should_mute_every_idle_and_attention_edge_when_nothing_is_focused() {
        let palette = waybar_palette();
        let model = up(vec![
            session("abcdef", "idle", false),
            session("abcdef", "permission", false),
        ]);
        let frame = render_strip(&palette, &model, Mode::Bars, 2., strip(400.), &chars);
        assert_eq!(edge_and_fill(&frame, 0).0[..3], resting(palette.idle));
        assert_eq!(edge_and_fill(&frame, 1).0[..3], resting(palette.attention));
        // the labels keep full strength
        assert!(frame.labels.iter().all(|label| label.color[3] == 255));
    }

    #[test]
    fn should_draw_a_one_point_focus_edge_inside_the_box_when_idle_is_focused() {
        let plain = on_strip(&up(vec![session("abc", "idle", false)]), Mode::Bars);
        let focused = on_strip(&up(vec![session("abc", "idle", true)]), Mode::Bars);
        assert_eq!(plain.segments, focused.segments);
        assert_eq!(plain.labels[0].x, focused.labels[0].x);
        let segment = focused.segments[0];
        let x = segment.x + segment.width / 2.;
        let focus = Palette::DEFAULT.idle.focus;
        assert_eq!(at(&focused, x, STRIP_BAR_MARGIN + 0.25)[..3], focus);
        assert_ne!(at(&focused, x, STRIP_BAR_MARGIN + 1.25)[..3], focus);
    }

    #[test]
    fn should_draw_working_and_muted_bars_as_before_when_focus_changes() {
        for (status, shades) in [
            ("working", Palette::DEFAULT.working),
            ("unknown", Palette::DEFAULT.muted),
        ] {
            let model = up(vec![
                session("abcdef", status, true),
                session("abcdef", status, false),
            ]);
            let frame = on_strip(&model, Mode::Bars);
            let pixel = |index: usize, y: f64| {
                let segment = frame.segments[index];
                at(&frame, segment.x + segment.width / 2., y)
            };
            let top = STRIP_BAR_MARGIN;
            // a 1 point edge: the full border at rest, the focus color when focused
            assert_eq!(pixel(1, top + 0.25)[..3], shades.border, "{status}");
            assert_eq!(pixel(0, top + 0.25)[..3], shades.focus, "{status}");
            assert_ne!(pixel(0, top + 1.25)[..3], shades.focus, "{status}");
            assert_eq!(
                pixel(1, STRIP_HEIGHT / 2.),
                over(shades.fill, STRIP_BAR_REST)
            );
            assert_eq!(pixel(0, STRIP_HEIGHT / 2.), opaque(shades.fill));
            assert!(frame.labels.iter().all(|label| label.color[3] == 255));
        }
    }

    #[test]
    fn should_keep_bar_widths_and_hits_when_focus_or_remote_changes() {
        let plain = on_strip(&up(vec![session("abc", "idle", false)]), Mode::Bars);
        let focused = on_strip(&up(vec![session("abc", "idle", true)]), Mode::Bars);
        let far = on_strip(&up(vec![remote(session("abc", "idle", false))]), Mode::Bars);
        assert_eq!(plain.segments, focused.segments);
        assert_eq!(plain.segments, far.segments);
        assert_eq!(plain.labels[0].x, far.labels[0].x);
        assert_eq!(
            plain.segments[0].width,
            18. + 2. * STRIP_BAR_MARGIN + 2. * (STRIP_BAR_PAD + STRIP_BAR_EDGE)
        );
        let model = up(vec![
            session("ab", "idle", false),
            session("abcdef", "working", true),
            session("a", "idle", false),
        ]);
        let frame = on_strip(&model, Mode::Bars);
        for (index, segment) in frame.segments.iter().enumerate() {
            assert_eq!(
                hit(&frame.segments, segment.x + segment.width / 2.),
                Some(index)
            );
        }
        let last = frame.segments[2];
        assert_eq!(hit(&frame.segments, last.x + last.width + 1.), None);
    }

    #[test]
    fn should_draw_a_double_border_when_a_bar_is_remote() {
        let frame = on_strip(
            &up(vec![remote(session("abcdef", "idle", false))]),
            Mode::Bars,
        );
        let shades = Palette::DEFAULT.idle;
        let x = frame.segments[0].x + frame.segments[0].width / 2.;
        let top = STRIP_BAR_MARGIN;
        // both lines in the muted resting edge
        let edge = resting(shades);
        assert_eq!(at(&frame, x, top + 0.25)[..3], edge);
        assert_ne!(at(&frame, x, top + 1.25)[..3], edge);
        assert_eq!(at(&frame, x, top + 2.25)[..3], edge);
        assert_eq!(
            at(&frame, x, top + 4.)[..3],
            over(shades.fill, STRIP_BAR_REST)[..3]
        );
    }

    #[test]
    fn should_draw_a_suspended_bar_faded_without_glow_when_it_is_focused() {
        let frame = on_strip(&up(vec![session("abcdef", "suspended", true)]), Mode::Bars);
        let background = opaque(Palette::DEFAULT.background);
        let segment = frame.segments[0];
        assert_eq!(at(&frame, segment.x + 2., STRIP_HEIGHT / 2.), background);
        let fill = Palette::DEFAULT.muted.fill;
        assert_eq!(
            at(&frame, segment.x + segment.width / 2., STRIP_HEIGHT / 2.),
            over(fill, STRIP_BAR_DIM * STRIP_BAR_REST)
        );
        let [r, g, b] = Palette::DEFAULT.muted.border;
        assert_eq!(frame.labels[0].color, [r, g, b, 102]);
    }

    #[test]
    fn should_rest_unfocused_dots_only_when_one_is_focused() {
        let edge = Palette::DEFAULT.working.border;
        let center = |frame: &Frame, index: usize| {
            let segment = frame.segments[index];
            at(frame, segment.x + segment.width / 2., STRIP_HEIGHT / 2.)
        };
        let focused = on_strip(
            &up(vec![
                session("a", "working", true),
                session("b", "working", false),
            ]),
            Mode::Dots,
        );
        assert_eq!(center(&focused, 0), opaque(edge));
        assert_eq!(center(&focused, 1), over(edge, STRIP_DOT_REST));
        let none = on_strip(
            &up(vec![
                session("a", "working", false),
                session("b", "working", false),
            ]),
            Mode::Dots,
        );
        assert_eq!(center(&none, 0), opaque(edge));
        assert_eq!(center(&none, 1), opaque(edge));
    }

    #[test]
    fn should_glow_around_the_focused_dot_only_when_rendering_dots() {
        let frame = on_strip(
            &up(vec![
                session("a", "idle", true),
                session("b", "idle", false),
            ]),
            Mode::Dots,
        );
        let background = opaque(Palette::DEFAULT.background);
        // 3 points left of each dot, inside its 7 point margin
        let beside = |index: usize| at(&frame, frame.segments[index].x + 4., STRIP_HEIGHT / 2.);
        assert_ne!(beside(0), background);
        assert_eq!(beside(1), background);
        assert_eq!(frame.segments[0].width, STRIP_DOT + 2. * STRIP_DOT_MARGIN);
        for y in [0, 59] {
            assert_eq!(frame.image.pixel(10, y), frame.image.pixel(60, y), "{y}");
        }
    }

    #[test]
    fn should_hollow_the_dot_when_the_session_is_remote() {
        let frame = on_strip(&up(vec![remote(session("a", "idle", false))]), Mode::Dots);
        let segment = frame.segments[0];
        let middle = STRIP_HEIGHT / 2.;
        let x = segment.x + segment.width / 2.;
        assert_eq!(at(&frame, x, middle), opaque(Palette::DEFAULT.background));
        let ring = at(&frame, segment.x + STRIP_DOT_MARGIN + 1., middle);
        assert_eq!(ring, opaque(Palette::DEFAULT.idle.border));
    }

    #[test]
    fn should_fade_a_suspended_dot_without_glow_when_it_is_focused() {
        let frame = on_strip(&up(vec![session("a", "suspended", true)]), Mode::Dots);
        let segment = frame.segments[0];
        let middle = STRIP_HEIGHT / 2.;
        assert_eq!(
            at(&frame, segment.x + segment.width / 2., middle),
            over(Palette::DEFAULT.muted.border, STRIP_DOT_DIM)
        );
        assert_eq!(
            at(&frame, segment.x + 4., middle),
            opaque(Palette::DEFAULT.background)
        );
    }

    fn labelled(labels: &[&str]) -> Model {
        up(labels
            .iter()
            .map(|label| {
                let mut session = session(label, "idle", false);
                session.short = "x…".into();
                session
            })
            .collect())
    }

    #[test]
    fn should_show_whole_labels_when_the_strip_has_room() {
        let labels = [
            "switchboard Pre Push Email Check History",
            "fathom.nvim Plan the fold",
            "dotfiles",
            "server Deploy",
            "notes",
        ];
        let frame = render_strip(
            &Palette::DEFAULT,
            &labelled(&labels),
            Mode::Bars,
            1.,
            strip(1280.),
            &chars,
        );
        let shown: Vec<&str> = frame.labels.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(shown, labels);
    }

    #[test]
    fn should_elide_evenly_and_fit_the_row_when_ten_long_labels_do_not_fit() {
        let labels: Vec<String> = (0..10)
            .map(|i| format!("project{i} {}", "a long task name ".repeat(1 + i % 3)))
            .collect();
        let names: Vec<&str> = labels.iter().map(String::as_str).collect();
        let frame = render_strip(
            &Palette::DEFAULT,
            &labelled(&names),
            Mode::Bars,
            1.,
            strip(1280.),
            &chars,
        );
        assert!(frame.labels.iter().all(|l| l.text.ends_with('…')));
        let lengths: Vec<usize> = frame
            .labels
            .iter()
            .map(|l| l.text.chars().count())
            .collect();
        let (shortest, longest) = (lengths.iter().min().unwrap(), lengths.iter().max().unwrap());
        // a cut at a space drops the space too
        assert!(longest - shortest <= 2, "{lengths:?}");
        let last = frame.segments[9];
        assert!(last.x + last.width <= 1280., "{}", last.x + last.width);
    }

    #[test]
    fn should_keep_three_characters_when_the_strip_is_too_narrow() {
        let fitted = fit_measured(&["abcdefgh".to_owned(), "ab".to_owned()], 10., 24., &chars);
        assert_eq!(fitted, ["abc…", "ab"]);
        assert_eq!(fit_measured(&[], 0., 24., &chars), Vec::<String>::new());
    }

    #[test]
    fn should_fit_the_bar_font_in_the_strip_points_when_the_font_size_grows() {
        assert_eq!(strip_points(12.), STRIP_HEIGHT);
        assert_eq!(strip_points(16.), 35.);
        assert_eq!(strip_points(20.), 40.);
        assert_eq!(strip_points(8.), STRIP_HEIGHT);
        assert_eq!(bar_height(12.), 24.);
        for size in [8., 12., 15., 16., 20., 32.] {
            let bar = bar_height(size);
            assert!(
                bar >= size + 2. * (STRIP_BAR_PAD_Y + STRIP_BAR_EDGE),
                "{size}"
            );
            assert!(strip_points(size) >= bar + 2. * STRIP_BAR_MARGIN, "{size}");
        }
    }

    fn sized(model: &Model, mode: Mode, font: f64) -> Frame {
        let strip = Strip {
            height: strip_points(font),
            font,
            ..strip(400.)
        };
        render_strip(&Palette::DEFAULT, model, mode, 2., strip, &chars)
    }

    #[test]
    fn should_center_the_taller_bar_in_the_taller_bar_when_the_font_size_is_set() {
        let model = up(vec![session("abcdef", "idle", false)]);
        let frame = sized(&model, Mode::Bars, 20.);
        assert_eq!(frame.image.height, 80);
        let background = opaque(Palette::DEFAULT.background);
        let x = frame.segments[0].x + frame.segments[0].width / 2.;
        // 40 point bar, 34 point bar: 3 points above and below
        assert_eq!(at(&frame, x, 2.5), background);
        let edge = resting(Palette::DEFAULT.idle);
        assert_eq!(at(&frame, x, 3.25)[..3], edge);
        assert_eq!(at(&frame, x, 36.75)[..3], edge);
        assert_eq!(at(&frame, x, 37.5), background);
    }

    #[test]
    fn should_keep_dots_centered_when_the_font_size_grows_the_bar() {
        let model = up(vec![session("a", "idle", false)]);
        let frame = sized(&model, Mode::Dots, 20.);
        assert_eq!(frame.image.height, 80);
        let segment = frame.segments[0];
        assert_eq!(segment.width, STRIP_DOT + 2. * STRIP_DOT_MARGIN);
        let x = segment.x + segment.width / 2.;
        let edge = opaque(Palette::DEFAULT.idle.border);
        let background = opaque(Palette::DEFAULT.background);
        // the 10 point dot spans 15 to 25 of the 40 point bar
        assert_eq!(at(&frame, x, 15.5), edge);
        assert_eq!(at(&frame, x, 24.25), edge);
        assert_eq!(at(&frame, x, 14.5), background);
        assert_eq!(at(&frame, x, 25.5), background);
    }

    #[test]
    fn should_center_the_row_in_the_strip_when_it_fits() {
        let model = up(vec![
            session("ab", "idle", false),
            session("abcdef", "working", true),
        ]);
        let frame = render_strip(
            &Palette::DEFAULT,
            &model,
            Mode::Bars,
            1.,
            strip(1920.),
            &chars,
        );
        // 40 and 64 points of bars, centered in 1920
        let row: f64 = frame.segments.iter().map(|s| s.width).sum();
        assert_eq!(row, 104.);
        assert_eq!(frame.segments[0].x, 908.);
        assert_eq!(frame.segments[1].x, 948.);
        assert_eq!(
            frame.labels[0].x,
            908. + STRIP_BAR_MARGIN + STRIP_BAR_EDGE + STRIP_BAR_PAD
        );
        let second = frame.segments[1];
        assert_eq!(hit(&frame.segments, second.x + second.width / 2.), Some(1));
        for x in [0., 10., 907.] {
            assert_eq!(hit(&frame.segments, x), None, "{x}");
        }
        // the left margin is bare strip, the bar starts at the offset
        let background = opaque(Palette::DEFAULT.background);
        assert_eq!(frame.image.pixel(10, 15), background);
        assert_eq!(
            frame.image.pixel(911, 15)[..3],
            resting(Palette::DEFAULT.idle)
        );
        let dots = render_strip(
            &Palette::DEFAULT,
            &model,
            Mode::Dots,
            1.,
            strip(1920.),
            &chars,
        );
        assert_eq!(dots.segments[0].x, 936.);
    }

    #[test]
    fn should_round_the_offset_to_whole_pixels_and_start_at_zero_when_the_row_is_too_wide() {
        assert_eq!(center_offset(1920., 97., 1.), 912.);
        let fractional = center_offset(1280., 97., 1.5);
        let pixels = fractional * 1.5;
        assert!((pixels - pixels.round()).abs() < 1e-9, "{pixels}");
        assert!((fractional - 591.5).abs() <= 0.5, "{fractional}");
        assert_eq!(center_offset(100., 150., 1.), 0.);
        assert_eq!(center_offset(100., 100., 2.), 0.);
        // ten bars cannot shrink below 100 points, so the row overflows
        let model = up((0..10).map(|_| session("abcdef", "idle", false)).collect());
        let wide = render_strip(
            &Palette::DEFAULT,
            &model,
            Mode::Bars,
            1.,
            strip(100.),
            &chars,
        );
        let row: f64 = wide.segments.iter().map(|s| s.width).sum();
        assert!(row > 100., "{row}");
        assert_eq!(wide.segments[0].x, 0.);
    }

    #[test]
    fn should_give_the_drawn_box_inside_the_segment_when_asked_for_a_strip_box() {
        let segment = Segment {
            x: 100.,
            width: 60.,
        };
        assert_eq!(
            strip_box(Mode::Bars, segment),
            Segment {
                x: 103.,
                width: 54.
            }
        );
        assert_eq!(
            strip_box(
                Mode::Dots,
                Segment {
                    x: 100.,
                    width: 24.
                }
            ),
            Segment {
                x: 107.,
                width: 10.
            }
        );
        assert_eq!(
            strip_box(Mode::Bars, Segment { x: 0., width: 2. }).width,
            0.
        );
    }

    // What `unchanged_tones` draws with 10 pt bar padding.
    const FINGERPRINT_BAR_PAD_10: u64 = 0x87c3_1b2f_b5a0_137c;

    // FNV-1a over the frames' pixels.
    fn fingerprint(frames: &[Frame]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for frame in frames {
            for &byte in &frame.image.rgba {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        hash
    }

    // Working and muted bars, local and remote, with each focus state, at three scales.
    fn unchanged_tones() -> Vec<Frame> {
        let mut frames = Vec::new();
        for status in ["working", "unknown"] {
            for focused in [None, Some(0), Some(2)] {
                let model = up(vec![
                    session("switchboard Pre Push", status, focused == Some(0)),
                    session("abc", status, false),
                    remote(session("fathom.nvim", status, focused == Some(2))),
                ]);
                for scale in [1., 1.5, 2.] {
                    frames.push(render_strip(
                        &Palette::DEFAULT,
                        &model,
                        Mode::Bars,
                        scale,
                        strip(400.),
                        &chars,
                    ));
                }
            }
        }
        frames
    }

    #[test]
    fn should_draw_working_and_muted_bars_pixel_for_pixel_when_bars_have_10_point_padding() {
        let frames = unchanged_tones();
        assert_eq!(fingerprint(&frames), FINGERPRINT_BAR_PAD_10);
    }

    fn circle(label: &str, status: &str, clickable: bool) -> Session {
        Session {
            kind: Kind::Circle,
            clickable,
            ..session(label, status, false)
        }
    }

    fn listing() -> Session {
        Session {
            kind: Kind::Listing,
            ..session("session list", "unknown", false)
        }
    }

    fn middle(segment: Segment) -> f64 {
        segment.x + segment.width / 2.
    }

    #[test]
    fn should_draw_the_tray_apart_in_status_colors_when_sessions_have_no_window() {
        let model = up(vec![
            session("aa", "working", false),
            circle("bb", "permission", true),
            circle("cc", "idle", true),
        ]);
        for mode in [Mode::Bars, Mode::Labels, Mode::Dots] {
            let strip = on_strip(&model, mode);
            let [chip, first, second] = strip.segments[..] else {
                panic!("{mode:?}: {:?}", strip.segments);
            };
            assert_eq!(first.x - (chip.x + chip.width), TRAY_GAP, "{mode:?}");
            assert_eq!(second.x, first.x + first.width, "{mode:?}");
            let center = |segment| at(&strip, middle(segment), 15.);
            assert_eq!(center(first), opaque(Palette::DEFAULT.attention.border));
            assert_eq!(center(second), opaque(Palette::DEFAULT.idle.border));
            assert_eq!(strip.labels.len(), usize::from(mode != Mode::Dots));

            let menu_bar = render(&model, mode, 2., &chars);
            let [chip, first, _] = menu_bar.segments[..] else {
                panic!("{mode:?}: {:?}", menu_bar.segments);
            };
            assert_eq!(first.x - (chip.x + chip.width), GAP + TRAY_GAP);
            let pixel = menu_bar.image.pixel((middle(first) * 2.) as usize, 22);
            assert_eq!(pixel, opaque(Palette::DEFAULT.attention.fill));
        }
    }

    #[test]
    fn should_keep_every_circle_when_there_are_more_chips_than_segments() {
        let mut sessions: Vec<_> = (0..MAX_SEGMENTS + 3)
            .map(|n| session(&format!("session number {n}"), "working", false))
            .collect();
        sessions.push(circle("waiting", "permission", true));
        let model = up(sessions);
        let bars = render_strip(
            &Palette::DEFAULT,
            &model,
            Mode::Bars,
            2.,
            strip(1_000.),
            &|text| chars(text) * 2.,
        );
        assert_eq!(bars.targets.len(), MAX_SEGMENTS + 1);
        assert_eq!(bars.targets.last().unwrap(), "sel-waiting");
        let last = bars.segments[MAX_SEGMENTS];
        assert!(last.x + last.width <= 1000., "{last:?}");
        let menu_bar = render(&model, Mode::Dots, 2., &chars);
        assert_eq!(menu_bar.targets.last().unwrap(), "sel-waiting");
    }

    #[test]
    fn should_act_only_on_a_circle_that_can_be_attached_when_clicked() {
        let model = up(vec![
            listing(),
            circle("open", "idle", true),
            circle("shut", "idle", false),
        ]);
        for frame in [
            on_strip(&model, Mode::Bars),
            render(&model, Mode::Dots, 2., &chars),
        ] {
            let click = |index: usize| frame.click(middle(frame.segments[index]));
            assert_eq!(click(0), Some(Action::Focus("sel-session list".into())));
            assert_eq!(click(1), Some(Action::Focus("sel-open".into())));
            assert_eq!(click(2), None);
            assert_eq!(frame.click(-1.), None);
        }
        let menu = menu(&model, Mode::Bars, None, false);
        let Entry::Item(shut) = &menu[2] else {
            panic!("{menu:?}")
        };
        assert_eq!(
            (shut.title.as_str(), &shut.action),
            ("shut  \u{b7}  idle", &None)
        );
        let Entry::Item(list) = &menu[0] else {
            panic!("{menu:?}")
        };
        assert_eq!(list.title, "session list");
    }

    #[test]
    fn should_nearly_hide_the_chip_when_a_terminal_shows_a_list_of_sessions() {
        let model = up(vec![listing()]);
        let bars = on_strip(&model, Mode::Bars);
        assert_eq!(bars.labels[0].text, "session list");
        assert_eq!(bars.labels[0].color[3], (LISTING * 255.).round() as u8);
        let dots = on_strip(&model, Mode::Dots);
        let muted = Palette::DEFAULT.muted.border;
        assert_eq!(
            at(&dots, middle(dots.segments[0]), 15.),
            over(muted, LISTING)
        );
        let menu_bar = render(&model, Mode::Dots, 2., &chars);
        let alpha = menu_bar.image.pixel(15, 22)[3];
        assert_eq!(alpha, (LISTING * 255.).round() as u8);
    }

    #[test]
    fn should_redraw_as_a_circle_when_the_delay_passes_with_no_new_feed() {
        let dir =
            scratch_helper::scratch(format!("switchboard-board-settles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.json");
        let key = process::key_for_pid(std::process::id() as i32).unwrap();
        let write = |since: i64| {
            let view = json!({"version": 1, "publisher_pid": key.pid, "publisher_started": key.starttime,
                "publisher_boot": format!("{:032x}", key.boot), "targets": [
                {"boot":"01","pid":42,"starttime":100,"title":"a","project":"p","agent":"claude",
                 "cwd":"","status":3,"windowless_since":since}]});
            std::fs::write(&path, view.to_string()).unwrap();
        };
        write(chrono::Utc::now().timestamp_millis());
        let mut board = Board::new(path, None, false, Box::new(chars));
        let first = board.poll(Mode::Dots).expect("first frame");
        assert_eq!(first.model.sessions[0].kind, Kind::Chip);
        assert!(board.poll(Mode::Dots).is_none());
        board.due = Some(0);
        assert!(board.poll(Mode::Dots).is_some(), "due");
        let wait = present::WINDOWLESS_DELAY_MS as u64 + 50;
        std::thread::sleep(std::time::Duration::from_millis(wait));
        let settled = board.poll(Mode::Dots).expect("a settled frame");
        assert_eq!(settled.model.sessions[0].kind, Kind::Circle);
        assert!(board.poll(Mode::Dots).is_none());
    }

    #[test]
    fn should_prefer_wayland_when_both_displays_are_set() {
        assert_eq!(host(Some("wayland-1"), Some(":0")), Some(Host::Wayland));
        assert_eq!(host(Some("wayland-1"), None), Some(Host::Wayland));
    }

    #[test]
    fn should_pick_x11_when_only_display_is_set() {
        assert_eq!(host(None, Some(":0")), Some(Host::X11));
        assert_eq!(host(Some(""), Some(":1")), Some(Host::X11));
    }

    #[test]
    fn should_pick_no_host_when_neither_display_is_set() {
        assert_eq!(host(None, None), None);
        assert_eq!(host(Some(""), Some("")), None);
    }

    fn wired(
        name: &str,
        dashboard: Option<&str>,
    ) -> (Poll, Act, mpsc::Receiver<String>, Rc<RefCell<Vec<String>>>) {
        let path = scratch(name);
        write_view(&path, 1, std::process::id() as i32);
        let board = Board::new(path, None, dashboard.is_some(), Box::new(chars));
        let (commands, sent) = mpsc::sync_channel(1);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        let (poll, act) = wire(
            board,
            commands,
            dashboard.map(|a| a.parse().unwrap()),
            move |url| {
                log.borrow_mut().push(url.to_string());
                Ok(())
            },
        );
        (poll, act, sent, opened)
    }

    #[test]
    fn should_poll_the_board_when_wired() {
        let (mut poll, ..) = wired("wire-poll", None);
        assert_eq!(poll().expect("first frame").segments.len(), 1);
        assert!(poll().is_none());
    }

    #[test]
    fn should_send_the_command_when_acting_on_focus_or_attention() {
        let (_poll, act, sent, opened) = wired("wire-act", None);
        act(Action::Focus("sel-a".into()));
        assert_eq!(sent.try_recv().unwrap(), "focus sel-a");
        act(Action::Attention);
        assert_eq!(sent.try_recv().unwrap(), "attention");
        assert!(opened.borrow().is_empty());
    }

    #[test]
    fn should_drop_the_command_when_one_is_already_waiting() {
        let (_poll, act, sent, _) = wired("wire-full", None);
        act(Action::Attention);
        act(Action::Focus("sel-a".into()));
        assert_eq!(sent.try_recv().unwrap(), "attention");
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn should_open_the_dashboard_only_when_it_has_an_address() {
        let (_poll, act, sent, opened) = wired("wire-open", Some("127.0.0.1:8787"));
        act(Action::Dashboard);
        assert_eq!(*opened.borrow(), ["http://127.0.0.1:8787"]);
        assert!(sent.try_recv().is_err());
        let (_poll, act, _sent, opened) = wired("wire-closed", None);
        act(Action::Dashboard);
        assert!(opened.borrow().is_empty());
    }
}
