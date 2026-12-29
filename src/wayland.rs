use crate::config::{self, Config, Theme};
use crate::engine::providers::ProviderManifest;
use crate::engine::{SearchEngine, hyprland, windows};
use crate::renderer::{GlassUniform, GpuRenderer};
use crate::ui::{CANVAS_H, CANVAS_W, GLASS_TOP_PAD, SpotlightUi};
use libglass::{GlassRegion, GlassSurface, Material};
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Event as ChannelEvent};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_xdg_shell, delegate_xdg_window, registry_handlers,
};
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::process::Command;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Instant;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

fn glass_region_from_uniform(g: &GlassUniform) -> GlassRegion {
    let is_light = g.is_light > 0.5;
    // Semicircular stadium capsule (n=2.0) when collapsed, Apple continuous corner when expanded
    let expand_t = ((g.glass_size[1] - 64.0) / (140.0 - 64.0)).clamp(0.0, 1.0);
    let shape_n = if expand_t < 0.05 { 2.0 } else { 2.32 };
    let tint = if is_light {
        g.tint
    } else {
        [0.0, 0.0, 0.0, g.tint[3]]
    };
    GlassRegion::preset(Material::Hud, is_light)
        .with_window_size(g.canvas_size[0], g.canvas_size[1])
        .with_rect(g.glass_pos[0], g.glass_pos[1], g.glass_size[0], g.glass_size[1])
        .with_radius(g.radius)
        .with_shape_n(shape_n)
        .with_opacity(g.opacity)
        .with_scale(g.scale)
        .with_tint(tint)
}

#[derive(Debug)]
pub enum IpcCmd {
    Toggle,
    Show(Option<String>),
    Hide,
    Quit,
    RegisterProvider(ProviderManifest),
    UnregisterProvider(String),
    ReloadProviders,
    ReloadApps,
}

#[derive(Debug)]
enum UiWakeup {
    RefreshSearch,
    AppsReloaded,
    Redraw,
    ActionDone { toast: Option<String>, refresh: bool },
}

struct ActiveWindow {
    xdg_window: Window,
    wgpu_surface: wgpu::Surface<'static>,
    configured: bool,
    frame_pending: bool,
    phys_w: u32,
    phys_h: u32,
    scale: i32,
    last_frame: Instant,
    last_input_rect: [i32; 4],
}

struct AppState {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor_state: CompositorState,
    xdg_shell: XdgShell,
    qh: QueueHandle<Self>,
    conn: Connection,
    loop_handle: LoopHandle<'static, Self>,

    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    modifiers: Modifiers,

    renderer: GpuRenderer,
    engine: SearchEngine,
    wake_tx: channel::Sender<UiWakeup>,
    ui: SpotlightUi,

    window: Option<ActiveWindow>,
    glass_shm: Option<GlassSurface>,
    needs_draw: bool,
    daemon_mode: bool,
    should_exit: bool,
}

