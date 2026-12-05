//! salt-view: watch a Busy Box lattice evolve on the GPU.
//!
//! The engine runs on its own thread as fast as it can (or at a set speed); the
//! window shows samples of the state at a set rate and skips the rest.
//!
//!   salt-view [--engine metal-packed] [--size 256] [--seed rule5] [--density 0.02] [--rng 1] [--run]
//!
//!   --trail cells|com [--trail-points N] [--every-phase]   start with trails on
//!   --speed PHASES_PER_SEC                                limit the simulation speed
//!   --shot FILE.png [--shot-after SECONDS]                save one window image and quit
//!
//! Space run/pause, N one phase, C one 6-phase cycle, T reverse time, R reset,
//! L cycle trails (off / every cell / centre of mass), P save the window as
//! salt-<clock>.png.
//! Drag to orbit, right-drag to pan, scroll to zoom.

mod png;
mod render;
mod sim;
mod trail;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use eframe::egui;
use glam::{Mat4, Vec3};
use salt_gpu::{engine_names, phase_params, Dims};

use render::{DrawParams, Renderer};
use sim::{Cmd, Setup, Sim};
use trail::TrailMode;

const SEEDS: [(&str, &str); 6] = [
    ("rule5", "Rule5: 32 chains"),
    ("rule2", "Rule2: one chain"),
    ("rule1", "Rule1: short chain"),
    ("lattice", "Rule base lattice"),
    ("random", "random gas (+1)"),
    ("random2", "random gas (±1)"),
];

fn main() -> eframe::Result<()> {
    let setup = setup_from_args();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1400.0, 900.0]).with_title("salt-view: Busy Box on the GPU"),
        depth_buffer: 24,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("salt-view", options, Box::new(move |cc| Ok(Box::new(App::new(cc, setup)?))))
}

fn setup_from_args() -> Setup {
    let mut opts = HashMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        if k == "--run" || k == "--every-phase" {
            continue;
        }
        opts.insert(k.trim_start_matches("--").to_string(), it.next().unwrap_or_default());
    }
    let get = |k: &str, d: &str| opts.get(k).cloned().unwrap_or_else(|| d.to_string());
    let n: u32 = get("size", "256").parse().unwrap_or(256);
    let dim = |k: &str| get(k, &n.to_string()).parse().unwrap_or(n);
    Setup {
        engine: get("engine", salt_gpu::default_engine()),
        dims: Dims::new(dim("nx"), dim("ny"), dim("nz")),
        seed: get("seed", "rule5"),
        density: get("density", "0.02").parse().unwrap_or(0.02),
        rng: get("rng", "1").parse().unwrap_or(1),
    }
}

struct Camera {
    yaw: f32,
    pitch: f32,
    dist: f32,
    target: Vec3,
}

impl Camera {
    fn fit(dims: Dims) -> Self {
        let span = dims.x.max(dims.y).max(dims.z) as f32;
        Self { yaw: 0.6, pitch: 0.45, dist: span * 1.9, target: Vec3::ZERO }
    }
    fn eye(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        self.target + self.dist * Vec3::new(cp * sy, sp, cp * cy)
    }
    fn mvp(&self, aspect: f32, span: f32) -> Mat4 {
        let near = (self.dist * 0.01).max(0.1);
        let far = self.dist + span * 4.0;
        let proj = Mat4::perspective_rh_gl(FOV, aspect, near, far);
        // y points down in the Java sketch's screen space; flip so +y is up.
        proj * Mat4::look_at_rh(self.eye(), self.target, Vec3::Y) * Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0))
    }
}

const FOV: f32 = 0.785;

struct App {
    sim: Sim,
    renderer: Arc<Mutex<Renderer>>,
    cam: Camera,
    setup: Setup,
    // display controls, mirrored into the sim with Cmd
    max_speed: bool,
    speed: f64,
    hz: f64,
    max_points: usize,
    point_size: f32,
    show_box: bool,
    trail_mode: TrailMode,
    trail_points: usize,
    every_phase: bool,
    /// Pending screenshot path, and the scripted one from --shot.
    shot_path: Option<String>,
    scripted_shot: Option<(String, std::time::Instant)>,
    status: String,
}

