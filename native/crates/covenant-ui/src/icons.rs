//! Hand-drawn vector icon set.
//!
//! The Electron app uses inline Feather/Lucide SVGs at a 24×24 viewbox with
//! `stroke="currentColor"`, round caps/joins, widths 1.5–2.5. egui has no SVG
//! loader here, so each glyph is rebuilt with `Painter` line segments and
//! circles. Geometry is authored in the same 24-unit space and mapped into the
//! target `Rect` (uniform scale, centered), which keeps every icon pixel-crisp
//! at 14/16/22 px and independent of the display scale factor.
//!
//! Usage:
//! ```ignore
//! paint_icon(ui.painter(), rect, Icon::Send, theme.text(), Icon::Send.stroke());
//! ```
//! For AA, strokes use `Shape::line` (egui tessellates with anti-aliasing),
//! rings use `circle_stroke`, and closed filled glyphs use `convex_polygon`.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind};

/// Every icon used by the native port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Send,
    Stop,
    Mic,
    Settings,
    Pin,
    Expand,
    ExpandWide,
    Search,
    History,
    Plus,
    Close,
    ChevronUp,
    ChevronDown,
    ChevronRight,
    Check,
    Copy,
    Trash,
    Code,
    Tasks,
    Notes,
    Terminal,
    Workflow,
    Image,
    Attach,
    Sparkles,
    Globe,
    Tool,
    Folder,
    File,
    Server,
    ArrowUp,
    Restore,
    Minimize,
    Eye,
    EyeOff,
    Refresh,
    Download,
    ExternalLink,
    Alert,
    Info,
    Clock,
    Star,
    Play,
    Pause,
    Key,
    Lock,
    Palette,
    Keyboard,
    Dollar,
    Clipboard,
    Meeting,
}

impl Icon {
    /// All variants, in toolbar order (used by the `#icons` gallery and tests).
    pub const ALL: [Icon; 51] = [
        Icon::Send,
        Icon::Stop,
        Icon::Mic,
        Icon::Settings,
        Icon::Pin,
        Icon::Expand,
        Icon::ExpandWide,
        Icon::Search,
        Icon::History,
        Icon::Plus,
        Icon::Close,
        Icon::ChevronUp,
        Icon::ChevronDown,
        Icon::ChevronRight,
        Icon::Check,
        Icon::Copy,
        Icon::Trash,
        Icon::Code,
        Icon::Tasks,
        Icon::Notes,
        Icon::Terminal,
        Icon::Workflow,
        Icon::Image,
        Icon::Attach,
        Icon::Sparkles,
        Icon::Globe,
        Icon::Tool,
        Icon::Folder,
        Icon::File,
        Icon::Server,
        Icon::ArrowUp,
        Icon::Restore,
        Icon::Minimize,
        Icon::Eye,
        Icon::EyeOff,
        Icon::Refresh,
        Icon::Download,
        Icon::ExternalLink,
        Icon::Alert,
        Icon::Info,
        Icon::Clock,
        Icon::Star,
        Icon::Play,
        Icon::Pause,
        Icon::Key,
        Icon::Lock,
        Icon::Palette,
        Icon::Keyboard,
        Icon::Dollar,
        Icon::Clipboard,
        Icon::Meeting,
    ];

    /// Rendered size in the toolbar/settings chrome (audit §6: 14/16/22).
    pub fn size(self) -> f32 {
        match self {
            Icon::Code
            | Icon::Tasks
            | Icon::Notes
            | Icon::Terminal
            | Icon::Workflow
            | Icon::Image
            | Icon::Meeting
            | Icon::Sparkles => 22.0,
            Icon::ChevronUp
            | Icon::ChevronDown
            | Icon::ChevronRight
            | Icon::Close
            | Icon::Check
            | Icon::Copy
            | Icon::Search
            | Icon::Pin
            | Icon::Expand
            | Icon::ExpandWide
            | Icon::History
            | Icon::Restore
            | Icon::Minimize
            | Icon::Plus
            | Icon::Trash
            | Icon::ArrowUp
            | Icon::Download
            | Icon::ExternalLink
            | Icon::Alert
            | Icon::Info
            | Icon::Clock
            | Icon::Star
            | Icon::Play
            | Icon::Pause
            | Icon::Eye
            | Icon::EyeOff
            | Icon::Globe
            | Icon::Tool
            | Icon::Refresh => 14.0,
            _ => 16.0,
        }
    }