impl AppState {
    fn focused_monitor_geometry(&self) -> (i32, i32, i32, i32, i32) {
        // Query Hyprland for exact focused monitor logical rect + scale (fast & exact)
        if let Some(val) = hyprland::query::<serde_json::Value>("monitors")
            && let Some(arr) = val.as_array()
        {
            let mon = arr
                .iter()
                .find(|m| m.get("focused").and_then(|v| v.as_bool()) == Some(true))
                .or_else(|| arr.first());
            if let Some(m) = mon {
                let x = m.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = m.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let pw = m.get("width").and_then(|v| v.as_f64()).unwrap_or(1920.0);
                let ph = m.get("height").and_then(|v| v.as_f64()).unwrap_or(1080.0);
                let scale = m.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0).max(1.0);
                let lw = (pw / scale).round() as i32;
                let lh = (ph / scale).round() as i32;
                return (x, y, lw, lh, scale.round().max(1.0) as i32);
            }
        }
        // Fallback to first wl_output
        for out in self.output_state.outputs() {
            if let Some(info) = self.output_state.info(&out) {
                let (w, h) = info.logical_size.unwrap_or((1920, 1080));
                let (x, y) = info.logical_position.unwrap_or((0, 0));
                let scale = info.scale_factor.max(1);
                return (x, y, w, h, scale);
            }
        }
        (0, 0, 1920, 1080, 1)
    }

    fn show(&mut self, initial_query: Option<String>, preserve_state: bool) {
        if self.window.is_some() {
            if self.ui.closing {
                self.ui.closing = false;
                self.ui.open_progress.stiffness = 480.0;
                self.ui.open_progress.damping = 29.0;
                self.ui.open_progress.set_target(1.0);
            }
            if let Some(q) = initial_query {
                self.ui.clear_query(&mut self.engine);
                if !q.is_empty() {
                    self.ui.insert_text(&q, &mut self.engine);
                }
            }
            self.request_redraw();
            return;
        }

        let tx = self.wake_tx.clone();
        self.engine.windows = windows::watch(move || {
            let _ = tx.send(UiWakeup::RefreshSearch);
        });
        let (mx, my, mw, mh, scale) = self.focused_monitor_geometry();
        let canvas_w = CANVAS_W as i32;
        let canvas_h = CANVAS_H as i32;
        let top_margin = ((mh as f32 * 0.16) - GLASS_TOP_PAD).round().max(0.0) as i32;
        let left_x = mx + (mw - canvas_w) / 2;
        let top_y = my + top_margin;

        let use_plugin = self.glass_shm.as_ref().is_some_and(|s| s.is_plugin_alive());

        // 1. Only capture a static grim backdrop if the real-time Hyprland compositor plugin
        //    is not loaded; with the plugin active, open latency drops to ~0ms!
        if !use_plugin
            && let Some((bw, bh, rgba)) =
                capture_backdrop_ppm(left_x, top_y, canvas_w, canvas_h, scale)
        {
            self.renderer.upload_backdrop_rgba(bw, bh, &rgba);
        }

        // 2. Refresh stale apps/files & theme, then prepare UI state (preserving query/selection on toggle)
        if self.engine.refresh_if_stale() {
            self.ui.icon_loader.invalidate_desktop_caches();
        }
        let theme = Theme::load_omarchy();
        self.renderer.dpi_scale = scale as f32;
        self.renderer.text.set_dpi_scale(scale as f32);
        if let Some(q) = initial_query {
            self.ui.reset_for_open(theme, &mut self.engine);
            if !q.is_empty() {
                self.ui.insert_text(&q, &mut self.engine);
            }
        } else {
            self.ui
                .prepare_for_open(theme, &mut self.engine, preserve_state);
        }

        // 3. Create Wayland floating xdg-toplevel surface (app_id = "spotlight-rs").
        //    Unlike wlr-layer-shell on Hyprland, an xdg-toplevel immediately receives keyboard
        //    focus on open regardless of cursor position while STILL letting pointer scrolling,
        //    clicking, and keyboard input reach windows behind Spotlight!
        let wl_surface = self.compositor_state.create_surface(&self.qh);
        wl_surface.set_buffer_scale(scale);

        let cur_w = self.ui.glass_w.value.max(crate::ui::GLASS_BASE_W);
        let cur_h = self.ui.glass_h.value.max(crate::ui::PILL_H);
        let init_x = ((CANVAS_W - cur_w) * 0.5).floor() as i32;
        let init_y = GLASS_TOP_PAD.floor() as i32;
        let init_w = cur_w.ceil() as i32;
        let init_h = cur_h.ceil() as i32;
        if let Ok(region) = Region::new(&self.compositor_state) {
            region.add(init_x, init_y, init_w, init_h);
            wl_surface.set_input_region(Some(region.wl_region()));
        }

        let xdg_window =
            self.xdg_shell
                .create_window(wl_surface, WindowDecorations::None, &self.qh);
        xdg_window.set_app_id("spotlight-rs");
        xdg_window.set_title("Spotlight");
        xdg_window.set_min_size(Some((canvas_w as u32, canvas_h as u32)));
        xdg_window.set_max_size(Some((canvas_w as u32, canvas_h as u32)));
        xdg_window.commit();

        // 4. Create wgpu::Surface bound to this wl_surface
        let raw_display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(self.conn.backend().display_ptr() as *mut _).expect("display ptr"),
        ));
        let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(xdg_window.wl_surface().id().as_ptr() as *mut _).expect("surface ptr"),
        ));
        let wgpu_surface = unsafe {
            self.renderer
                .instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle,
                    raw_window_handle,
                })
        }
        .expect("create wgpu surface");

        let phys_w = (canvas_w * scale) as u32;
        let phys_h = (canvas_h * scale) as u32;
        configure_surface(&wgpu_surface, &self.renderer, phys_w, phys_h);

        self.window = Some(ActiveWindow {
            xdg_window,
            wgpu_surface,
            configured: false,
            frame_pending: false,
            phys_w,
            phys_h,
            scale,
            last_frame: Instant::now(),
            last_input_rect: [init_x, init_y, init_w, init_h],
        });
    }

    fn sync_input_region(&mut self, rect: [f32; 4]) {
        let Some(win) = self.window.as_mut() else {
            return;
        };
        let r = [
            rect[0].floor() as i32,
            rect[1].floor() as i32,
            rect[2].ceil().max(1.0) as i32,
            rect[3].ceil().max(1.0) as i32,
        ];
        if win.last_input_rect == r {
            return;
        }
        if let Ok(region) = Region::new(&self.compositor_state) {
            region.add(r[0], r[1], r[2], r[3]);
            win.xdg_window
                .wl_surface()
                .set_input_region(Some(region.wl_region()));
            win.last_input_rect = r;
        }
    }

    fn destroy_window(&mut self) {
        self.engine.windows = windows::Snapshot::default();
        if let Some(shm) = &self.glass_shm {
            shm.set_inactive();
        }
        self.window = None;
        let _ = self.conn.flush();
        if !self.daemon_mode {
            self.should_exit = true;
        }
    }

    fn toggle(&mut self) {
        if self.window.is_some() && !self.ui.closing {
            self.ui.begin_close();
            self.request_redraw();
        } else {
            self.show(None, true);
        }
    }

    fn request_redraw(&mut self) {
        if let Some(win) = self.window.as_mut()
            && win.configured
            && !win.frame_pending
        {
            win.frame_pending = true;
            let surf = win.xdg_window.wl_surface();
            surf.frame(&self.qh, surf.clone());
            surf.commit();
        }
    }

    fn draw_frame(&mut self) {
        let Some(win) = self.window.as_mut() else {
            return;
        };
        if !win.configured {
            return;
        }

        let now = Instant::now();
        let dt = now.duration_since(win.last_frame).as_secs_f32().clamp(0.0005, 0.05);
        win.last_frame = now;

        let needs_more = self.ui.tick(dt);
        if self.ui.is_fully_closed() {
            self.destroy_window();
            return;
        }

        let draw_list = self.ui.build_draw_list(&mut self.renderer);
        let glass_rect = self.ui.last_glass_rect;
        self.sync_input_region(glass_rect);

        let use_plugin = self.glass_shm.as_ref().is_some_and(|s| s.is_plugin_alive());
        if use_plugin && let Some(shm) = &self.glass_shm {
            let region = glass_region_from_uniform(&draw_list.glass);
            shm.update(&region);
        }

        let Some(win) = self.window.as_mut() else {
            return;
        };
        let frame = match win.wgpu_surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                configure_surface(&win.wgpu_surface, &self.renderer, win.phys_w, win.phys_h);
                match win.wgpu_surface.get_current_texture() {
                    Ok(f) => f,
                    Err(_) => return,
                }
            }
            Err(_) => return,
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.renderer
            .render_to_view(&view, &draw_list, true, !use_plugin);

        // Request next frame callback BEFORE present so Wayland schedules at monitor refresh rate (240 Hz!)
        if needs_more {
            win.frame_pending = true;
            let surf = win.xdg_window.wl_surface();
            surf.frame(&self.qh, surf.clone());
        } else {
            win.frame_pending = false;
        }
        frame.present();
    }

    fn handle_key_input(&mut self, event: KeyEvent) {
        if self.window.is_none() || self.ui.closing {
            return;
        }
        let ctrl = self.modifiers.ctrl || self.modifiers.logo;
        let alt = self.modifiers.alt;
        let shift = self.modifiers.shift;

        match event.keysym {
            Keysym::Escape => {
                let _ = self.ui.handle_escape(&mut self.engine);
            }
            Keysym::Return | Keysym::KP_Enter => {
                let _ = self.ui.activate_selected(&mut self.engine, ctrl);
            }
            Keysym::BackSpace => {
                if self.modifiers.logo {
                    self.ui.clear_query(&mut self.engine);
                } else {
                    self.ui.handle_backspace(ctrl || alt, &mut self.engine);
                }
            }
            Keysym::Delete => {
                self.ui.handle_delete(&mut self.engine);
            }
            Keysym::Up => {
                self.ui.move_selection(-1);
            }
            Keysym::Down => {
                self.ui.move_selection(1);
            }
            Keysym::Page_Up => {
                self.ui.move_selection(-5);
            }
            Keysym::Page_Down => {
                self.ui.move_selection(5);
            }
            Keysym::Left => {
                if self.modifiers.logo {
                    self.ui.move_cursor_home(shift);
                } else {
                    self.ui.move_cursor_left(shift, ctrl || alt);
                }
            }
            Keysym::Right => {
                if self.modifiers.logo {
                    self.ui.move_cursor_end(shift);
                } else {
                    self.ui.move_cursor_right(shift, ctrl || alt);
                }
            }
            Keysym::Home => {
                self.ui.move_cursor_home(shift);
            }
            Keysym::End => {
                self.ui.move_cursor_end(shift);
            }
            Keysym::Tab => {
                self.ui.cycle_category(shift, &mut self.engine);
            }
            Keysym::ISO_Left_Tab => {
                self.ui.cycle_category(true, &mut self.engine);
            }
            Keysym::space if ctrl => {
                self.ui.toggle_quick_look();
            }
            Keysym::a | Keysym::A if ctrl => {
                self.ui.select_all();
            }
            Keysym::x | Keysym::X if ctrl => {
                self.ui.cut_selection(&mut self.engine);
            }
            Keysym::p | Keysym::P if ctrl => {
                self.ui.move_selection(-1);
            }
            Keysym::n | Keysym::N if ctrl => {
                self.ui.move_selection(1);
            }
            Keysym::u | Keysym::U if ctrl => {
                self.ui.clear_query(&mut self.engine);
            }
            Keysym::c | Keysym::C if ctrl => {
                self.ui.copy_selected(&self.engine);
            }
            Keysym::v | Keysym::V if ctrl => {
                if let Ok(out) = Command::new("wl-paste").args(["--no-newline"]).output()
                    && out.status.success()
                {
                    let pasted = String::from_utf8_lossy(&out.stdout).to_string();
                    self.ui.insert_text(&pasted, &mut self.engine);
                }
            }
            Keysym::_1 if alt => self.ui.set_category_index(0, &mut self.engine),
            Keysym::_2 if alt => self.ui.set_category_index(1, &mut self.engine),
            Keysym::_3 if alt => self.ui.set_category_index(2, &mut self.engine),
            Keysym::_4 if alt => self.ui.set_category_index(3, &mut self.engine),
            Keysym::_5 if alt => self.ui.set_category_index(4, &mut self.engine),
            Keysym::_6 if alt => self.ui.set_category_index(5, &mut self.engine),
            Keysym::_7 if alt => self.ui.set_category_index(6, &mut self.engine),
            Keysym::_8 if alt => self.ui.set_category_index(7, &mut self.engine),
            Keysym::_9 if alt => self.ui.set_category_index(8, &mut self.engine),
            _ => {
                if !ctrl
                    && !alt
                    && let Some(utf8) = event.utf8.as_deref()
                    && !utf8.is_empty()
                {
                    self.ui.insert_text(utf8, &mut self.engine);
                }
            }
        }
        self.request_redraw();
    }
}