fn arg(name: &str) -> Option<String> {
    let mut it = std::env::args();
    while let Some(a) = it.next() {
        if a == name {
            return it.next();
        }
    }
    None
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, setup: Setup) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let gl = cc.gl.as_ref().ok_or("salt-view needs the OpenGL (glow) backend")?;
        let renderer = Renderer::new(gl)?;
        let ctx = cc.egui_ctx.clone();
        let sim = Sim::start(setup.clone(), move || ctx.request_repaint());
        let flag = |f: &str| std::env::args().any(|a| a == f);
        let trail_mode = match arg("--trail").as_deref() {
            Some("cells") => TrailMode::EveryCell,
            Some("com") => TrailMode::CenterOfMass,
            _ => TrailMode::Off,
        };
        let trail_points = arg("--trail-points").and_then(|v| v.parse().ok()).unwrap_or(200_000);
        let speed: Option<f64> = arg("--speed").and_then(|v| v.parse().ok());
        sim.send(Cmd::Trail(trail_mode, trail_points));
        sim.send(Cmd::EveryPhase(flag("--every-phase")));
        sim.send(Cmd::Speed(speed));
        if flag("--run") {
            sim.send(Cmd::Run(true));
        }
        Ok(Self {
            sim,
            renderer: Arc::new(Mutex::new(renderer)),
            cam: Camera::fit(setup.dims),
            setup,
            max_speed: speed.is_none(),
            speed: speed.unwrap_or(60.0),
            hz: 30.0,
            max_points: 2_000_000,
            point_size: 0.9,
            show_box: true,
            trail_mode,
            trail_points,
            every_phase: flag("--every-phase"),
            shot_path: None,
            scripted_shot: arg("--shot").map(|p| {
                let secs: f64 = arg("--shot-after").and_then(|v| v.parse().ok()).unwrap_or(3.0);
                (p, std::time::Instant::now() + std::time::Duration::from_secs_f64(secs))
            }),
            status: String::new(),
        })
    }

    fn reset(&mut self) {
        let refit = self.sim.shared.frame.lock().unwrap().as_ref().map(|f| f.dims) != Some(self.setup.dims);
        if refit {
            self.cam = Camera::fit(self.setup.dims);
        }
        self.sim.send(Cmd::Reset(self.setup.clone()));
    }

    fn set_trail(&mut self, mode: TrailMode) {
        self.trail_mode = mode;
        self.sim.send(Cmd::Trail(mode, self.trail_points));
    }

    fn request_shot(&mut self, ctx: &egui::Context, path: Option<String>) {
        let clock = self.sim.shared.stats.lock().unwrap().clock;
        self.shot_path = Some(path.unwrap_or_else(|| format!("salt-{clock:08}.png")));
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
    }

    /// Write a screenshot event, if one arrived, to the pending path.
    fn save_shot(&mut self, ctx: &egui::Context) {
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let (Some(image), Some(path)) = (image, self.shot_path.take()) else { return };
        let [w, h] = image.size;
        let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
        self.status = match std::fs::write(&path, png::encode_rgba(w as u32, h as u32, &rgba)) {
            Ok(()) => format!("saved {path}"),
            Err(e) => format!("could not save {path}: {e}"),
        };
        if self.scripted_shot.as_ref().is_some_and(|(p, _)| *p == path) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn keys(&mut self, ctx: &egui::Context, running: bool) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let pressed = |k| ctx.input(|i| i.key_pressed(k));
        if pressed(egui::Key::Space) {
            self.sim.send(Cmd::Run(!running));
        }
        if pressed(egui::Key::N) {
            self.sim.send(Cmd::Step(1));
        }
        if pressed(egui::Key::C) {
            self.sim.send(Cmd::Step(6));
        }
        if pressed(egui::Key::T) {
            self.sim.send(Cmd::Reverse);
        }
        if pressed(egui::Key::R) {
            self.reset();
        }
        if pressed(egui::Key::L) {
            self.set_trail(self.trail_mode.next());
        }
        if pressed(egui::Key::P) {
            self.request_shot(ctx, None);
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, st: &sim::Stats, frame: Option<&Arc<sim::Frame>>) {
        ui.heading("Busy Box / SALT");
        ui.label(&st.engine);
        if let Some(e) = &st.error {
            ui.colored_label(egui::Color32::LIGHT_RED, e);
        }
        ui.separator();

        let p = phase_params(st.clock as i32);
        let plane = ["X", "Y", "Z"];
        egui::Grid::new("stats").num_columns(2).striped(true).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.monospace(v);
                ui.end_row();
            };
            row("clock", format!("{}  (cycle {})", st.clock, st.clock.div_euclid(6)));
            row(
                "phase",
                format!("{}  {} {}{}", st.clock.rem_euclid(6), ["even", "odd"][p.active_parity as usize], plane[p.u as usize], plane[p.v as usize]),
            );
            row("state", format!("{} {}", if st.running { "running" } else { "paused" }, if st.forward { "forward" } else { "BACKWARD" }));
            row("speed", format!("{} phases/s", si(st.phases_per_sec)));
            row("GPU", format!("{:.3} ms/phase", st.ms_per_phase));
            if let Some(f) = frame {
                let d = f.dims;
                row("lattice", format!("{}×{}×{}", d.x, d.y, d.z));
                row("cell rate", format!("{} cells/s", si(st.phases_per_sec * (d.x as f64 * d.y as f64 * d.z as f64))));
                row("population", format!("{}", f.population));
                row(
                    "drawn",
                    if f.stride > 1 { format!("{} (1 in {})", f.points.len(), f.stride) } else { format!("{}", f.points.len()) },
                );
                row("shown clock", format!("{}", f.clock));
            }
            row("samples", format!("{:.1}/s, {:.1} ms each", st.samples_per_sec, st.extract_ms));
        });
        ui.separator();

        ui.horizontal(|ui| {
            if ui.button(if st.running { "⏸ Pause" } else { "▶ Run" }).clicked() {
                self.sim.send(Cmd::Run(!st.running));
            }
            if ui.button("Phase").on_hover_text("N").clicked() {
                self.sim.send(Cmd::Step(1));
            }
            if ui.button("Cycle").on_hover_text("C: 6 phases").clicked() {
                self.sim.send(Cmd::Step(6));
            }
            if ui.button("⟲ Reverse").on_hover_text("T").clicked() {
                self.sim.send(Cmd::Reverse);
            }
        });
        if ui.checkbox(&mut self.max_speed, "As fast as the engine goes").changed() {
            self.sim.send(Cmd::Speed((!self.max_speed).then_some(self.speed)));
        }
        ui.add_enabled_ui(!self.max_speed, |ui| {
            let r = ui.add(egui::Slider::new(&mut self.speed, 1.0..=1_000_000.0).logarithmic(true).text("phases/s"));
            if r.changed() {
                self.sim.send(Cmd::Speed(Some(self.speed)));
            }
        });
        if ui.add(egui::Slider::new(&mut self.hz, 1.0..=120.0).logarithmic(true).text("samples/s")).changed() {
            self.sim.send(Cmd::SampleHz(self.hz));
        }
        ui.separator();

        ui.label("Display");
        ui.add(egui::Slider::new(&mut self.point_size, 0.2..=3.0).text("cell size"));
        let mut mp = self.max_points as f64;
        if ui.add(egui::Slider::new(&mut mp, 10_000.0..=20_000_000.0).logarithmic(true).text("max points")).changed() {
            self.max_points = mp as usize;
            self.sim.send(Cmd::MaxPoints(self.max_points));
        }
        ui.checkbox(&mut self.show_box, "lattice box");
        ui.separator();

        ui.label("Trails (L)");
        ui.horizontal(|ui| {
            for m in [TrailMode::Off, TrailMode::EveryCell, TrailMode::CenterOfMass] {
                if ui.selectable_label(self.trail_mode == m, m.label()).clicked() {
                    self.set_trail(m);
                }
            }
        });
        let mut tp = self.trail_points as f64;
        let r = ui.add(egui::Slider::new(&mut tp, 1_000.0..=10_000_000.0).logarithmic(true).text("trail points"));
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            self.trail_points = tp as usize;
            self.set_trail(self.trail_mode);
        } else if r.changed() {
            self.trail_points = tp as usize;
        }
        let r = ui.checkbox(&mut self.every_phase, "crumb every phase").on_hover_text(
            "Sample after every phase instead of at the sample rate, so the trail misses no phase. Caps the simulation to the speed of sampling.",
        );
        if r.changed() {
            self.sim.send(Cmd::EveryPhase(self.every_phase));
        }
        {
            let t = self.sim.shared.trail.lock().unwrap();
            if t.settings.mode != TrailMode::Off {
                ui.small(format!("{} crumbs from {} samples", t.buf.len(), t.seq));
            }
        }
        if ui.button("Clear trail").clicked() {
            self.sim.send(Cmd::ClearTrail);
        }
        ui.separator();

        ui.label("Setup (applies on Reset)");
        egui::ComboBox::from_label("engine").selected_text(&self.setup.engine).show_ui(ui, |ui| {
            for n in engine_names() {
                ui.selectable_value(&mut self.setup.engine, n.to_string(), n);
            }
        });
        let seed_label = SEEDS.iter().find(|s| s.0 == self.setup.seed).map_or(self.setup.seed.as_str(), |s| s.1);
        egui::ComboBox::from_label("seed").selected_text(seed_label).show_ui(ui, |ui| {
            for (k, label) in SEEDS {
                ui.selectable_value(&mut self.setup.seed, k.to_string(), label);
            }
        });
        let (mut x, mut y, mut z) = (self.setup.dims.x, self.setup.dims.y, self.setup.dims.z);
        ui.horizontal(|ui| {
            ui.label("size");
            ui.add(egui::DragValue::new(&mut x).range(64..=4096).speed(64));
            ui.add(egui::DragValue::new(&mut y).range(8..=4096).speed(8));
            ui.add(egui::DragValue::new(&mut z).range(8..=4096).speed(8));
        });
        // Packed engines need nx % 64 == 0; every side even.
        let even = |v: u32| v & !1;
        self.setup.dims = Dims::new((x / 64).max(1) * 64, even(y).max(8), even(z).max(8));
        if self.setup.seed.starts_with("random") {
            ui.add(egui::Slider::new(&mut self.setup.density, 0.0001..=0.5).logarithmic(true).text("density"));
            ui.add(egui::DragValue::new(&mut self.setup.rng).prefix("rng "));
        }
        if ui.button("Reset (R)").clicked() {
            self.reset();
        }
        ui.separator();
        if ui.button("Save image (P)").clicked() {
            self.request_shot(ui.ctx(), None);
        }
        if !self.status.is_empty() {
            ui.small(&self.status);
        }
        ui.separator();
        ui.small("Space run/pause · N phase · C cycle · T reverse · R reset · L trails · P save\nDrag orbit · right-drag pan · scroll zoom");
    }

    fn view(&mut self, ui: &mut egui::Ui, frame: Option<Arc<sim::Frame>>) {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        if resp.dragged_by(egui::PointerButton::Primary) {
            let d = resp.drag_delta();
            self.cam.yaw -= d.x * 0.008;
            self.cam.pitch = (self.cam.pitch + d.y * 0.008).clamp(-1.55, 1.55);
        }
        if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) {
            let d = resp.drag_delta();
            let k = self.cam.dist / rect.height() * 0.83;
            let fwd = (self.cam.target - self.cam.eye()).normalize();
            let right = fwd.cross(Vec3::Y).normalize();
            let up = right.cross(fwd);
            self.cam.target += (-d.x * right + d.y * up) * k;
        }
        if resp.hovered() {
            let s = ui.input(|i| i.smooth_scroll_delta.y);
            self.cam.dist = (self.cam.dist * (-s * 0.002).exp()).clamp(4.0, 50_000.0);
        }

        let dims = frame.as_ref().map_or(self.setup.dims, |f| f.dims);
        let span = dims.x.max(dims.y).max(dims.z) as f32;
        let mvp = self.cam.mvp(rect.width() / rect.height().max(1.0), span);
        let params = DrawParams {
            mvp: mvp.to_cols_array(),
            focal: 0.5 / (FOV / 2.0).tan(),
            size: self.point_size,
            background: [0.07, 0.08, 0.10],
        };
        let renderer = self.renderer.clone();
        let shared = self.sim.shared.clone();
        let cb = egui_glow::CallbackFn::new(move |info, painter| {
            let h = info.viewport_in_pixels().height_px as f32;
            renderer.lock().unwrap().paint(painter.gl(), frame.as_ref(), &shared.trail, &params, h);
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });

        if self.show_box {
            draw_box(ui.painter(), rect, mvp, dims);
        }
    }
}

