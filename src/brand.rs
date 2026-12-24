//! Pure-vector brand wordmark, animated status dot, input-slot ripple, and
//! edge-fade incipit painters.
//!
//! All geometry is drawn directly through `cpui::Painter` with zero system font
//! dependency for the brand mark, adapting dynamically to the active `cpui::Theme`.

use cpui::{
    Color, ColorStop, FillRule, Font, GradientShape, LineCap, LineJoin, Painter, Path, Rect,
    StrokeStyle,
};
use std::f32::consts::TAU;

/// Logical aspect ratio of the `glossa` 4.8° Book-Lift wordmark (`126 × 45`).
pub const WORDMARK_WIDTH: f32 = 46.0;
pub const WORDMARK_HEIGHT: f32 = 16.5;

/// Duration of one breathing/ripple cycle while translating.
const PULSE_PERIOD_SECS: f32 = 1.5;
/// Duration of the one-shot settle bloom after a result arrives.
pub const SETTLE_BLOOM_SECS: f32 = 0.45;
/// Duration of the one-shot sunlit page sheen across the wordmark on launch / completion.
pub const WORDMARK_SHEEN_SECS: f32 = 0.65;
/// Resting opacity of the quiet brand wordmark.
const WORDMARK_REST_ALPHA: f32 = 0.60;
/// Duration of the one-shot expanding ripple when the input slot is clicked/focused.
pub const FOCUS_RIPPLE_SECS: f32 = 0.36;
/// Outer bleed margin reserved around the input slot for the expanding click ripple.
pub const INPUT_RIPPLE_BLEED: f32 = 4.0;

/// Animation state for the bottom-dock status dot.
#[derive(Debug, Clone, Copy)]
pub enum DotPhase {
    Idle,
    Working { elapsed_secs: f32 },
    Settled { color: Color, bloom_progress: f32 },
}

/// Visual state for the whisper-quiet input slot background, border, and click ripple.
#[derive(Debug, Clone, Copy)]
pub struct InputSlotVisual {
    /// Smoothly animated reveal factor (`0.0` resting → `1.0` hovered/focused).
    pub reveal: f32,
    pub focused: bool,
    /// `Some(0.0..1.0)` while the one-shot focus click ripple is radiating outward.
    pub focus_ripple: Option<f32>,
}

/// Paints the locked 4.8° Book-Lift pure-vector `glossa` wordmark:
/// flat grounded `g` + vertical accent spine `l` + sunlit 4.8°-lifted `ossa`.
///
/// When `sheen_progress` is `Some(0.0..1.0)`, sweeps a soft angled sunlit highlight
/// across the letter paths (masked to the glyph geometry) and briefly warms the spine.
pub fn paint_wordmark(p: &mut Painter<'_>, sheen_progress: Option<f32>) {
    let (w, h) = p.size();
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let s = (h / 45.0).min(w / 126.0);
    let theme = *p.theme();
    let alpha = WORDMARK_REST_ALPHA;

    let eased_sheen = sheen_progress.map(|raw| {
        let t = raw.clamp(0.0, 1.0);
        if t < 0.5 {
            2.0 * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
        }
    });
    let spine_boost = eased_sheen.map_or(0.0, |eased| {
        let d = (eased - 0.27) / 0.22;
        if d.abs() < 1.0 {
            (d * std::f32::consts::FRAC_PI_2).cos().powi(2) * 0.38
        } else {
            0.0
        }
    });

    let ink = theme.foreground.alpha(alpha);
    let spine = theme.accent.alpha((alpha + 0.12 + spine_boost).min(1.0));
    let sunlit = theme.foreground.alpha(alpha * 0.68);

    // 1. Flat grounded `g` (resting page on desk)
    let g_path = build_g_path(s);
    p.fill_path(&g_path, FillRule::EvenOdd, ink);

    // 2. Vertical book spine `l` (4.0 units matching g/a stem weight, subpixel vector path)
    let mut l_path = Path::new();
    l_path.rounded_rect(Rect::new(31.8 * s, 5.4 * s, 4.0 * s, 29.2 * s), 2.0 * s);
    p.fill_path(&l_path, FillRule::NonZero, spine);

    // 3. Sunlit `ossa` lifting at 4.8° isometric shear from the spine
    let ossa_path = build_ossa_path(s);
    p.fill_path(&ossa_path, FillRule::EvenOdd, sunlit);

    // 4. Optional one-shot sunlit page sheen clipped to the vector glyphs
    if let Some(eased) = eased_sheen {
        let bg_luma =
            theme.background.r * 0.299 + theme.background.g * 0.587 + theme.background.b * 0.114;
        let is_dark = bg_luma < 0.5;
        let white = Color::hex(0xFFFFFF);
        let peak_color = if is_dark {
            white
        } else {
            theme.accent.mix(white, 0.35)
        };
        let peak_alpha = if is_dark { 0.82 } else { 0.76 };

        let span = 126.0 * s;
        let cx = (-0.18 + eased * 1.36) * span;
        let band_half = 32.0 * s;
        let area = Rect::new(cx - band_half, 0.0, band_half * 2.0, 45.0 * s);
        let stops = [
            ColorStop::new(peak_color.alpha(0.0), 0.0),
            ColorStop::new(theme.accent.alpha(0.30), 0.35),
            ColorStop::new(peak_color.alpha(peak_alpha), 0.5),
            ColorStop::new(theme.accent.alpha(0.30), 0.65),
            ColorStop::new(peak_color.alpha(0.0), 1.0),
        ];
        let shape = GradientShape::Linear(72.0);
        p.fill_path_gradient(&g_path, FillRule::EvenOdd, shape, &stops, area);
        p.fill_path_gradient(&l_path, FillRule::NonZero, shape, &stops, area);
        p.fill_path_gradient(&ossa_path, FillRule::EvenOdd, shape, &stops, area);
    }
}

