//! "Liquid Glass with screen capture": the screen behind the window, captured
//! through the XDG ScreenCast portal and PipeWire, turned into the macOS
//! window material (docs/look/SPEC.md) for liquid-rust to refract and blur.
//!
//! The capture includes Draconis itself, and GNOME can't leave a window out.
//! So the window lets `THROUGH` of the desktop through: knowing what it drew,
//! Draconis subtracts that and recovers what's behind. Under glass and text
//! it can't, and fills from around; the window's heavy blur hides the seams.
//! The window is found on screen by its traffic lights.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How much of the real screen the window lets through (enough to recover it).
pub const THROUGH: f32 = 0.08;
/// Capture is reduced by this before any processing: the material is a heavy blur.
const DOWN: u32 = 4;
/// The macOS window blur (σ, points) and tones, as in docs/look/SPEC.md.
const SIGMA: f32 = 115.0;
const WINDOW: (f32, f32) = (0.79, -0.126);
const SIDEBAR: (f32, f32) = (0.28, -0.022);

/// What the UI tells the worker about the window, each frame.
#[derive(Clone, Default, PartialEq)]
pub struct Layout {
    pub size: (u32, u32),
    pub scale: f32,
    /// Glass shapes and other areas Draconis draws over, in window pixels.
    pub covered: Vec<[f32; 4]>,
    /// The sidebar panel, in window pixels.
    pub sidebar: Option<[f32; 4]>,
    pub light: bool,
}

/// The two backdrops for the window (see `render.rs`), ready to upload.
pub struct Backdrops {
    pub size: (u32, u32),
    pub over_black: Vec<u8>,
    pub over_grey: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    layout: Layout,
    ready: Option<Backdrops>,
    status: Option<Result<(), String>>,
}

pub struct Capture {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
}

impl Capture {
    /// Ask the portal for the screen (once; the restore token in `token` skips the dialog later).
    pub fn start(token: std::path::PathBuf, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (shared.clone(), stop.clone());
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(repaint);
        std::thread::spawn(move || {
            let result = run(&token, &s, &st, repaint.clone());
            if let Err(why) = result {
                s.lock().unwrap().status = Some(Err(why));
                repaint();
            }
        });
        Self { shared, stop }
    }

    pub fn set_layout(&self, layout: Layout) {
        let mut shared = self.shared.lock().unwrap();
        if shared.layout != layout {
            shared.layout = layout;
        }
    }

    pub fn take(&self) -> Option<Backdrops> {
        self.shared.lock().unwrap().ready.take()
    }

