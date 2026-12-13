//! Asks the desktop to blur what's behind the window, like the macOS window
//! material. Wayland: ext-background-effect-v1 (GNOME 51+, KWin) on its own
//! connection to winit's display, else KDE's blur through winit. X11: KWin's
//! `_KDE_NET_WM_BLUR_BEHIND_REGION`. The compositor draws the blur; Draconis
//! only says where.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

pub struct Blur {
    #[cfg(target_os = "linux")]
    wayland: Option<wayland::Effect>,
}

impl Blur {
    /// Blur behind the whole window; `true` when the desktop said it can.
    pub fn request(window: &Window) -> (Self, bool) {
        let mut blur = Self {
            #[cfg(target_os = "linux")]
            wayland: None,
        };
        let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else { return (blur, false) };
        let size = window.inner_size().to_logical::<i32>(window.scale_factor());
        let blurred = match (display.as_raw(), handle.as_raw()) {
            #[cfg(target_os = "linux")]
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                match wayland::Effect::new(d.display.as_ptr(), w.surface.as_ptr(), (size.width, size.height)) {
                    Some(effect) => {
                        blur.wayland = Some(effect);
                        true
                    }
                    None => {
                        window.set_blur(true);
                        kde_wayland_blur_available()
                    }
                }
            }
            #[cfg(target_os = "linux")]
            (RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_), RawWindowHandle::Xlib(w)) => x11::request(w.window as u32),
            #[cfg(target_os = "linux")]
            (RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_), RawWindowHandle::Xcb(w)) => x11::request(w.window.get()),
            _ => false,
        };
        (blur, blurred)
    }

    /// Keep the region the size of the window.
    pub fn resize(&mut self, window: &Window) {
        #[cfg(target_os = "linux")]
        if let Some(effect) = &mut self.wayland {
            let size = window.inner_size().to_logical::<i32>(window.scale_factor());
            effect.set_region((size.width, size.height));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = window;
    }
}

/// KWin advertises its own blur through winit; there's no reply to wait for, so trust the session.
#[cfg(target_os = "linux")]
fn kde_wayland_blur_available() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains("KDE"))
}

#[cfg(target_os = "linux")]
mod wayland {
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::protocol::{wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_surface::WlSurface};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::ext::background_effect::v1::client::{
        ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
        ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
    };

    #[derive(Default)]
    struct State {
        compositor: Option<WlCompositor>,
        manager: Option<ExtBackgroundEffectManagerV1>,
        can_blur: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = event {
                match interface.as_str() {
                    "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                    "ext_background_effect_manager_v1" => state.manager = Some(registry.bind(name, 1, qh, ())),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
        fn event(state: &mut Self, _: &ExtBackgroundEffectManagerV1, event: ext_background_effect_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event {
                state.can_blur = flags.into_result().is_ok_and(|f| f.contains(ext_background_effect_manager_v1::Capability::Blur));
            }
        }
    }

    delegate_noop!(State: ignore WlCompositor);
    delegate_noop!(State: ignore WlRegion);
    delegate_noop!(State: ignore WlSurface);
    delegate_noop!(State: ignore ExtBackgroundEffectSurfaceV1);

    pub struct Effect {
        connection: Connection,
        queue: EventQueue<State>,
        state: State,
        effect: ExtBackgroundEffectSurfaceV1,
    }

    impl Effect {
        /// `display` and `surface` are winit's `wl_display` and `wl_surface`.
        pub fn new(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, size: (i32, i32)) -> Option<Self> {
            // SAFETY: winit owns the display and surface and outlives this window's Effect.
            let backend = unsafe { Backend::from_foreign_display(display.cast()) };
            let connection = Connection::from_backend(backend);
            let mut queue = connection.new_event_queue();
            let qh = queue.handle();
            connection.display().get_registry(&qh, ());
            let mut state = State::default();
            queue.roundtrip(&mut state).ok()?;
            queue.roundtrip(&mut state).ok()?;
            let manager = state.manager.clone()?;
            if !state.can_blur {
                return None;
            }
            // SAFETY: the pointer is a live wl_surface owned by winit.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
            let surface = WlSurface::from_id(&connection, id).ok()?;
            let effect = manager.get_background_effect(&surface, &qh, ());
            let mut this = Self { connection, queue, state, effect };
            this.set_region(size);
            Some(this)
        }

        /// The region applies on winit's next commit (the next frame).
        pub fn set_region(&mut self, size: (i32, i32)) {
            let Some(compositor) = &self.state.compositor else { return };
            let qh = self.queue.handle();
            let region = compositor.create_region(&qh, ());
            region.add(0, 0, size.0, size.1);
            self.effect.set_blur_region(Some(&region));
            region.destroy();
            let _ = self.connection.flush();
        }
    }

    impl Drop for Effect {
        fn drop(&mut self) {
            self.effect.destroy();
            let _ = self.connection.flush();
        }
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    /// KWin blurs behind windows that carry `_KDE_NET_WM_BLUR_BEHIND_REGION`
    /// (empty = the whole window) when it lists the atom in `_NET_SUPPORTED`.
    pub fn request(window: u32) -> bool {
        let Ok((conn, screen)) = x11rb::connect(None) else { return false };
        let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
        let (Some(blur), Some(supported)) = (atom("_KDE_NET_WM_BLUR_BEHIND_REGION"), atom("_NET_SUPPORTED")) else { return false };
        let root = conn.setup().roots[screen].root;
        let listed = conn.get_property(false, root, supported, AtomEnum::ATOM, 0, 4096).ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|mut v| v.any(|a| a == blur)))
            .unwrap_or(false);
        if !listed {
            return false;
        }
        let ok = conn.change_property32(PropMode::REPLACE, window, blur, AtomEnum::CARDINAL, &[]).is_ok();
        let _ = conn.flush();
        ok
    }
}
