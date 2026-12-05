//! OpenGL point renderer, drawn inside egui through a paint callback. Each cell
//! is a point sprite shaded as a sphere, sized by perspective, coloured by
//! parity and state with the Java sketch's palette. Trail crumbs share the
//! shader, drawn smaller in one colour that darkens with age.

use std::sync::Arc;

use glow::HasContext;

use crate::sim::Frame;
use crate::trail::{Trail, TrailMode};

const VERT: &str = r#"
layout(location = 0) in vec4 a;   // x, y, z, state
uniform mat4 u_mvp;
uniform float u_scale;            // pixels per world unit at w = 1
uniform float u_size;             // sprite diameter in cells
uniform int u_trail;              // 1: a.w is the crumb's sample number
uniform float u_seq;              // newest sample number
uniform float u_span;             // samples covered by the trail
uniform vec3 u_tcolor;
out vec3 v_col;

const vec3 EVEN[11] = vec3[11](
    vec3(0.47, 0.20, 1.00), vec3(0.67, 0.20, 1.00), vec3(0.80, 0.40, 1.00), vec3(1.00, 0.40, 0.80),
    vec3(1.00, 0.60, 0.40), vec3(1.00, 1.00, 1.00), vec3(1.00, 0.00, 0.00), vec3(1.00, 0.38, 0.00),
    vec3(1.00, 1.00, 0.40), vec3(1.00, 0.60, 0.60), vec3(1.00, 0.60, 0.80));
const vec3 ODD[11] = vec3[11](
    vec3(0.13, 0.87, 0.67), vec3(0.00, 0.80, 0.60), vec3(0.40, 1.00, 0.20), vec3(0.00, 0.78, 0.51),
    vec3(0.00, 1.00, 0.08), vec3(1.00, 1.00, 1.00), vec3(0.00, 0.00, 1.00), vec3(0.29, 0.43, 0.75),
    vec3(0.20, 0.40, 1.00), vec3(0.00, 0.20, 0.80), vec3(0.06, 0.33, 0.87));

void main() {
    vec4 p = u_mvp * vec4(a.xyz, 1.0);
    gl_Position = p;
    gl_PointSize = clamp(u_size * u_scale / p.w, 1.5, 128.0);
    if (u_trail == 1) {
        float age = clamp((u_seq - a.w) / u_span, 0.0, 1.0);
        v_col = u_tcolor * (1.0 - 0.75 * age);
        return;
    }
    int s = clamp(int(a.w) + 5, 0, 10);
    bool even = mod(a.x + a.y + a.z, 2.0) < 0.5;
    v_col = even ? EVEN[s] : ODD[s];
}
"#;

const FRAG: &str = r#"
in vec3 v_col;
out vec4 o;
void main() {
    vec2 d = gl_PointCoord * 2.0 - 1.0;
    float r2 = dot(d, d);
    if (r2 > 1.0) discard;
    vec3 n = vec3(d.x, -d.y, sqrt(1.0 - r2));
    float l = 0.35 + 0.65 * max(dot(n, normalize(vec3(0.4, 0.6, 0.7))), 0.0);
    o = vec4(v_col * l, 1.0);
}
"#;

pub struct Renderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    uploaded_seq: u64,
    count: i32,
    trail: TrailGpu,
}

/// GPU copy of the trail ring, same slot layout as `Trail::buf`.
struct TrailGpu {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    capacity: usize,
    epoch: u64,
    uploaded: u64,
    count: i32,
}

impl TrailGpu {
    unsafe fn sync(&mut self, gl: &glow::Context, t: &Trail) {
        let cap = t.settings.capacity.max(1);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        if t.settings.epoch != self.epoch || cap != self.capacity {
            gl.buffer_data_size(glow::ARRAY_BUFFER, (cap * 16) as i32, glow::DYNAMIC_DRAW);
            (self.epoch, self.capacity, self.uploaded) = (t.settings.epoch, cap, 0);
        }
        let bytes = |a: usize, b: usize| std::slice::from_raw_parts(t.buf[a..b].as_ptr() as *const u8, (b - a) * 16);
        if t.total > self.uploaded {
            if t.total - self.uploaded >= t.buf.len() as u64 {
                gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytes(0, t.buf.len()));
            } else {
                let start = (self.uploaded % cap as u64) as usize;
                let end = (t.total % cap as u64) as usize;
                if start < end {
                    gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, (start * 16) as i32, bytes(start, end));
                } else {
                    gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, (start * 16) as i32, bytes(start, t.buf.len()));
                    gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytes(0, end));
                }
            }
            self.uploaded = t.total;
        }
        self.count = t.buf.len() as i32;
    }
}

