//! What each part of the window adds and how much of the desktop it lets
//! through, as the two backdrops `render.rs` draws over.

pub const CORNER: f32 = 16.0;

/// How the window shows the desktop (Settings → Appearance).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    /// Opaque: the colours macOS uses with "Reduce transparency".
    Solid,
    /// See-through. `blurred` when the desktop blurs behind the window; without
    /// blur less comes through, with a fine grain, so text stays readable.
    SeeThrough { blurred: bool },
    /// Opaque in the window itself: the glass is drawn over a capture of the screen.
    Captured,
}

/// What one region of the window adds (grey level) and lets through.
struct Surface {
    emit: f32,
    through: f32,
}

fn surface(look: Look, light: bool, sidebar: bool) -> Surface {
    let solid = |dark: f32, bright: f32| Surface { emit: if light { bright } else { dark } / 255.0, through: 0.0 };
    match look {
        Look::Solid | Look::Captured => if sidebar { solid(20.0, 226.0) } else { solid(35.0, 236.0) },
        Look::SeeThrough { blurred } => {
            // macOS: window 0.75 and sidebar 0.55 of the blurred desktop (fitted, docs/look/SPEC.md).
            let through = match (blurred, sidebar) {
                (true, false) => if light { 0.60 } else { 0.75 },
                (true, true) => if light { 0.50 } else { 0.55 },
                (false, false) => if light { 0.35 } else { 0.45 },
                (false, true) => if light { 0.25 } else { 0.30 },
            };
            Surface { emit: if light { (1.0 - through) * 0.96 } else { 0.0 }, through }
        }
    }
}

/// A darker panel in the window's own material (the sidebar), in points.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Panel {
    pub rect: [f32; 4],
    pub radius: f32,
}

/// The two backdrops for a window of `size` pixels: what it adds, and that plus
/// what it lets through. `None` look: an opaque window in the theme's colour (Settings).
pub fn content(size: (u32, u32), scale: f32, panel: Option<Panel>, look: Option<Look>, light: bool) -> (Vec<u8>, Vec<u8>) {
    let n = (size.0 * size.1) as usize;
    let (mut over_black, mut over_grey) = (Vec::with_capacity(n * 4), Vec::with_capacity(n * 4));
    let radius = CORNER * scale;
    let window = look.map_or(Surface { emit: if light { 236.0 } else { 30.0 } / 255.0, through: 0.0 }, |l| surface(l, light, false));
    let side = look.map(|l| surface(l, light, true));
    let grain = matches!(look, Some(Look::SeeThrough { blurred: false }));
    let mut seed = 0x9E37_79B9u32;
    for y in 0..size.1 {
        for x in 0..size.0 {
            let inside = corner_alpha(x as f32 + 0.5, y as f32 + 0.5, size, radius);
            let (px, py) = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
            let s = panel.zip(side.as_ref()).map_or(0.0, |(p, _)| rounded_coverage(px - p.rect[0], py - p.rect[1], (p.rect[2], p.rect[3]), p.radius, scale));
            let side = side.as_ref().unwrap_or(&window);
            let mut emit = window.emit + (side.emit - window.emit) * s;
            let through = window.through + (side.through - window.through) * s;
            if grain {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                emit += (seed as f32 / u32::MAX as f32 - 0.5) * 0.03 * (1.0 - through);
            }
            let a = (inside * emit.clamp(0.0, 1.0) * 255.0).round() as u8;
            let b = ((inside * (emit.clamp(0.0, 1.0) + through) + (1.0 - inside)).min(1.0) * 255.0).round() as u8;
            over_black.extend_from_slice(&[a, a, a, 255]);
            over_grey.extend_from_slice(&[b, b, b, 255]);
        }
    }
    (over_black, over_grey)
}

/// Coverage of a rounded rectangle of `size` points at `(x, y)` points from its corner.
fn rounded_coverage(x: f32, y: f32, size: (f32, f32), r: f32, scale: f32) -> f32 {
    let cx = x.clamp(r, size.0 - r);
    let cy = y.clamp(r, size.1 - r);
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    ((r - d) * scale + 0.5).clamp(0.0, 1.0)
}

/// Coverage of the window's rounded rectangle at a pixel centre.
fn corner_alpha(x: f32, y: f32, size: (u32, u32), r: f32) -> f32 {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let cx = x.clamp(r, w - r);
    let cy = y.clamp(r, h - r);
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    (r + 0.5 - d).clamp(0.0, 1.0)
}

/// What a blurring compositor shows behind the window (snapshots): the desktop
/// with the macOS window blur, σ 115 pt.
pub fn blurred(desktop: &image::RgbaImage) -> image::RgbaImage {
    use image::imageops;
    let (w, h) = desktop.dimensions();
    let small = imageops::resize(desktop, (w / 8).max(1), (h / 8).max(1), imageops::FilterType::Triangle);
    imageops::resize(&imageops::blur(&small, 115.0 / 8.0), w, h, imageops::FilterType::Triangle)
}
