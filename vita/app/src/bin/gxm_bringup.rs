//! GPU bring-up: the first frames Horizon draws through sceGxm.
//!
//! A textured, shaded cube spins over a slowly changing clear colour, locked to 30 FPS. Every
//! second a line of frame timing and VMEM use (tagged with what bounds it) goes to
//! `ux0:data/horizon-vita/gxm.log`. START exits. If sceGxm can't start (most often: no shipped or
//! cached shaders and no `ur0:data/libshacccg.suprx` to compile them), the reason is shown on screen.

#[cfg(target_os = "vita")]
fn main() {
    bringup::run();
}

#[cfg(not(target_os = "vita"))]
fn main() {
    eprintln!("gxm-bringup runs on the PS Vita only");
}

#[cfg(target_os = "vita")]
mod bringup {
    use horizon_vita::screen::{BAD, NOTE, Screen, WHITE};
    use horizon_vita_gxm::{
        AttributeFormat, Blend, Cull, DepthTest, Draw, Gpu, GpuConfig, GxmError, Pipeline,
        PipelineDesc, Program, Stage, Texture, VertexAttribute, VertexLayout,
    };
    use std::io::Write as _;
    use std::time::{Duration, Instant};
    use vitasdk_sys::*;

    const LOG_DIR: &str = "ux0:data/horizon-vita";
    const LOG_FILE: &str = "ux0:data/horizon-vita/gxm.log";

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Vertex {
        position: [f32; 3],
        uv: [f32; 2],
        color: [u8; 4],
    }

    const LAYOUT: VertexLayout = VertexLayout {
        stride: size_of::<Vertex>() as u16,
        attributes: &[
            VertexAttribute {
                name: c"aPosition",
                offset: 0,
                format: AttributeFormat::F32,
                components: 3,
            },
            VertexAttribute {
                name: c"aTexcoord",
                offset: 12,
                format: AttributeFormat::F32,
                components: 2,
            },
            VertexAttribute {
                name: c"aColor",
                offset: 20,
                format: AttributeFormat::U8Normalized,
                components: 4,
            },
        ],
    };