    pub fn status(&self) -> Option<Result<(), String>> {
        self.shared.lock().unwrap().status.clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
fn run(token: &std::path::Path, shared: &Arc<Mutex<Shared>>, stop: &Arc<AtomicBool>, repaint: Arc<dyn Fn() + Send + Sync>) -> Result<(), String> {
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
    use pipewire as pw;
    use pw::spa;

    let saved = std::fs::read_to_string(token).ok();
    let (fd, node) = pollster::block_on(async {
        let proxy = Screencast::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::HIDDEN)
                    .set_sources(SourceType::MONITOR)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(saved.as_deref()),
            )
            .await?;
        let response = proxy.start(&session, None, Default::default()).await?.response()?;
        if let Some(new) = response.restore_token() {
            if let Some(dir) = token.parent() { let _ = std::fs::create_dir_all(dir); }
            let _ = std::fs::write(token, new);
        }
        let node = response.streams().first().map(|s| s.pipe_wire_node_id()).ok_or(ashpd::Error::NoResponse)?;
        let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
        Ok::<_, ashpd::Error>((fd, node))
    })
    .map_err(|e| format!("Screen capture wasn't allowed or isn't available ({e}). Pick it again to retry, or use another look."))?;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_fd_rc(fd, None).map_err(|e| e.to_string())?;
    let stream = pw::stream::StreamBox::new(&core, "draconis-glass", pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    }).map_err(|e| e.to_string())?;

    struct State {
        format: spa::param::video::VideoInfoRaw,
        worker: Worker,
        last: Instant,
    }
    let state = State { format: Default::default(), worker: Worker::default(), last: Instant::now() - Duration::from_secs(1) };
    let shared_frames = shared.clone();
    let notify = repaint.clone();
    let _listener = stream
        .add_local_listener_with_user_data(state)
        .param_changed(|_, state, id, param| {
            let Some(param) = param else { return };
            if id == spa::param::ParamType::Format.as_raw() {
                let _ = state.format.parse(param);
            }
        })
        .process(move |stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            // About ten updates a second is plenty for a blurred backdrop.
            if state.last.elapsed() < Duration::from_millis(90) {
                return;
            }
            state.last = Instant::now();
            let size = state.format.size();
            let bgr = matches!(state.format.format(), spa::param::video::VideoFormat::BGRx | spa::param::video::VideoFormat::BGRA);
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else { return };
            let stride = data.chunk().stride().max(0) as usize;
            let Some(bytes) = data.data() else { return };
            let frame = Screen::from_raw(bytes, size.width, size.height, stride, bgr);
            let layout = shared_frames.lock().unwrap().layout.clone();
            if let Some(backdrops) = state.worker.update(&frame, &layout) {
                let mut s = shared_frames.lock().unwrap();
                s.ready = Some(backdrops);
                s.status = Some(Ok(()));
                drop(s);
                notify();
            }
        })
        .register()
        .map_err(|e| e.to_string())?;

    let format = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(spa::param::format::FormatProperties::MediaType, Id, spa::param::format::MediaType::Video),
        spa::pod::property!(spa::param::format::FormatProperties::MediaSubtype, Id, spa::param::format::MediaSubtype::Raw),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat, Choice, Enum, Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBA
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize, Choice, Range, Rectangle,
            spa::utils::Rectangle { width: 1920, height: 1080 },
            spa::utils::Rectangle { width: 1, height: 1 },
            spa::utils::Rectangle { width: 8192, height: 8192 }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate, Choice, Range, Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 240, denom: 1 }
        ),
    );
    let bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(format))
        .map_err(|e| format!("{e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or("bad format")?];
    stream
        .connect(spa::utils::Direction::Input, Some(node), pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut params)
        .map_err(|e| e.to_string())?;

    let quit = mainloop.clone();
    let stop = stop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stop.load(Ordering::Relaxed) {
            quit.quit();
        }
    });
    timer.update_timer(Some(Duration::from_millis(200)), Some(Duration::from_millis(200))).into_result().map_err(|e| e.to_string())?;
    mainloop.run();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn run(_: &std::path::Path, _: &Arc<Mutex<Shared>>, _: &Arc<AtomicBool>, _: Arc<dyn Fn() + Send + Sync>) -> Result<(), String> {
    Err("Screen capture isn't available on this system yet.".into())
}

/// Snapshots: the backdrops this look gives over a desktop image, as if captured.
pub fn preview(desktop: &image::RgbaImage, origin: (i32, i32), layout: &Layout) -> Option<Backdrops> {
    let mut worker = Worker { origin: Some(origin), bare: true, ..Default::default() };
    worker.update(&Screen::from_raw(desktop.as_raw(), desktop.width(), desktop.height(), 0, false), layout)
}

/// One captured frame, full size, RGB.
struct Screen<'a> {
    bytes: &'a [u8],
    width: u32,
    height: u32,
    stride: usize,
    bgr: bool,
}

impl<'a> Screen<'a> {
    fn from_raw(bytes: &'a [u8], width: u32, height: u32, stride: usize, bgr: bool) -> Self {
        let stride = if stride == 0 { width as usize * 4 } else { stride };
        Self { bytes, width, height, stride, bgr }
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let i = y as usize * self.stride + x as usize * 4;
        let p = &self.bytes[i..i + 3];
        if self.bgr { [p[2], p[1], p[0]] } else { [p[0], p[1], p[2]] }
    }