/// Outline of the torus (cells -L/2+1 ..= L/2) in screen space.
fn draw_box(painter: &egui::Painter, rect: egui::Rect, mvp: Mat4, d: Dims) {
    let lo = |n: u32| -(n as f32) / 2.0 + 0.5;
    let hi = |n: u32| n as f32 / 2.0 + 0.5;
    let corner = |i: usize| {
        Vec3::new(
            if i & 1 == 0 { lo(d.x) } else { hi(d.x) },
            if i & 2 == 0 { lo(d.y) } else { hi(d.y) },
            if i & 4 == 0 { lo(d.z) } else { hi(d.z) },
        )
    };
    let project = |v: Vec3| {
        let c = mvp * v.extend(1.0);
        (c.w > 0.0).then(|| {
            let n = c.truncate() / c.w;
            egui::pos2(rect.center().x + n.x * rect.width() / 2.0, rect.center().y - n.y * rect.height() / 2.0)
        })
    };
    let stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(160, 170, 190, 90));
    for a in 0..8 {
        for bit in [1, 2, 4] {
            let b = a | bit;
            if b != a {
                if let (Some(p), Some(q)) = (project(corner(a)), project(corner(b))) {
                    painter.line_segment([p, q], stroke);
                }
            }
        }
    }
}

/// 1234567 -> "1.23 M".
fn si(v: f64) -> String {
    let (d, u) = match v {
        v if v >= 1e12 => (1e12, "T"),
        v if v >= 1e9 => (1e9, "G"),
        v if v >= 1e6 => (1e6, "M"),
        v if v >= 1e3 => (1e3, "k"),
        _ => (1.0, ""),
    };
    format!("{:.2} {u}", v / d)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.save_shot(ctx);
        if let Some((path, at)) = self.scripted_shot.clone() {
            if std::time::Instant::now() >= at && self.shot_path.is_none() {
                self.request_shot(ctx, Some(path));
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        let st = self.sim.shared.stats.lock().unwrap().clone();
        let frame = self.sim.shared.frame.lock().unwrap().clone();
        self.keys(ctx, st.running);
        egui::SidePanel::left("controls").resizable(false).exact_width(330.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.side_panel(ui, &st, frame.as_ref()));
        });
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| self.view(ui, frame));
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some(gl) = gl {
            self.renderer.lock().unwrap().destroy(gl);
        }
    }
}