/// Paints a subpixel-antialiased filled circle using vector `Path` geometry
/// (avoids integer pixel-snapping jumps on small animated radii).
fn fill_smooth_circle(p: &mut Painter<'_>, center: (f32, f32), radius: f32, color: Color) {
    let mut path = Path::new();
    path.arc(center, radius, 0.0, TAU).close();
    p.fill_path(&path, FillRule::NonZero, color);
}

/// Paints a subpixel-antialiased circle outline using vector `Path` geometry.
fn stroke_smooth_circle(
    p: &mut Painter<'_>,
    center: (f32, f32),
    radius: f32,
    width: f32,
    color: Color,
) {
    let mut path = Path::new();
    path.arc(center, radius, 0.0, TAU).close();
    p.stroke_path(&path, StrokeStyle::new(width), color);
}

/// Paints the whisper-quiet animated status dot (zero tooltip, subpixel smooth).
pub fn paint_status_dot(p: &mut Painter<'_>, phase: DotPhase) {
    let (w, h) = p.size();
    let center = (w * 0.5, h * 0.5);
    let theme = *p.theme();

    match phase {
        DotPhase::Idle => {
            fill_smooth_circle(p, center, 2.7, theme.muted_foreground.alpha(0.42));
        }
        DotPhase::Working { elapsed_secs } => {
            let cycle = (elapsed_secs % PULSE_PERIOD_SECS) / PULSE_PERIOD_SECS;
            let breath = 0.5 - 0.5 * (cycle * TAU).cos();
            let core_r = 2.75 + 0.35 * breath;
            let core_alpha = 0.72 + 0.28 * breath;

            // Ease-out expanding ripple ring
            let ease = 1.0 - (1.0 - cycle).powi(3);
            let ring_r = 2.9 + 4.3 * ease;
            let ring_alpha = 0.62 * (1.0 - ease);

            if ring_alpha > 0.02 {
                stroke_smooth_circle(p, center, ring_r, 1.25, theme.accent.alpha(ring_alpha));
            }
            fill_smooth_circle(p, center, core_r, theme.accent.alpha(core_alpha));
        }
        DotPhase::Settled {
            color,
            bloom_progress,
        } => {
            if bloom_progress < 1.0 {
                let ease = 1.0 - (1.0 - bloom_progress).powi(3);
                let ring_r = 3.0 + 3.8 * ease;
                let ring_alpha = 0.50 * (1.0 - ease);
                if ring_alpha > 0.02 {
                    stroke_smooth_circle(p, center, ring_r, 1.2, color.alpha(ring_alpha));
                }
            }
            fill_smooth_circle(p, center, 3.0, color);
        }
    }
}