    /// A unit cube, counter-clockwise seen from outside, each face shaded like Minecraft's
    /// (top full, sides dimmer, bottom darkest).
    fn cube() -> (Vec<Vertex>, Vec<u16>) {
        // (normal axis corners, shade) per face: four corners in counter-clockwise order.
        let faces: [([[f32; 3]; 4], u8); 6] = [
            (
                [[-1., 1., 1.], [1., 1., 1.], [1., 1., -1.], [-1., 1., -1.]],
                255,
            ), // top
            (
                [
                    [-1., -1., -1.],
                    [1., -1., -1.],
                    [1., -1., 1.],
                    [-1., -1., 1.],
                ],
                128,
            ), // bottom
            (
                [[-1., -1., 1.], [1., -1., 1.], [1., 1., 1.], [-1., 1., 1.]],
                204,
            ), // front (+z)
            (
                [
                    [1., -1., -1.],
                    [-1., -1., -1.],
                    [-1., 1., -1.],
                    [1., 1., -1.],
                ],
                204,
            ), // back
            (
                [[1., -1., 1.], [1., -1., -1.], [1., 1., -1.], [1., 1., 1.]],
                153,
            ), // right
            (
                [
                    [-1., -1., -1.],
                    [-1., -1., 1.],
                    [-1., 1., 1.],
                    [-1., 1., -1.],
                ],
                153,
            ), // left
        ];
        let uvs = [[0., 1.], [1., 1.], [1., 0.], [0., 0.]];
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for (corners, shade) in faces {
            let base = vertices.len() as u16;
            for (corner, uv) in corners.iter().zip(uvs) {
                vertices.push(Vertex {
                    position: *corner,
                    uv,
                    color: [shade, shade, shade, 255],
                });
            }
            indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        (vertices, indices)
    }

    /// A grass-like 16 x 16 texture of two greens, scaled up to 64 x 64 texels.
    fn checker() -> Vec<u8> {
        let mut pixels = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let light = ((x / 4) ^ (y / 4)) & 1 == 0;
                pixels.extend(if light {
                    [106, 170, 64, 255]
                } else {
                    [84, 138, 50, 255]
                });
            }
        }
        pixels
    }

    /// Column-major 4 x 4 product `a * b`.
    fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
        let mut out = [0.0; 16];
        for column in 0..4 {
            for row in 0..4 {
                out[column * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[column * 4 + k]).sum();
            }
        }
        out
    }

    /// GL-style perspective (z from -1 at `near` to 1 at `far`), column-major.
    fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        let f = 1.0 / (fov_y / 2.0).tan();
        let mut m = [0.0; 16];
        m[0] = f / aspect;
        m[5] = f;
        m[10] = (far + near) / (near - far);
        m[11] = -1.0;
        m[14] = 2.0 * far * near / (near - far);
        m
    }

    fn model(angle: f32) -> [f32; 16] {
        let (sy, cy) = angle.sin_cos();
        let (sx, cx) = (angle * 0.6).sin_cos();
        // Rotation about y, then about x, then 4 units in front of the camera.
        let ry = [
            cy, 0., -sy, 0., 0., 1., 0., 0., sy, 0., cy, 0., 0., 0., 0., 1.,
        ];
        let rx = [
            1., 0., 0., 0., 0., cx, sx, 0., 0., -sx, cx, 0., 0., 0., 0., 1.,
        ];
        let translate = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., -4., 1.,
        ];
        mul(&translate, &mul(&rx, &ry))
    }

    fn log(line: &str) {
        let _ = std::fs::create_dir_all(LOG_DIR);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(LOG_FILE)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    fn start_pressed() -> bool {
        // SAFETY: an all-zero pad struct is valid; the call fills one sample of port 0.
        let mut pad: SceCtrlData = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        unsafe { sceCtrlPeekBufferPositive(0, &mut pad, 1) };
        pad.buttons & SCE_CTRL_START != 0
    }

    fn draw_loop() -> Result<(), GxmError> {
        let mut gpu = Gpu::new(GpuConfig::default())?;
        log(&format!(
            "GXM up: VMEM {} of {} bytes used after start-up",
            gpu.vram().used(),
            gpu.vram().size()
        ));
        let vertex = Program::load(
            &mut gpu,
            "textured_v",
            Stage::Vertex,
            include_str!("../../../gxm/shaders/textured_v.cg"),
        )?;
        let fragment = Program::load(
            &mut gpu,
            "textured_f",
            Stage::Fragment,
            include_str!("../../../gxm/shaders/textured_f.cg"),
        )?;
        let mut pipeline = Pipeline::new(
            &mut gpu,
            &PipelineDesc {
                vertex: &vertex,
                fragment: &fragment,
                layout: LAYOUT,
                blend: Blend::Opaque,
                depth: DepthTest::TestWrite,
                cull: Cull::Back,
            },
        )?;
        let texture = Texture::rgba8(&mut gpu, 64, 64, &checker())?;
        let (vertices, indices) = cube();
        let vertex_buffer = gpu.upload(&vertices)?;
        let index_buffer = gpu.upload(&indices)?;
        let projection = perspective(70f32.to_radians(), 960.0 / 544.0, 0.1, 100.0);

        let start = Instant::now();
        let mut last_log = Instant::now();
        while !start_pressed() {
            let t = start.elapsed().as_secs_f32();
            let mvp = mul(&projection, &model(t * 0.9));
            let sky = [0.47 + 0.1 * (t * 0.2).sin(), 0.65, 1.0, 1.0];
            let mut frame = gpu.begin_frame(sky)?;
            frame.draw(
                &mut pipeline,
                &Draw {
                    vertices: &vertex_buffer,
                    indices: &index_buffer,
                    index_count: indices.len() as u32,
                    textures: &[&texture],
                    vertex_uniforms: &[(c"uMvp", &mvp)],
                    fragment_uniforms: &[],
                },
            )?;
            frame.end()?;
            if last_log.elapsed() >= Duration::from_secs(1) {
                log(&gpu.take_stats_line());
                last_log = Instant::now();
            }
        }
        log("START pressed: exiting");
        Ok(())
    }

    pub fn run() {
        log("--- gxm-bringup start ---");
        if let Err(error) = draw_loop() {
            let text = error.to_string();
            log(&format!("[GPU] start-up failed: {text}"));
            if let Some(mut screen) = Screen::new() {
                screen.line("Horizon GPU bring-up could not start:", BAD);
                for line in text.lines() {
                    screen.line(line, WHITE);
                }
                screen.line(
                    "Details in ux0:data/horizon-vita/gxm.log. Press START to exit.",
                    NOTE,
                );
                while !start_pressed() {
                    // SAFETY: waits for the next vertical blank.
                    unsafe { sceDisplayWaitVblankStart() };
                }
            }
        }
        // SAFETY: ends this process.
        unsafe { sceKernelExitProcess(0) };
    }
}