fn configure_surface(surface: &wgpu::Surface<'_>, renderer: &GpuRenderer, phys_w: u32, phys_h: u32) {
    let caps = surface.get_capabilities(&renderer.adapter);
    let alpha_mode = [
        wgpu::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied,
        wgpu::CompositeAlphaMode::Auto,
        wgpu::CompositeAlphaMode::Opaque,
    ]
    .into_iter()
    .find(|m| caps.alpha_modes.contains(m))
    .unwrap_or(wgpu::CompositeAlphaMode::Opaque);
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        caps.present_modes
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::Fifo)
    };
    let format = if caps.formats.contains(&renderer.format) {
        renderer.format
    } else {
        caps.formats.first().copied().unwrap_or(renderer.format)
    };
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: phys_w.max(1),
        height: phys_h.max(1),
        present_mode,
        alpha_mode,
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&renderer.device, &config);
}

/// Fast native-scale region capture via `grim -t ppm -s <scale>` (zero CPU downsampling -> ~3x faster & full Retina clarity!).
pub fn capture_backdrop_ppm(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: i32,
) -> Option<(u32, u32, Vec<u8>)> {
    let geom = format!("{},{} {}x{}", x.max(0), y.max(0), w.max(2), h.max(2));
    let scale_str = scale.clamp(1, 3).to_string();
    let out = Command::new("grim")
        .args(["-t", "ppm", "-s", &scale_str, "-g", &geom, "-"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_ppm_to_rgba(&out.stdout)
}

fn parse_ppm_to_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // P6\n<width> <height>\n<maxval>\n<RGB bytes>
    if !data.starts_with(b"P6") {
        return None;
    }
    let mut i = 2usize;
    let mut nums = [0u32; 3];
    let mut count = 0usize;
    while count < 3 && i < data.len() {
        while i < data.len() && data[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < data.len() && data[i] == b'#' {
            while i < data.len() && data[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < data.len() && data[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        nums[count] = std::str::from_utf8(&data[start..i]).ok()?.parse().ok()?;
        count += 1;
    }
    if count < 3 || i >= data.len() {
        return None;
    }
    // Skip single whitespace byte after maxval
    i += 1;
    let (w, h) = (nums[0], nums[1]);
    let rgb = &data[i..];
    let expected = (w as usize) * (h as usize) * 3;
    if rgb.len() < expected {
        return None;
    }
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgb[..expected].chunks_exact(3) {
        rgba.push(px[0]);
        rgba.push(px[1]);
        rgba.push(px[2]);
        rgba.push(255);
    }
    Some((w, h, rgba))
}

pub fn run(daemon_mode: bool, initial_query: Option<String>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland connect failed: {e}"))?;
    let (globals, event_queue) =
        registry_queue_init(&conn).map_err(|e| format!("Wayland registry failed: {e}"))?;
    let qh = event_queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let xdg_shell = XdgShell::bind(&globals, &qh).map_err(|e| format!("xdg_wm_base: {e}"))?;
    let registry_state = RegistryState::new(&globals);
    let seat_state = SeatState::new(&globals, &qh);
    let output_state = OutputState::new(&globals, &qh);

    let cfg = Config::load();
    let theme = Theme::load_omarchy();
    let renderer = GpuRenderer::new(2.0)?;
    let engine = SearchEngine::new(cfg);
    let mut ui = SpotlightUi::new(theme);

    let (wake_tx, wake_rx) = channel::channel::<UiWakeup>();
    {
        let tx = wake_tx.clone();
        engine.providers.set_wakeup_callback(Arc::new(move || {
            let _ = tx.send(UiWakeup::RefreshSearch);
        }));
    }
    {
        let tx = wake_tx.clone();
        ui.icon_loader.set_wakeup_callback(Arc::new(move || {
            let _ = tx.send(UiWakeup::Redraw);
        }));
    }
    {
        let tx = wake_tx.clone();
        engine.set_action_done_callback(Arc::new(move |toast, refresh| {
            let _ = tx.send(UiWakeup::ActionDone { toast, refresh });
        }));
    }
    {
        let tx = wake_tx.clone();
        engine.set_apps_changed_callback(Arc::new(move || {
            let _ = tx.send(UiWakeup::AppsReloaded);
        }));
    }

    let mut event_loop: EventLoop<'static, AppState> =
        EventLoop::try_new().map_err(|e| format!("calloop init failed: {e}"))?;
    let loop_handle = event_loop.handle();

    let mut state = AppState {
        registry_state,
        seat_state,
        output_state,
        compositor_state,
        xdg_shell,
        qh,
        conn: conn.clone(),
        loop_handle: loop_handle.clone(),
        keyboard: None,
        pointer: None,
        modifiers: Modifiers::default(),
        renderer,
        engine,
        wake_tx,
        ui,
        window: None,
        glass_shm: GlassSurface::open(1),
        needs_draw: false,
        daemon_mode,
        should_exit: false,
    };

    WaylandSource::new(conn, event_queue)
        .insert(loop_handle.clone())
        .map_err(|e| format!("WaylandSource insert failed: {e}"))?;

    loop_handle
        .insert_source(wake_rx, |evt, _, state| {
            if let ChannelEvent::Msg(msg) = evt {
                match msg {
                    UiWakeup::RefreshSearch => {
                        if state.window.is_some() && !state.ui.closing {
                            state.ui.refresh_search(&mut state.engine);
                            state.request_redraw();
                        }
                    }
                    UiWakeup::AppsReloaded => {
                        state.ui.icon_loader.invalidate_desktop_caches();
                        if state.window.is_some() && !state.ui.closing {
                            state.ui.refresh_search(&mut state.engine);
                            state.request_redraw();
                        }
                    }
                    UiWakeup::Redraw => {
                        if state.window.is_some() {
                            state.request_redraw();
                        }
                    }
                    UiWakeup::ActionDone { toast, refresh } => {
                        if state.window.is_some() {
                            if let Some(t) = toast {
                                state.ui.show_toast(t);
                            }
                            if refresh && !state.ui.closing {
                                state.ui.refresh_search(&mut state.engine);
                            }
                            state.request_redraw();
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("Wakeup source insert failed: {e}"))?;

    // Set up IPC Unix socket for instant `spotlight --toggle`
    if daemon_mode {
        let sock_path = config::runtime_socket_path();
        let _ = std::fs::remove_file(&sock_path);
        let listener =
            UnixListener::bind(&sock_path).map_err(|e| format!("IPC bind {:?}: {e}", sock_path))?;
        let (tx, rx) = channel::channel::<IpcCmd>();

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let cmd = line.trim();
                    let msg = if cmd == "toggle" {
                        IpcCmd::Toggle
                    } else if cmd == "hide" {
                        IpcCmd::Hide
                    } else if cmd == "quit" {
                        IpcCmd::Quit
                    } else if cmd == "reload-providers" {
                        IpcCmd::ReloadProviders
                    } else if cmd == "reload-apps" {
                        IpcCmd::ReloadApps
                    } else if let Some(json) = cmd.strip_prefix("register-provider ") {
                        match serde_json::from_str::<ProviderManifest>(json.trim()) {
                            Ok(m) => IpcCmd::RegisterProvider(m),
                            Err(e) => {
                                eprintln!("spotlight: invalid register-provider JSON: {e}");
                                continue;
                            }
                        }
                    } else if let Some(id) = cmd.strip_prefix("unregister-provider ") {
                        IpcCmd::UnregisterProvider(id.trim().to_string())
                    } else if let Some(q) = cmd.strip_prefix("show ") {
                        IpcCmd::Show(Some(q.to_string()))
                    } else if cmd == "show" {
                        IpcCmd::Show(None)
                    } else {
                        continue;
                    };
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
            }
        });

        loop_handle
            .insert_source(rx, |evt, _, state| {
                if let ChannelEvent::Msg(cmd) = evt {
                    match cmd {
                        IpcCmd::Toggle => state.toggle(),
                        IpcCmd::Show(q) => state.show(q, false),
                        IpcCmd::Hide => {
                            if state.window.is_some() {
                                state.ui.begin_close();
                                state.request_redraw();
                            }
                        }
                        IpcCmd::Quit => {
                            state.should_exit = true;
                        }
                        IpcCmd::RegisterProvider(m) => {
                            state.engine.providers.register_dynamic(m);
                            if state.window.is_some() && !state.ui.closing {
                                state.ui.refresh_search(&mut state.engine);
                                state.request_redraw();
                            }
                        }
                        IpcCmd::UnregisterProvider(id) => {
                            state.engine.providers.unregister_dynamic(&id);
                            if state.window.is_some() && !state.ui.closing {
                                state.ui.refresh_search(&mut state.engine);
                                state.request_redraw();
                            }
                        }
                        IpcCmd::ReloadProviders => {
                            state.engine.providers.reload_manifests();
                            if state.window.is_some() && !state.ui.closing {
                                state.ui.refresh_search(&mut state.engine);
                                state.request_redraw();
                            }
                        }
                        IpcCmd::ReloadApps => {
                            state.engine.reload_apps();
                            state.ui.icon_loader.invalidate_desktop_caches();
                            if state.window.is_some() && !state.ui.closing {
                                state.ui.refresh_search(&mut state.engine);
                                state.request_redraw();
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("IPC source insert failed: {e}"))?;
    } else {
        state.show(initial_query, false);
    }

    while !state.should_exit {
        event_loop
            .dispatch(None, &mut state)
            .map_err(|e| format!("EventLoop dispatch failed: {e}"))?;
        if state.needs_draw {
            state.needs_draw = false;
            state.draw_frame();
        }
    }

    if daemon_mode {
        let _ = std::fs::remove_file(config::runtime_socket_path());
    }
    Ok(())
}

// =============================================================================
// SCTK Trait Implementations
// =============================================================================

impl CompositorHandler for AppState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if let Some(win) = self.window.as_mut()
            && win.xdg_window.wl_surface() == surface
        {
            let s = new_factor.max(1);
            if s != win.scale {
                win.scale = s;
                surface.set_buffer_scale(s);
                win.phys_w = (CANVAS_W as i32 * s) as u32;
                win.phys_h = (CANVAS_H as i32 * s) as u32;
                self.renderer.dpi_scale = s as f32;
                self.renderer.text.set_dpi_scale(s as f32);
                configure_surface(&win.wgpu_surface, &self.renderer, win.phys_w, win.phys_h);
            }
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if let Some(win) = self.window.as_mut() {
            win.frame_pending = false;
        }
        self.needs_draw = true;
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for AppState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for AppState {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        self.destroy_window();
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        _configure: WindowConfigure,
        _serial: u32,
    ) {
        if let Some(win) = self.window.as_mut() {
            win.configured = true;
            win.last_frame = Instant::now();
        }
        self.needs_draw = true;
    }
}

impl SeatHandler for AppState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self
                .seat_state
                .get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(|state, _kbd, event| {
                        state.handle_key_input(event);
                    }),
                )
                .ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(kb) = self.keyboard.take()
        {
            kb.release();
        }
        if capability == Capability::Pointer
            && let Some(pt) = self.pointer.take()
        {
            pt.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for AppState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.handle_key_input(event);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for AppState {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        if self.window.is_none() || self.ui.closing {
            return;
        }
        let mut dirty = false;
        for ev in events {
            let (x, y) = (ev.position.0 as f32, ev.position.1 as f32);
            match ev.kind {
                PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                    self.ui.handle_pointer_move(x, y);
                    dirty = true;
                }
                PointerEventKind::Press { button: 272, .. } => {
                    let _ = self.ui.handle_pointer_click(x, y, &mut self.engine);
                    dirty = true;
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let dy = if vertical.discrete != 0 {
                        vertical.discrete as f32
                    } else {
                        vertical.absolute as f32 / 15.0
                    };
                    if dy.abs() > 0.001 {
                        self.ui.handle_scroll(dy);
                        dirty = true;
                    }
                }
                _ => {}
            }
        }
        if dirty {
            self.request_redraw();
        }
    }
}

impl ProvidesRegistryState for AppState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(AppState);
delegate_output!(AppState);
delegate_seat!(AppState);
delegate_keyboard!(AppState);
delegate_pointer!(AppState);
delegate_xdg_shell!(AppState);
delegate_xdg_window!(AppState);
delegate_registry!(AppState);