/// Paints the whisper input slot:
/// - Resting: faint recessed surface, borderless
/// - Hover / Focus: full crisp `theme.surface` fill + clean border
/// - Click / Focus: subtle resting halo + one-shot expanding rounded-rect ripple
pub fn paint_input_slot(p: &mut Painter<'_>, visual: InputSlotVisual) {
    let (w, h) = p.size();
    let bleed = INPUT_RIPPLE_BLEED;
    if w <= bleed * 2.0 + 2.0 || h <= bleed * 2.0 + 2.0 {
        return;
    }

    let theme = *p.theme();
    let t = visual.reveal.clamp(0.0, 1.0);
    let box_rect = Rect::new(bleed, bleed, w - bleed * 2.0, h - bleed * 2.0);
    let radius = 6.0;

    // 1. One-shot expanding click/focus ripple outside the input frame
    if let Some(progress) = visual.focus_ripple {
        let clamped = progress.clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - clamped).powi(3);
        let spread = bleed * ease;
        let ripple_rect = Rect::new(
            box_rect.x - spread,
            box_rect.y - spread,
            box_rect.w + spread * 2.0,
            box_rect.h + spread * 2.0,
        );
        let ripple_alpha = 0.58 * (1.0 - ease);
        if ripple_alpha > 0.015 {
            let mut ripple_path = Path::new();
            ripple_path.rounded_rect(ripple_rect, radius + spread * 0.65);
            p.stroke_path(
                &ripple_path,
                StrokeStyle::new(1.55 - 0.5 * ease),
                theme.accent.alpha(ripple_alpha),
            );
        }
    }

    // 2. Subtle steady outer focus halo while focused
    if visual.focused {
        let halo_rect = Rect::new(
            box_rect.x - 1.5,
            box_rect.y - 1.5,
            box_rect.w + 3.0,
            box_rect.h + 3.0,
        );
        let mut halo_path = Path::new();
        halo_path.rounded_rect(halo_rect, radius + 1.2);
        p.stroke_path(&halo_path, StrokeStyle::new(2.2), theme.accent.alpha(0.16));
    }

    // 3. Slot background: resting faint tint → full crisp `theme.surface` on hover/focus
    let rest_bg = theme.background.mix(theme.foreground, 0.045);
    let fill_color = rest_bg.mix(theme.surface, t);
    p.rounded(box_rect, radius, fill_color);

    // 4. Crisp 1px border on hover/focus
    if t > 0.02 || visual.focused {
        let border_color = if visual.focused {
            theme.accent.alpha(0.68)
        } else {
            theme.border.alpha(t)
        };
        let mut border_path = Path::new();
        border_path.rounded_rect(box_rect, radius);
        p.stroke_path(&border_path, StrokeStyle::new(1.0), border_color);
    }
}

/// Paints the single-icon **Select** watch-mode glyph (Icon A: highlighted word
/// block + serif I-beam text cursor) in pure vector `Path` geometry.
///
/// Off (`Copy` mode): quiet muted stroke.
/// On (`Select` mode): crisp accent stroke with soft accent fill inside the word block.
pub fn paint_select_mode_icon(p: &mut Painter<'_>, active: bool, muted_stroke: Color) {
    let (w, h) = p.size();
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let s = (w / 16.0).min(h / 16.0);
    let ox = (w - 16.0 * s) * 0.5;
    let oy = (h - 16.0 * s) * 0.5;
    let theme = *p.theme();
    let stroke_color = if active { theme.accent } else { muted_stroke };
    let stroke = StrokeStyle::new(1.35 * s)
        .cap(LineCap::Round)
        .join(LineJoin::Round);

    // 1. Highlighted word pill on the left
    let mut pill = Path::new();
    pill.rounded_rect(
        Rect::new(ox + 1.8 * s, oy + 4.8 * s, 7.8 * s, 6.4 * s),
        1.6 * s,
    );
    if active {
        p.fill_path(&pill, FillRule::NonZero, theme.accent.alpha(0.24));
    }
    p.stroke_path(&pill, stroke, stroke_color);

    // 2. Inner word line + serif I-beam cursor on the right
    let mut strokes = Path::new();
    strokes
        .move_to(ox + 4.0 * s, oy + 8.0 * s)
        .line_to(ox + 7.4 * s, oy + 8.0 * s)
        .move_to(ox + 11.6 * s, oy + 3.0 * s)
        .line_to(ox + 14.4 * s, oy + 3.0 * s)
        .move_to(ox + 11.6 * s, oy + 13.0 * s)
        .line_to(ox + 14.4 * s, oy + 13.0 * s)
        .move_to(ox + 13.0 * s, oy + 3.0 * s)
        .line_to(ox + 13.0 * s, oy + 13.0 * s);
    p.stroke_path(&strokes, stroke, stroke_color);
}