    /// Averaged down by `DOWN`, in linear light.
    fn reduced(&self) -> (Vec<[f32; 3]>, u32, u32) {
        let (w, h) = (self.width / DOWN, self.height / DOWN);
        let mut out = vec![[0.0; 3]; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0.0f32; 3];
                for dy in 0..DOWN {
                    for dx in 0..DOWN {
                        let p = self.pixel(x * DOWN + dx, y * DOWN + dy);
                        for c in 0..3 { sum[c] += LUT[p[c] as usize]; }
                    }
                }
                out[(y * w + x) as usize] = sum.map(|v| v / (DOWN * DOWN) as f32);
            }
        }
        (out, w, h)
    }

    /// The main window's top-left corner, from its traffic lights (focused colours):
    /// the centre of the red light is 26 pt right of and below the corner.
    fn find_window(&self, scale: f32, near: Option<(i32, i32)>) -> Option<(i32, i32)> {
        let close = |p: [u8; 3], c: [u8; 3]| p.iter().zip(c).all(|(a, b)| (*a as i32 - b as i32).abs() < 18);
        let step = (23.0 * scale).round() as u32;
        let mut reds = Vec::new();
        for y in 0..self.height {
            for x in 0..self.width.saturating_sub(2 * step) {
                if close(self.pixel(x, y), [255, 95, 87])
                    && close(self.pixel(x + step, y), [254, 188, 46])
                    && close(self.pixel(x + 2 * step, y), [40, 200, 64])
                {
                    reds.push((x as i32, y as i32));
                }
            }
        }
        let first = *reds.first()?;
        // Several windows (Settings has lights too): the one nearest to where it was.
        let pick = near.map_or(first, |n| {
            let target = (n.0 + (26.0 * scale) as i32, n.1 + (26.0 * scale) as i32);
            *reds.iter().min_by_key(|r| (r.0 - target.0).abs() + (r.1 - target.1).abs()).unwrap_or(&first)
        });
        let reach = (15.0 * scale) as i32;
        let light: Vec<_> = reds.iter().filter(|r| (r.0 - pick.0).abs() <= reach && (r.1 - pick.1).abs() <= reach).collect();
        let (xs, ys): (Vec<i32>, Vec<i32>) = light.iter().map(|r| (r.0, r.1)).unzip();
        let centre = ((xs.iter().min()? + xs.iter().max()?) / 2, (ys.iter().min()? + ys.iter().max()?) / 2);
        Some((centre.0 - (26.0 * scale).round() as i32, centre.1 - (26.0 * scale).round() as i32))
    }
}

static LUT: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
    let mut t = [0.0; 256];
    for (i, v) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    }
    t
});

fn to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

fn from_srgb(c: f32) -> f32 {
    LUT[(c.clamp(0.0, 1.0) * 255.0).round() as usize]
}

/// Keeps what the window last drew (reduced, sRGB-encoded emission), to subtract it.
#[derive(Default)]
struct Worker {
    origin: Option<(i32, i32)>,
    /// Emission per reduced window pixel, and whether it can be trusted.
    drawn: Vec<(f32, [f32; 3])>,
    drawn_size: (u32, u32),
    /// Previews and tests: the screen is the bare desktop, nothing to subtract.
    bare: bool,
}

impl Worker {
    fn update(&mut self, screen: &Screen, layout: &Layout) -> Option<Backdrops> {
        if layout.size.0 == 0 {
            return None;
        }
        if let Some(found) = screen.find_window(layout.scale, self.origin).filter(|_| !self.bare) {
            if self.origin != Some(found) {
                self.drawn.clear();
            }
            self.origin = Some(found);
        }
        let origin = self.origin?;
        let (mut screen_lin, sw, sh) = screen.reduced();
        // Recover the desktop under the window: C = E + THROUGH·B where nothing else is drawn.
        let (ox, oy) = (origin.0.div_euclid(DOWN as i32), origin.1.div_euclid(DOWN as i32));
        let (ww, wh) = (layout.size.0 / DOWN, layout.size.1 / DOWN);
        let mut weight = vec![1.0f32; (sw * sh) as usize];
        let covered = |x: f32, y: f32| layout.covered.iter().any(|r| x >= r[0] - 6.0 && x <= r[2] + 6.0 && y >= r[1] - 6.0 && y <= r[3] + 6.0);
        for wy in 0..wh {
            for wx in 0..ww {
                let (sx, sy) = (ox + wx as i32, oy + wy as i32);
                if sx < 0 || sy < 0 || sx >= sw as i32 || sy >= sh as i32 { continue; }
                let i = (sy as u32 * sw + sx as u32) as usize;
                let full = ((wx * DOWN) as f32, (wy * DOWN) as f32);
                if self.bare { continue; }
                let known = self.drawn_size == (ww, wh) && !covered(full.0, full.1);
                if !known {
                    weight[i] = 0.0;
                    continue;
                }
                let (_, emit) = self.drawn[(wy * ww + wx) as usize];
                let c = screen_lin[i];
                screen_lin[i] = [0, 1, 2].map(|k| ((to_srgb(c[k]) - emit[k]) / THROUGH).clamp(0.0, 1.0)).map(from_srgb);
            }
        }
        // Heavy blur with holes filled from around (normalised convolution), at a further 1/4.
        let blurred = blur_filled(&screen_lin, &weight, sw, sh, SIGMA * layout.scale / DOWN as f32);
        // The window's material, at reduced size, then up to the window.
        let mut drawn = vec![(0.0, [0.0; 3]); (ww * wh) as usize];
        let sample = |x: f32, y: f32| bilinear(&blurred, sw, sh, x, y);
        let (w, h) = layout.size;
        let mut over_black = Vec::with_capacity((w * h * 4) as usize);
        let mut over_grey = Vec::with_capacity((w * h * 4) as usize);
        let radius = crate::backdrop::CORNER * layout.scale;
        for y in 0..h {
            for x in 0..w {
                let b = sample((origin.0 as f32 + x as f32) / DOWN as f32, (origin.1 as f32 + y as f32) / DOWN as f32);
                let side = layout.sidebar.map_or(0.0, |r| if x as f32 >= r[0] && x as f32 <= r[2] && y as f32 >= r[1] && y as f32 <= r[3] { 1.0 } else { 0.0 });
                let (gain, lift) = (WINDOW.0 + (SIDEBAR.0 - WINDOW.0) * side, WINDOW.1 + (SIDEBAR.1 - WINDOW.1) * side);
                let material = b.map(|c| {
                    let m = (to_srgb(c * gain) + lift).clamp(0.0, 1.0);
                    if layout.light { 1.0 - (1.0 - m) * 0.35 } else { m }
                });
                let inside = corner(x as f32 + 0.5, y as f32 + 0.5, (w, h), radius);
                let emit = material.map(|m| m * (1.0 - THROUGH) * inside);
                if x % DOWN == 0 && y % DOWN == 0 && x / DOWN < ww && y / DOWN < wh {
                    drawn[((y / DOWN) * ww + x / DOWN) as usize] = (inside, emit);
                }
                let through = inside * THROUGH + (1.0 - inside);
                over_black.extend(emit.iter().map(|e| (e * 255.0).round() as u8).chain([255]));
                over_grey.extend(emit.iter().map(|e| ((e + through).min(1.0) * 255.0).round() as u8).chain([255]));
            }
        }
        self.drawn = drawn;
        self.drawn_size = (ww, wh);
        Some(Backdrops { size: (w, h), over_black, over_grey })
    }
}