    /// Stroke width in *final pixels* (SVG widths are viewBox-relative; at
    /// 14–22 px the audit's 1.5–2.5 range maps to these values).
    pub fn stroke(self) -> f32 {
        match self {
            Icon::Send | Icon::Close | Icon::Check | Icon::Plus => 2.25,
            Icon::Code | Icon::Terminal | Icon::ArrowUp | Icon::Stop => 2.0,
            Icon::Settings | Icon::Notes | Icon::Meeting | Icon::Palette => 1.5,
            _ => 1.75,
        }
    }
}

/// Paints `icon` centered in `rect`.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32, stroke: f32) {
    let side = rect.width().min(rect.height());
    if side <= 0.0 || !side.is_finite() {
        return;
    }
    let scale = side / 24.0;
    // Center the 24×24 authoring box in the target rect.
    let origin = rect.center() - egui::vec2(12.0 * scale, 12.0 * scale);
    let pen = Pen {
        painter,
        origin,
        scale,
        stroke: Stroke::new(stroke.max(0.5), color),
        color,
    };
    draw(&pen, icon);
}

/// Minimal chrome for an icon-only button: hover fill + outline behind the
/// glyph. The interactive response lives in [`crate::components::icon_button`].
pub fn icon_button(painter: &Painter, rect: Rect, icon: Icon, color: Color32, hovered: bool) {
    if hovered {
        painter.rect_filled(
            rect,
            CornerRadius::same(crate::theme::radius::BUTTON as u8),
            Color32::from_rgba_unmultiplied(255, 255, 255, 26),
        );
        painter.rect_stroke(
            rect,
            CornerRadius::same(crate::theme::radius::BUTTON as u8),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 51)),
            StrokeKind::Inside,
        );
    }
    let side = icon.size().min(rect.width()).min(rect.height()).max(1.0);
    let target = Rect::from_center_size(rect.center(), egui::vec2(side, side));
    paint_icon(painter, target, icon, color, icon.stroke());
}

struct Pen<'a> {
    painter: &'a Painter,
    origin: Pos2,
    scale: f32,
    stroke: Stroke,
    color: Color32,
}

impl Pen<'_> {
    fn p(&self, x: f32, y: f32) -> Pos2 {
        self.origin + egui::vec2(x, y) * self.scale
    }

    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32) {
        self.painter.add(Shape::line(
            vec![self.p(x1, y1), self.p(x2, y2)],
            self.stroke,
        ));
    }

    fn poly(&self, points: &[(f32, f32)]) {
        if points.len() < 2 {
            return;
        }
        let mapped = points.iter().map(|(x, y)| self.p(*x, *y)).collect();
        self.painter.add(Shape::line(mapped, self.stroke));
    }

    fn closed(&self, points: &[(f32, f32)]) {
        if points.len() < 3 {
            return;
        }
        let mapped = points.iter().map(|(x, y)| self.p(*x, *y)).collect();
        self.painter.add(Shape::closed_line(mapped, self.stroke));
    }

    fn dot(&self, x: f32, y: f32, radius: f32) {
        self.painter
            .circle_filled(self.p(x, y), radius * self.scale, self.color);
    }

    fn circle(&self, x: f32, y: f32, radius: f32) {
        self.painter.circle_stroke(
            self.p(x, y),
            radius * self.scale,
            Stroke::new(self.stroke.width, self.color),
        );
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let rect = Rect::from_min_size(self.p(x, y), egui::vec2(w, h) * self.scale);
        self.painter.rect_stroke(
            rect,
            CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8),
            self.stroke,
            StrokeKind::Middle,
        );
    }

    fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let rect = Rect::from_min_size(self.p(x, y), egui::vec2(w, h) * self.scale);
        self.painter.rect_filled(
            rect,
            CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8),
            self.color,
        );
    }

    fn fill_poly(&self, points: &[(f32, f32)]) {
        if points.len() < 3 {
            return;
        }
        let mapped = points.iter().map(|(x, y)| self.p(*x, *y)).collect();
        self.painter
            .add(Shape::convex_polygon(mapped, self.color, Stroke::NONE));
    }

    /// Screen-space arc; angles in degrees, 0 = +x, 90 = +y (down).
    fn arc(&self, cx: f32, cy: f32, radius: f32, start_deg: f32, end_deg: f32) {
        let sweep = (end_deg - start_deg).abs();
        let segments = ((sweep / 15.0).ceil() as usize).max(2);
        let mut points = Vec::with_capacity(segments + 1);
        for index in 0..=segments {
            let t = index as f32 / segments as f32;
            let angle = (start_deg + (end_deg - start_deg) * t).to_radians();
            points.push(self.p(cx + radius * angle.cos(), cy + radius * angle.sin()));
        }
        self.painter.add(Shape::line(points, self.stroke));
    }
}