/// Paints a single-line prose **Incipit** with smooth right-edge alpha fade
/// (`text-overflow: fade` equivalent) only when the text actually overflows.
pub fn paint_incipit(p: &mut Painter<'_>, text: &str, font: Font, color: Color, bg: Color) {
    let (w, h) = p.size();
    if w <= 2.0 || h <= 2.0 || text.is_empty() {
        return;
    }

    let y = ((h - font.size * 1.25) * 0.5).max(0.0);
    p.text(font, (0.0, y), text, color);

    let text_w = p.measure(font, text);
    if text_w > w {
        let fade_w = (w * 0.24).clamp(24.0, 56.0).min(w);
        let stops = [ColorStop::new(bg.alpha(0.0), 0.0), ColorStop::new(bg, 1.0)];
        p.fill_gradient(
            Rect::new(w - fade_w, 0.0, fade_w, h),
            0.0,
            GradientShape::Linear(90.0),
            &stops,
        );
    }
}

fn build_g_path(s: f32) -> Path {
    let mut p = Path::new();
    // Outer contour of single-storey geometric `g`
    p.move_to(22.8 * s, 14.5 * s)
        .line_to(26.7 * s, 14.5 * s)
        .line_to(26.7 * s, 33.8 * s)
        .cubic_to(26.7 * s, 40.1 * s, 22.9 * s, 43.2 * s, 16.5 * s, 43.2 * s)
        .cubic_to(12.4 * s, 43.2 * s, 9.1 * s, 41.8 * s, 7.0 * s, 39.4 * s)
        .line_to(9.8 * s, 36.8 * s)
        .cubic_to(11.4 * s, 38.6 * s, 13.7 * s, 39.6 * s, 16.4 * s, 39.6 * s)
        .cubic_to(20.4 * s, 39.6 * s, 22.8 * s, 37.6 * s, 22.8 * s, 33.6 * s)
        .line_to(22.8 * s, 30.85 * s)
        .cubic_to(
            21.33 * s,
            33.18 * s,
            18.8 * s,
            34.5 * s,
            15.62 * s,
            34.5 * s,
        )
        .cubic_to(10.03 * s, 34.5 * s, 6.0 * s, 30.15 * s, 6.0 * s, 24.25 * s)
        .cubic_to(6.0 * s, 18.35 * s, 10.03 * s, 14.0 * s, 15.62 * s, 14.0 * s)
        .cubic_to(
            18.8 * s,
            14.0 * s,
            21.33 * s,
            15.32 * s,
            22.8 * s,
            17.65 * s,
        )
        .close();

    // Inner counter of `g`
    p.move_to(16.38 * s, 17.62 * s)
        .cubic_to(
            12.74 * s,
            17.62 * s,
            10.1 * s,
            20.37 * s,
            10.1 * s,
            24.25 * s,
        )
        .cubic_to(
            10.1 * s,
            28.13 * s,
            12.74 * s,
            30.88 * s,
            16.38 * s,
            30.88 * s,
        )
        .cubic_to(
            20.05 * s,
            30.88 * s,
            22.77 * s,
            28.07 * s,
            22.77 * s,
            24.25 * s,
        )
        .cubic_to(
            22.77 * s,
            20.43 * s,
            20.05 * s,
            17.62 * s,
            16.38 * s,
            17.62 * s,
        )
        .close();
    p
}