fn corner(x: f32, y: f32, size: (u32, u32), r: f32) -> f32 {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let d = ((x - x.clamp(r, w - r)).powi(2) + (y - y.clamp(r, h - r)).powi(2)).sqrt();
    (r + 0.5 - d).clamp(0.0, 1.0)
}

fn bilinear(img: &[[f32; 3]], w: u32, h: u32, x: f32, y: f32) -> [f32; 3] {
    let x = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as u32, y.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (x - x0 as f32, y - y0 as f32);
    let p = |x: u32, y: u32| img[(y * w + x) as usize];
    let mut c = [0.0; 3];
    for (k, v) in c.iter_mut().enumerate() {
        let top = p(x0, y0)[k] * (1.0 - tx) + p(x1, y0)[k] * tx;
        let bottom = p(x0, y1)[k] * (1.0 - tx) + p(x1, y1)[k] * tx;
        *v = top * (1.0 - ty) + bottom * ty;
    }
    c
}

/// Gaussian blur that ignores weight-0 pixels and fills them from around.
fn blur_filled(img: &[[f32; 3]], weight: &[f32], w: u32, h: u32, sigma: f32) -> Vec<[f32; 3]> {
    // Work at a further quarter: the blur is far wider than that.
    let f = 4u32;
    let (sw, sh) = ((w / f).max(1), (h / f).max(1));
    let mut small = vec![[0.0f32; 4]; (sw * sh) as usize];
    for y in 0..sh * f {
        for x in 0..sw * f {
            if x >= w || y >= h { continue; }
            let i = (y * w + x) as usize;
            let s = &mut small[((y / f) * sw + x / f) as usize];
            let wt = weight[i];
            for k in 0..3 { s[k] += img[i][k] * wt; }
            s[3] += wt;
        }
    }
    let radius = (sigma / f as f32 * 2.5).ceil() as i32;
    let kernel: Vec<f32> = (-radius..=radius).map(|d| (-(d * d) as f32 / (2.0 * (sigma / f as f32).powi(2))).exp()).collect();
    let pass = |src: &[[f32; 4]], horizontal: bool| -> Vec<[f32; 4]> {
        let mut out = vec![[0.0f32; 4]; src.len()];
        for y in 0..sh as i32 {
            for x in 0..sw as i32 {
                let mut acc = [0.0f32; 4];
                for (k, d) in (-radius..=radius).enumerate() {
                    let (sx, sy) = if horizontal { ((x + d).clamp(0, sw as i32 - 1), y) } else { (x, (y + d).clamp(0, sh as i32 - 1)) };
                    let v = src[(sy as u32 * sw + sx as u32) as usize];
                    for c in 0..4 { acc[c] += v[c] * kernel[k]; }
                }
                out[(y as u32 * sw + x as u32) as usize] = acc;
            }
        }
        out
    };
    let blurred = pass(&pass(&small, true), false);
    let filled: Vec<[f32; 3]> = blurred.iter().map(|v| if v[3] > 1e-4 { [v[0] / v[3], v[1] / v[3], v[2] / v[3]] } else { [0.0; 3] }).collect();
    // Back up to the reduced capture's size.
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            out.push(bilinear(&filled, sw, sh, x as f32 / f as f32, y as f32 / f as f32));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 1024;
    const H: u32 = 768;

    fn desktop() -> Vec<[u8; 3]> {
        (0..W * H).map(|i| {
            let (x, y) = (i % W, i / W);
            [(x * 255 / W) as u8, (y * 255 / H) as u8, (((x / 64 + y / 64) % 2) * 200) as u8]
        }).collect()
    }

    /// The screen as a compositor shows it: the window's premultiplied output over the desktop.
    fn composite(desktop: &[[u8; 3]], origin: (i32, i32), b: &Backdrops) -> Vec<u8> {
        let mut out = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let d = desktop[(y * W + x) as usize];
                let (wx, wy) = (x as i32 - origin.0, y as i32 - origin.1);
                let mut p = [d[0] as f32, d[1] as f32, d[2] as f32];
                if wx >= 0 && wy >= 0 && (wx as u32) < b.size.0 && (wy as u32) < b.size.1 {
                    let i = ((wy as u32 * b.size.0 + wx as u32) * 4) as usize;
                    for k in 0..3 {
                        let e = b.over_black[i + k] as f32;
                        let t = (b.over_grey[i + k] as f32 - e) / 255.0;
                        p[k] = e + t * p[k];
                    }
                }
                // Traffic lights, 7 px radius, centres 26 px in and 23 px apart.
                for (n, c) in [[255u8, 95, 87], [254, 188, 46], [40, 200, 64]].iter().enumerate() {
                    let (cx, cy) = (origin.0 + 26 + 23 * n as i32, origin.1 + 26);
                    if (x as i32 - cx).pow(2) + (y as i32 - cy).pow(2) <= 36 {
                        p = c.map(|v| v as f32);
                    }
                }
                out.extend([p[0].round() as u8, p[1].round() as u8, p[2].round() as u8, 255]);
            }
        }
        out
    }

    #[test]
    fn finds_the_window_and_recovers_the_desktop_behind_it() {
        let desk = desktop();
        let layout = Layout { size: (600, 400), scale: 1.0, covered: vec![[300.0, 150.0, 560.0, 300.0]], sidebar: None, light: false };
        let origin = (210, 140);
        let mut worker = Worker::default();
        // Before Draconis has drawn anything: the bare desktop with just the lights.
        let empty = Backdrops { size: (600, 400), over_black: vec![0; 600 * 400 * 4], over_grey: vec![255; 600 * 400 * 4] };
        let mut frame = composite(&desk, origin, &empty);
        let mut last = worker.update(&Screen::from_raw(&frame, W, H, 0, false), &layout).expect("first update");
        assert_eq!(worker.origin, Some(origin));
        // Ground truth: the material of the true desktop, from a worker that never sees the window.
        let truth = {
            let mut w = Worker { origin: Some(origin), bare: true, ..Default::default() };
            let bare: Vec<u8> = desk.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
            w.update(&Screen::from_raw(&bare, W, H, 0, false), &layout).unwrap()
        };
        for _ in 0..3 {
            frame = composite(&desk, origin, &last);
            last = worker.update(&Screen::from_raw(&frame, W, H, 0, false), &layout).expect("update");
            assert_eq!(worker.origin, Some(origin));
        }
        // Away from the covered card, the material matches the true desktop's closely.
        let mut worst = 0i32;
        for (x, y) in [(60u32, 200u32), (150, 330), (250, 80), (580, 60), (100, 380)] {
            let i = ((y * 600 + x) * 4) as usize;
            for k in 0..3 {
                worst = worst.max((last.over_black[i + k] as i32 - truth.over_black[i + k] as i32).abs());
            }
        }
        assert!(worst <= 12, "recovered material differs by {worst}/255");
    }
}