pub struct DrawParams {
    pub mvp: [f32; 16],
    /// Pixels per world unit at w = 1, before the viewport scale.
    pub focal: f32,
    pub size: f32,
    pub background: [f32; 3],
}

impl Renderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let version = if cfg!(target_os = "macos") { "#version 330 core\n" } else { "#version 330\n" };
            let program = gl.create_program()?;
            let mut shaders = vec![];
            for (kind, src) in [(glow::VERTEX_SHADER, VERT), (glow::FRAGMENT_SHADER, FRAG)] {
                let sh = gl.create_shader(kind)?;
                gl.shader_source(sh, &format!("{version}{src}"));
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    return Err(gl.get_shader_info_log(sh));
                }
                gl.attach_shader(program, sh);
                shaders.push(sh);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            for sh in shaders {
                gl.detach_shader(program, sh);
                gl.delete_shader(sh);
            }
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 4, glow::SHORT, false, 8, 0);
            let tvao = gl.create_vertex_array()?;
            let tvbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(tvao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(tvbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, 16, 0);
            gl.bind_vertex_array(None);
            let trail = TrailGpu { vao: tvao, vbo: tvbo, capacity: 0, epoch: u64::MAX, uploaded: 0, count: 0 };
            Ok(Self { program, vao, vbo, uploaded_seq: 0, count: 0, trail })
        }
    }

    pub fn paint(
        &mut self,
        gl: &glow::Context,
        frame: Option<&Arc<Frame>>,
        trail: &std::sync::Mutex<Trail>,
        p: &DrawParams,
        viewport_h_px: f32,
    ) {
        unsafe {
            gl.clear_color(p.background[0], p.background[1], p.background[2], 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            let Some(frame) = frame else { return };
            gl.bind_vertex_array(Some(self.vao));
            if frame.seq != self.uploaded_seq {
                let bytes = std::slice::from_raw_parts(frame.points.as_ptr() as *const u8, frame.points.len() * 8);
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
                self.uploaded_seq = frame.seq;
                self.count = frame.points.len() as i32;
            }
            gl.use_program(Some(self.program));
            gl.uniform_matrix_4_f32_slice(gl.get_uniform_location(self.program, "u_mvp").as_ref(), false, &p.mvp);
            gl.uniform_1_f32(gl.get_uniform_location(self.program, "u_scale").as_ref(), p.focal * viewport_h_px);
            let loc = |n: &str| gl.get_uniform_location(self.program, n);
            gl.uniform_1_f32(loc("u_size").as_ref(), p.size);
            gl.uniform_1_i32(loc("u_trail").as_ref(), 0);
            gl.enable(glow::PROGRAM_POINT_SIZE);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
            gl.draw_arrays(glow::POINTS, 0, self.count);

            let t = trail.lock().unwrap();
            if t.settings.mode != TrailMode::Off {
                gl.bind_vertex_array(Some(self.trail.vao));
                self.trail.sync(gl, &t);
                let color = if t.settings.mode == TrailMode::EveryCell { [0.0, 0.86, 0.86] } else { [0.1, 1.0, 0.1] };
                let size = if t.settings.mode == TrailMode::EveryCell { p.size * 0.6 } else { p.size * 1.6 };
                gl.uniform_1_i32(loc("u_trail").as_ref(), 1);
                gl.uniform_1_f32(loc("u_seq").as_ref(), t.seq as f32);
                gl.uniform_1_f32(loc("u_span").as_ref(), t.span());
                gl.uniform_3_f32(loc("u_tcolor").as_ref(), color[0], color[1], color[2]);
                gl.uniform_1_f32(loc("u_size").as_ref(), size);
                drop(t);
                gl.draw_arrays(glow::POINTS, 0, self.trail.count);
            }
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::BLEND);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_vertex_array(self.trail.vao);
            gl.delete_buffer(self.trail.vbo);
        }
    }
}