fn draw(pen: &Pen<'_>, icon: Icon) {
    use Icon::*;
    match icon {
        Send => {
            pen.line(12.0, 19.0, 12.0, 5.0);
            pen.poly(&[(5.0, 12.0), (12.0, 5.0), (19.0, 12.0)]);
        }
        Stop => {
            pen.fill_rect(6.0, 6.0, 12.0, 12.0, 2.0);
        }
        Mic => {
            // Rounded capsule body (Feather path approximated by an arc box).
            pen.poly(&[
                (9.0, 5.0),
                (9.0, 3.5),
                (10.5, 2.0),
                (13.5, 2.0),
                (15.0, 3.5),
                (15.0, 10.0),
                (13.5, 12.0),
                (10.5, 12.0),
                (9.0, 10.0),
                (9.0, 5.0),
            ]);
            pen.poly(&[(5.0, 10.0), (5.0, 12.0)]);
            pen.arc(12.0, 12.0, 7.0, 0.0, 180.0);
            pen.poly(&[(19.0, 12.0), (19.0, 10.0)]);
            pen.line(12.0, 19.0, 12.0, 22.0);
        }
        Settings => {
            // Sliders glyph from `settings/icons.tsx`: two rails + two knobs.
            pen.line(22.0, 6.5, 16.0, 6.5);
            pen.line(6.0, 6.5, 2.0, 6.5);
            pen.circle(10.0, 6.5, 3.5);
            pen.line(22.0, 17.5, 18.0, 17.5);
            pen.line(8.0, 17.5, 2.0, 17.5);
            pen.circle(14.0, 17.5, 3.5);
        }
        Pin => {
            pen.line(12.0, 17.0, 12.0, 22.0);
            pen.poly(&[
                (9.0, 10.8),
                (9.0, 5.0),
                (15.0, 5.0),
                (15.0, 10.8),
                (16.5, 12.5),
                (19.0, 13.4),
                (19.0, 17.0),
                (5.0, 17.0),
                (5.0, 13.4),
                (7.5, 12.5),
                (9.0, 10.8),
            ]);
        }
        Expand => {
            pen.poly(&[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)]);
            pen.poly(&[(9.0, 21.0), (3.0, 21.0), (3.0, 15.0)]);
            pen.line(21.0, 3.0, 14.0, 10.0);
            pen.line(3.0, 21.0, 10.0, 14.0);
        }
        ExpandWide => {
            pen.line(12.0, 12.0, 3.0, 12.0);
            pen.poly(&[(7.0, 8.0), (3.0, 12.0), (7.0, 16.0)]);
            pen.line(12.0, 12.0, 21.0, 12.0);
            pen.poly(&[(17.0, 8.0), (21.0, 12.0), (17.0, 16.0)]);
        }
        Search => {
            pen.circle(11.0, 11.0, 7.0);
            pen.line(16.65, 16.65, 21.0, 21.0);
        }
        History | Restore => {
            // rotate-ccw: near-full ring with an arrow at the top-left.
            pen.arc(12.0, 12.0, 9.0, 200.0, 520.0);
            pen.poly(&[(1.0, 4.0), (1.0, 10.0), (7.0, 10.0)]);
        }
        Plus => {
            pen.line(12.0, 5.0, 12.0, 19.0);
            pen.line(5.0, 12.0, 19.0, 12.0);
        }
        Close => {
            pen.line(6.0, 6.0, 18.0, 18.0);
            pen.line(18.0, 6.0, 6.0, 18.0);
        }
        ChevronUp => pen.poly(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
        ChevronDown => pen.poly(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        ChevronRight => pen.poly(&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]),
        Check => pen.poly(&[(4.0, 12.5), (9.5, 18.0), (20.0, 6.0)]),
        Copy => {
            pen.rect(8.0, 8.0, 14.0, 14.0, 2.0);
            pen.poly(&[
                (16.0, 8.0),
                (16.0, 6.0),
                (14.0, 4.0),
                (6.0, 4.0),
                (4.0, 6.0),
                (4.0, 14.0),
                (6.0, 16.0),
                (8.0, 16.0),
            ]);
        }
        Trash => {
            pen.line(3.0, 6.0, 21.0, 6.0);
            pen.poly(&[(8.0, 6.0), (8.0, 4.0), (16.0, 4.0), (16.0, 6.0)]);
            pen.poly(&[
                (19.0, 6.0),
                (18.0, 20.0),
                (6.0, 20.0),
                (5.0, 6.0),
            ]);
            pen.line(10.0, 11.0, 10.0, 17.0);
            pen.line(14.0, 11.0, 14.0, 17.0);
        }
        Code => {
            pen.poly(&[(8.0, 7.0), (3.0, 12.0), (8.0, 17.0)]);
            pen.poly(&[(16.0, 7.0), (21.0, 12.0), (16.0, 17.0)]);
        }
        Tasks => {
            pen.line(4.0, 6.0, 20.0, 6.0);
            pen.line(4.0, 12.0, 20.0, 12.0);
            pen.line(4.0, 18.0, 14.0, 18.0);
            pen.poly(&[(16.0, 16.0), (18.0, 18.0), (22.0, 14.0)]);
        }
        Notes => {
            pen.closed(&[
                (14.0, 3.0),
                (4.0, 3.0),
                (4.0, 21.0),
                (6.0, 21.0),
                (18.0, 21.0),
                (20.0, 19.0),
                (20.0, 9.0),
            ]);
            pen.poly(&[(14.0, 3.0), (14.0, 9.0), (20.0, 9.0)]);
            pen.line(8.0, 13.0, 16.0, 13.0);
            pen.line(8.0, 17.0, 13.0, 17.0);
        }
        Terminal => {
            pen.poly(&[(4.0, 17.0), (10.0, 11.0), (4.0, 5.0)]);
            pen.line(12.0, 19.0, 20.0, 19.0);
        }
        Workflow => {
            pen.rect(3.0, 3.0, 8.0, 8.0, 2.0);
            pen.rect(13.0, 13.0, 8.0, 8.0, 2.0);
            pen.poly(&[(7.0, 11.0), (7.0, 15.0), (9.0, 17.0), (13.0, 17.0)]);
        }
        Image => {
            pen.rect(3.0, 3.0, 18.0, 18.0, 2.0);
            pen.circle(8.5, 8.5, 1.5);
            pen.poly(&[(21.0, 15.0), (16.0, 10.0), (5.0, 21.0)]);
        }
        Attach => {
            // Paperclip: nested spiral reads correctly at 16 px.
            pen.poly(&[
                (21.0, 11.0),
                (12.0, 20.0),
                (8.0, 20.0),
                (5.0, 17.0),
                (5.0, 13.0),
                (14.0, 4.0),
                (17.0, 4.0),
                (19.0, 6.0),
                (19.0, 9.0),
                (11.0, 17.0),
            ]);
        }
        Sparkles => {
            pen.fill_poly(&[
                (12.0, 3.0),
                (13.8, 8.2),
                (19.0, 10.0),
                (13.8, 11.8),
                (12.0, 17.0),
                (10.2, 11.8),
                (5.0, 10.0),
                (10.2, 8.2),
            ]);
            pen.line(19.0, 3.0, 19.0, 6.0);
            pen.line(17.5, 4.5, 20.5, 4.5);
        }
        Globe => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(3.0, 12.0, 21.0, 12.0);
            pen.poly(&[
                (12.0, 3.0),
                (15.0, 7.0),
                (16.0, 12.0),
                (15.0, 17.0),
                (12.0, 21.0),
                (9.0, 17.0),
                (8.0, 12.0),
                (9.0, 7.0),
                (12.0, 3.0),
            ]);
        }
        Tool => {
            pen.arc(17.0, 7.0, 4.0, 150.0, 390.0);
            pen.line(14.2, 9.8, 4.0, 20.0);
            pen.line(2.0, 22.0, 4.0, 20.0);
        }
        Folder => {
            pen.closed(&[
                (3.0, 19.0),
                (3.0, 5.0),
                (4.0, 4.0),
                (9.0, 4.0),
                (11.0, 7.0),
                (20.0, 7.0),
                (21.0, 8.0),
                (21.0, 19.0),
                (20.0, 20.0),
                (4.0, 20.0),
            ]);
        }
        File => {
            pen.closed(&[
                (14.0, 3.0),
                (4.0, 3.0),
                (4.0, 21.0),
                (20.0, 21.0),
                (20.0, 9.0),
            ]);
            pen.poly(&[(14.0, 3.0), (14.0, 9.0), (20.0, 9.0)]);
        }
        Server => {
            pen.rect(2.0, 3.0, 20.0, 8.0, 2.0);
            pen.rect(2.0, 13.0, 20.0, 8.0, 2.0);
            pen.dot(6.0, 7.0, 0.9);
            pen.dot(6.0, 17.0, 0.9);
        }
        ArrowUp => {
            pen.line(12.0, 19.0, 12.0, 5.0);
            pen.poly(&[(5.0, 12.0), (12.0, 5.0), (19.0, 12.0)]);
        }
        Minimize => pen.line(5.0, 12.0, 19.0, 12.0),
        Eye => {
            pen.arc(12.0, 12.0, 10.0, 200.0, 340.0);
            pen.arc(12.0, 12.0, 10.0, 20.0, 160.0);
            pen.circle(12.0, 12.0, 3.0);
        }
        EyeOff => {
            pen.arc(12.0, 12.0, 10.0, 200.0, 340.0);
            pen.arc(12.0, 12.0, 10.0, 20.0, 160.0);
            pen.line(2.0, 2.0, 22.0, 22.0);
        }
        Refresh => {
            pen.arc(12.0, 12.0, 9.0, 200.0, 520.0);
            pen.poly(&[(23.0, 4.0), (23.0, 10.0), (17.0, 10.0)]);
            pen.poly(&[(1.0, 20.0), (1.0, 14.0), (7.0, 14.0)]);
        }
        Download => {
            pen.poly(&[
                (3.0, 15.0),
                (3.0, 19.0),
                (5.0, 21.0),
                (19.0, 21.0),
                (21.0, 19.0),
                (21.0, 15.0),
            ]);
            pen.poly(&[(7.0, 10.0), (12.0, 15.0), (17.0, 10.0)]);
            pen.line(12.0, 15.0, 12.0, 3.0);
        }
        ExternalLink => {
            pen.poly(&[
                (18.0, 13.0),
                (18.0, 19.0),
                (16.0, 21.0),
                (4.0, 21.0),
                (2.0, 19.0),
                (2.0, 6.0),
                (4.0, 4.0),
                (11.0, 4.0),
            ]);
            pen.poly(&[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)]);
            pen.line(10.0, 14.0, 21.0, 3.0);
        }
        Alert => {
            pen.closed(&[(12.0, 3.0), (2.0, 20.0), (22.0, 20.0)]);
            pen.line(12.0, 9.0, 12.0, 14.0);
            pen.dot(12.0, 17.0, 0.9);
        }
        Info => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(12.0, 16.0, 12.0, 11.0);
            pen.dot(12.0, 8.0, 0.9);
        }
        Clock => {
            pen.circle(12.0, 12.0, 9.0);
            pen.poly(&[(12.0, 6.0), (12.0, 12.0), (16.0, 14.0)]);
        }
        Star => {
            pen.closed(&[
                (12.0, 2.0),
                (15.1, 8.3),
                (22.0, 9.3),
                (17.0, 14.1),
                (18.2, 21.0),
                (12.0, 17.8),
                (5.8, 21.0),
                (7.0, 14.1),
                (2.0, 9.3),
                (8.9, 8.3),
            ]);
        }
        Play => pen.fill_poly(&[(7.0, 3.0), (20.0, 12.0), (7.0, 21.0)]),
        Pause => {
            pen.fill_rect(7.0, 5.0, 3.5, 14.0, 1.0);
            pen.fill_rect(13.5, 5.0, 3.5, 14.0, 1.0);
        }
        Key => {
            pen.circle(7.5, 15.5, 4.5);
            pen.line(10.8, 12.2, 21.0, 2.0);
            pen.poly(&[(16.0, 7.0), (19.0, 10.0)]);
            pen.poly(&[(18.5, 4.5), (20.5, 6.5)]);
        }
        Lock => {
            pen.rect(3.0, 11.0, 18.0, 11.0, 2.0);
            pen.poly(&[
                (7.0, 11.0),
                (7.0, 7.0),
                (9.0, 5.0),
                (15.0, 5.0),
                (17.0, 7.0),
                (17.0, 11.0),
            ]);
        }
        Palette => {
            pen.circle(12.0, 12.0, 9.0);
            pen.dot(8.0, 9.0, 1.1);
            pen.dot(12.0, 7.5, 1.1);
            pen.dot(16.0, 9.0, 1.1);
            pen.dot(7.5, 14.0, 1.1);
            pen.dot(12.0, 16.5, 1.1);
        }
        Keyboard => {
            pen.rect(2.0, 6.0, 20.0, 12.0, 2.0);
            for x in [6.0, 10.0, 14.0, 18.0] {
                pen.dot(x, 10.0, 0.8);
            }
            pen.dot(8.0, 14.0, 0.8);
            pen.dot(16.0, 14.0, 0.8);
        }
        Dollar => {
            pen.line(12.0, 1.0, 12.0, 23.0);
            pen.poly(&[
                (17.0, 5.0),
                (9.5, 5.0),
                (7.0, 7.0),
                (7.0, 9.0),
                (9.0, 11.0),
                (15.0, 13.0),
                (17.0, 15.0),
                (17.0, 17.0),
                (14.5, 19.0),
                (6.0, 19.0),
            ]);
        }
        Clipboard => {
            pen.poly(&[
                (16.0, 4.0),
                (18.0, 4.0),
                (20.0, 6.0),
                (20.0, 20.0),
                (18.0, 22.0),
                (6.0, 22.0),
                (4.0, 20.0),
                (4.0, 6.0),
                (6.0, 4.0),
                (8.0, 4.0),
            ]);
            pen.rect(8.0, 2.0, 8.0, 4.0, 1.0);
            pen.line(8.0, 11.0, 16.0, 11.0);
            pen.line(8.0, 15.0, 14.0, 15.0);
            pen.line(8.0, 19.0, 13.0, 19.0);
        }
        Meeting => {
            pen.rect(2.5, 6.0, 13.0, 12.0, 2.0);
            pen.poly(&[(15.5, 10.0), (20.5, 7.0), (20.5, 17.0), (15.5, 14.0)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, RawInput, Vec2};

    fn count_shapes(icon: Option<Icon>) -> usize {
        let ctx = Context::default();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| match icon {
                    Some(icon) => paint_icon(
                        ui.painter(),
                        Rect::from_min_size(Pos2::new(8.0, 8.0), Vec2::splat(32.0)),
                        icon,
                        Color32::WHITE,
                        icon.stroke(),
                    ),
                    None => {
                        let mut x = 8.0;
                        let mut y = 8.0;
                        for icon in Icon::ALL {
                            let rect = Rect::from_min_size(
                                Pos2::new(x, y),
                                Vec2::splat(if icon == Icon::Code { 22.0 } else { 16.0 }),
                            );
                            paint_icon(ui.painter(), rect, icon, Color32::WHITE, icon.stroke());
                            x += 34.0;
                            if x > 700.0 {
                                x = 8.0;
                                y += 34.0;
                            }
                        }
                        icon_button(
                            ui.painter(),
                            Rect::from_min_size(Pos2::new(8.0, 500.0), Vec2::splat(32.0)),
                            Icon::Settings,
                            Color32::WHITE,
                            true,
                        );
                    }
                });
        });
        output.textures_delta.clear();
        output.shapes.len()
    }

    #[test]
    fn all_icons_paint_shapes() {
        assert!(count_shapes(None) > 40);
    }

    #[test]
    fn each_icon_emits_at_least_one_shape() {
        for icon in Icon::ALL {
            assert!(count_shapes(Some(icon)) >= 1, "{icon:?} painted nothing");
        }
    }

    #[test]
    fn degenerate_rects_do_not_panic() {
        let ctx = Context::default();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    for icon in Icon::ALL {
                        paint_icon(
                            ui.painter(),
                            Rect::from_min_size(Pos2::ZERO, Vec2::ZERO),
                            icon,
                            Color32::WHITE,
                            1.5,
                        );
                    }
                });
        });
        output.textures_delta.clear();
    }

    #[test]
    fn sizes_and_strokes_follow_the_audit() {
        assert_eq!(Icon::Code.size(), 22.0);
        assert_eq!(Icon::Tasks.size(), 22.0);
        assert_eq!(Icon::Settings.size(), 16.0);
        assert_eq!(Icon::Close.size(), 14.0);
        for icon in Icon::ALL {
            assert!(
                (1.5..=2.5).contains(&icon.stroke()),
                "{icon:?} stroke {}",
                icon.stroke()
            );
            assert!(icon.size() >= 14.0 && icon.size() <= 22.0);
        }
    }
}