fn build_ossa_path(s: f32) -> Path {
    // Affine book-lift transform matching SVG: translate(36.7, 0) skewY(-4.8°) scale(0.955, 1)
    let tan_lift = 4.8_f32.to_radians().tan();
    let pt = |x: f32, y: f32| -> (f32, f32) {
        let sx = x * 0.955;
        ((sx + 36.7) * s, (y - sx * tan_lift) * s)
    };

    let mut p = Path::new();
    macro_rules! m {
        ($x:expr, $y:expr) => {{
            let (tx, ty) = pt($x, $y);
            p.move_to(tx, ty);
        }};
    }
    macro_rules! l {
        ($x:expr, $y:expr) => {{
            let (tx, ty) = pt($x, $y);
            p.line_to(tx, ty);
        }};
    }
    macro_rules! c {
        ($x1:expr, $y1:expr, $x2:expr, $y2:expr, $x:expr, $y:expr) => {{
            let (tx1, ty1) = pt($x1, $y1);
            let (tx2, ty2) = pt($x2, $y2);
            let (tx, ty) = pt($x, $y);
            p.cubic_to(tx1, ty1, tx2, ty2, tx, ty);
        }};
    }

    // o outer
    m!(16.5, 14.0);
    c!(22.54, 14.0, 27.01, 18.36, 27.01, 24.25);
    c!(27.01, 30.14, 22.54, 34.5, 16.5, 34.5);
    c!(10.46, 34.5, 5.99, 30.14, 5.99, 24.25);
    c!(5.99, 18.36, 10.46, 14.0, 16.5, 14.0);
    p.close();
    // o inner
    m!(16.5, 17.61);
    c!(12.81, 17.61, 10.09, 20.44, 10.09, 24.25);
    c!(10.09, 28.06, 12.81, 30.89, 16.5, 30.89);
    c!(20.19, 30.89, 22.91, 28.06, 22.91, 24.25);
    c!(22.91, 20.44, 20.19, 17.61, 16.5, 17.61);
    p.close();

    // First s
    m!(29.08, 30.97);
    l!(31.31, 28.31);
    c!(33.22, 30.18, 35.45, 31.13, 38.04, 31.13);
    c!(40.39, 31.13, 41.86, 30.2, 41.86, 28.64);
    c!(41.86, 27.09, 40.29, 26.51, 36.94, 25.78);
    c!(32.46, 24.81, 29.86, 23.42, 29.86, 19.96);
    c!(29.86, 16.35, 33.04, 14.0, 37.61, 14.0);
    c!(40.82, 14.0, 43.47, 15.07, 45.47, 16.88);
    l!(43.42, 19.64);
    c!(41.59, 18.14, 39.66, 17.34, 37.48, 17.34);
    c!(35.24, 17.34, 33.82, 18.21, 33.82, 19.66);
    c!(33.82, 21.03, 35.22, 21.7, 38.73, 22.48);
    c!(43.22, 23.47, 45.85, 24.73, 45.85, 28.36);
    c!(45.85, 32.23, 42.64, 34.5, 37.92, 34.5);
    c!(34.34, 34.5, 31.17, 33.23, 29.08, 30.97);
    p.close();

    // Second s
    m!(48.29, 30.97);
    l!(50.52, 28.31);
    c!(52.43, 30.18, 54.66, 31.13, 57.25, 31.13);
    c!(59.6, 31.13, 61.07, 30.2, 61.07, 28.64);
    c!(61.07, 27.09, 59.5, 26.51, 56.15, 25.78);
    c!(51.67, 24.81, 49.07, 23.42, 49.07, 19.96);
    c!(49.07, 16.35, 52.25, 14.0, 56.82, 14.0);
    c!(60.03, 14.0, 62.68, 15.07, 64.68, 16.88);
    l!(62.63, 19.64);
    c!(60.8, 18.14, 58.87, 17.34, 56.69, 17.34);
    c!(54.45, 17.34, 53.03, 18.21, 53.03, 19.66);
    c!(53.03, 21.03, 54.43, 21.7, 57.94, 22.48);
    c!(62.43, 23.47, 65.06, 24.73, 65.06, 28.36);
    c!(65.06, 32.23, 61.85, 34.5, 57.13, 34.5);
    c!(53.55, 34.5, 50.38, 33.23, 48.29, 30.97);
    p.close();

    // a outer
    m!(84.12, 14.5);
    l!(88.02, 14.5);
    l!(88.02, 34.0);
    l!(84.12, 34.0);
    l!(84.12, 30.85);
    c!(82.65, 33.18, 80.12, 34.5, 76.94, 34.5);
    c!(71.35, 34.5, 67.32, 30.15, 67.32, 24.25);
    c!(67.32, 18.35, 71.35, 14.0, 76.94, 14.0);
    c!(80.12, 14.0, 82.65, 15.32, 84.12, 17.65);
    p.close();
    // a inner
    m!(77.7, 17.62);
    c!(74.06, 17.62, 71.42, 20.37, 71.42, 24.25);
    c!(71.42, 28.13, 74.06, 30.88, 77.7, 30.88);
    c!(81.37, 30.88, 84.09, 28.07, 84.09, 24.25);
    c!(84.09, 20.43, 81.37, 17.62, 77.7, 17.62);
    p.close();

    p
}
