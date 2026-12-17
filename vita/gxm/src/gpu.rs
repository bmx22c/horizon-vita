//! sceGxm start-up and the frame loop.
//!
//! The order follows the system's requirements (and vitaGL's long-tested sequence): initialize
//! sceGxm with a display queue, create the context on VMEM ring buffers, the render target, the
//! display buffers with their sync objects, the depth buffer, then the shader patcher. Each frame is
//! one scene; ending it queues the buffer for display, and the display queue's callback flips it
//! at the second vertical blank, which locks the game to 30 FPS whatever the frame took.

use crate::mem::{GpuAlloc, VramHeap};
use crate::{GxmError, check};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use vitasdk_sys::*;

pub const DISPLAY_WIDTH: u32 = 960;
pub const DISPLAY_HEIGHT: u32 = 544;
/// The display buffer's row length in pixels (a multiple of 64, as the display requires).
pub const DISPLAY_STRIDE: u32 = 960;
/// Buffers in flight: one shown, one queued, one drawn into. A frame that runs long then delays
/// the next flip by one vertical blank instead of stalling the CPU.
pub const DISPLAY_BUFFERS: usize = 3;
/// Vertical blanks per frame: 2 of the 59.94 Hz screen is 29.97 FPS.
pub const VBLANKS_PER_FRAME: u32 = 2;
/// The frame budget at that rate.
pub const FRAME_BUDGET: Duration = Duration::from_micros(33_367);

/// What the display queue passes to its callback: the buffer to show.
#[repr(C)]
struct DisplayData {
    address: *mut c_void,
}

/// Runs on sceGxm's display thread once the GPU has finished a frame: shows it, then waits for
/// the second vertical blank so frames are paced at 30 FPS.
extern "C" fn display_queue_callback(data: *const c_void) {
    // SAFETY: sceGxm hands back the `DisplayData` given to `sceGxmDisplayQueueAddEntry`.
    let data = unsafe { &*data.cast::<DisplayData>() };
    let frame = SceDisplayFrameBuf {
        size: size_of::<SceDisplayFrameBuf>() as u32,
        base: data.address,
        pitch: DISPLAY_STRIDE,
        pixelformat: SCE_DISPLAY_PIXELFORMAT_A8B8G8R8,
        width: DISPLAY_WIDTH,
        height: DISPLAY_HEIGHT,
    };
    // SAFETY: the address is a display buffer this process allocated, mapped and finished drawing.
    unsafe {
        sceDisplaySetFrameBuf(&frame, SCE_DISPLAY_SETBUF_NEXTFRAME);
        sceDisplayWaitVblankStartMulti(VBLANKS_PER_FRAME);
    }
}

extern "C" fn patcher_host_alloc(_user: *mut c_void, size: u32) -> *mut c_void {
    // SAFETY: plain malloc for the patcher's bookkeeping, freed by `patcher_host_free`.
    unsafe { malloc(size as usize) }
}

extern "C" fn patcher_host_free(_user: *mut c_void, mem: *mut c_void) {
    // SAFETY: `mem` came from `patcher_host_alloc`.
    unsafe { free(mem) }
}

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

/// Sizes of the GPU's working memory; the defaults are the system's own.
#[derive(Clone, Copy, Debug)]
pub struct GpuConfig {
    /// The whole VMEM heap: display, depth, rings, shaders, textures and vertex data.
    pub vram_bytes: u32,
    /// The parameter buffer (binned geometry of one scene), in main RAM, managed by sceGxm.
    pub parameter_buffer_bytes: u32,
}

impl Default for GpuConfig {
    fn default() -> Self {
        Self {
            // The console has 110 MiB of CDRAM free for a game (2026-11-26 probe); the menu atlas
            // alone takes 64, and the terrain draws from what is left.
            vram_bytes: 110 * 1024 * 1024,
            parameter_buffer_bytes: SCE_GXM_DEFAULT_PARAMETER_BUFFER_SIZE,
        }
    }
}

struct DisplayBuffer {
    memory: GpuAlloc,
    surface: SceGxmColorSurface,
    sync: *mut SceGxmSyncObject,
}

/// Frame timing for the logs. A frame's interval (one frame shown to the next) splits into the
/// time the CPU waited on the GPU or the display (in `sceGxmBeginScene` and
/// `sceGxmDisplayQueueAddEntry`) and everything else, which is work: the game's update and drawing.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub frames: u32,
    /// Work: interval less the waits.
    pub cpu_total: Duration,
    pub cpu_max: Duration,
    pub wait_total: Duration,
    pub interval_total: Duration,
    pub interval_max: Duration,
}

impl FrameStats {
    /// One log line, tagged with what bounds the frame as the port's logs are.
    pub fn line(&self, vram: &VramHeap) -> String {
        let n = self.frames.max(1);
        let cpu = self.cpu_total / n;
        let interval = self.interval_total / n;
        let fps = if interval.is_zero() {
            0.0
        } else {
            1.0 / interval.as_secs_f64()
        };
        let wait = self.wait_total / n;
        let late = interval > FRAME_BUDGET + Duration::from_millis(2);
        let bound = if !late {
            "[on budget] 30 FPS held"
        } else if cpu > FRAME_BUDGET {
            "[CPU-bound] the frame's work (update and drawing) takes longer than 33.4 ms"
        } else {
            "[GPU-bound] the work fit in 33.4 ms but the frame was late: the GPU (fill rate or shader cost) was"
        };
        format!(
            "{bound}: {fps:.1} FPS, work {:.1} ms avg / {:.1} ms max, waiting {:.1} ms avg, frame {:.1} ms avg / {:.1} ms max, VMEM {:.1}/{:.1} MiB (peak {:.1})",
            cpu.as_secs_f64() * 1e3,
            self.cpu_max.as_secs_f64() * 1e3,
            wait.as_secs_f64() * 1e3,
            interval.as_secs_f64() * 1e3,
            self.interval_max.as_secs_f64() * 1e3,
            mib(vram.used()),
            mib(vram.size()),
            mib(vram.peak()),
        )
    }
}

fn mib(bytes: u32) -> f64 {
    f64::from(bytes) / (1024.0 * 1024.0)
}

/// The GPU: owns sceGxm's context, the display buffers, the VMEM heap and the shader patcher.
pub struct Gpu {
    pub(crate) context: *mut SceGxmContext,
    pub(crate) patcher: *mut SceGxmShaderPatcher,
    render_target: *mut SceGxmRenderTarget,
    display: Vec<DisplayBuffer>,
    depth: SceGxmDepthStencilSurface,
    depth_memory: GpuAlloc,
    stencil_memory: GpuAlloc,
    rings: Vec<GpuAlloc>,
    context_host: Vec<u8>,
    vertex_usse: GpuAlloc,
    fragment_usse: GpuAlloc,
    patcher_buffer: GpuAlloc,
    context_usse: GpuAlloc,
    pub(crate) vram: VramHeap,
    back: usize,
    front: usize,
    frame_index: u64,
    /// Allocations freed while a frame in flight may still read them, with the frame they wait for.
    retired: VecDeque<(u64, GpuAlloc)>,
    /// This frame's wait so far: time `sceGxmBeginScene` blocked.
    frame_wait: Duration,
    last_shown: Option<Instant>,
    pub stats: FrameStats,
    pub(crate) clear: Option<crate::pipeline::ClearPipeline>,
    /// Legacy Gamma's power while it is on ([`Gpu::set_gamma`]).
    gamma_power: Option<f32>,
    /// Its pass, made the first time it is turned on and kept from then.
    gamma: Option<crate::gamma::GammaPass>,
    /// Why the pass couldn't be made (memory, shaders): frames stay as they are.
    gamma_error: Option<String>,
    /// The pass found no room in VMEM: tried again each frame, and the terrain makes way for it
    /// ([`Gpu::gamma_waiting`]).
    gamma_short: bool,
    /// The power the frame being built ends with, when it draws off-screen.
    gamma_frame: Option<f32>,
}

impl Gpu {
    pub fn new(config: GpuConfig) -> Result<Self, GxmError> {
        let params = SceGxmInitializeParams {
            flags: 0,
            displayQueueMaxPendingCount: (DISPLAY_BUFFERS - 1) as u32,
            displayQueueCallback: Some(display_queue_callback),
            displayQueueCallbackDataSize: size_of::<DisplayData>() as u32,
            parameterBufferSize: config.parameter_buffer_bytes,
        };
        // SAFETY: called once per process, before any other sceGxm call.
        check("sceGxmInitialize", unsafe { sceGxmInitialize(&params) })?;

        // 96 MiB, which every console and Vita3K have given, when the larger block is refused (the
        // overlay's "VMEM ... of N MiB" line says which it got).
        let mut vram =
            VramHeap::new(config.vram_bytes).or_else(|_| VramHeap::new(96 * 1024 * 1024))?;

        // Context: its ring buffers in VMEM, its fragment USSE ring mapped as USSE code memory.
        let vdm = vram.alloc(SCE_GXM_DEFAULT_VDM_RING_BUFFER_SIZE, 4096)?;
        let vertex = vram.alloc(SCE_GXM_DEFAULT_VERTEX_RING_BUFFER_SIZE, 4096)?;
        let fragment = vram.alloc(SCE_GXM_DEFAULT_FRAGMENT_RING_BUFFER_SIZE, 4096)?;
        let context_usse = vram.alloc(SCE_GXM_DEFAULT_FRAGMENT_USSE_RING_BUFFER_SIZE, 4096)?;
        let mut context_usse_offset = 0;
        // SAFETY: maps a range of the already GPU-mapped heap as fragment USSE memory.
        check("sceGxmMapFragmentUsseMemory(context)", unsafe {
            sceGxmMapFragmentUsseMemory(
                context_usse.ptr.cast(),
                context_usse.size,
                &mut context_usse_offset,
            )
        })?;
        let mut context_host = vec![0u8; SCE_GXM_MINIMUM_CONTEXT_HOST_MEM_SIZE as usize];
        let context_params = SceGxmContextParams {
            hostMem: context_host.as_mut_ptr().cast(),
            hostMemSize: context_host.len() as u32,
            vdmRingBufferMem: vdm.ptr.cast(),
            vdmRingBufferMemSize: vdm.size,
            vertexRingBufferMem: vertex.ptr.cast(),
            vertexRingBufferMemSize: vertex.size,
            fragmentRingBufferMem: fragment.ptr.cast(),
            fragmentRingBufferMemSize: fragment.size,
            fragmentUsseRingBufferMem: context_usse.ptr.cast(),
            fragmentUsseRingBufferMemSize: context_usse.size,
            fragmentUsseRingBufferOffset: context_usse_offset,
        };
        let mut context = std::ptr::null_mut();
        // SAFETY: all memory named in the parameters lives as long as the `Gpu`.
        check("sceGxmCreateContext", unsafe {
            sceGxmCreateContext(&context_params, &mut context)
        })?;

        // The render target: one scene per frame, no multisampling (fill rate is the scarce
        // resource; the shader-aliasing filter goes in the fragment shaders instead).
        let target_params = SceGxmRenderTargetParams {
            flags: 0,
            width: DISPLAY_WIDTH as u16,
            height: DISPLAY_HEIGHT as u16,
            // Two with Legacy Gamma: the frame off-screen, then the pass into the display buffer.
            scenesPerFrame: 2,
            multisampleMode: SCE_GXM_MULTISAMPLE_NONE as u16,
            multisampleLocations: 0,
            driverMemBlock: -1,
        };
        let mut render_target = std::ptr::null_mut();
        // SAFETY: plain parameters; the target is destroyed in `Drop`.
        check("sceGxmCreateRenderTarget", unsafe {
            sceGxmCreateRenderTarget(&target_params, &mut render_target)
        })?;

        // Display buffers, each with the sync object the display queue orders it by.
        let buffer_bytes = 4 * DISPLAY_STRIDE * DISPLAY_HEIGHT;
        let mut display = Vec::with_capacity(DISPLAY_BUFFERS);
        for _ in 0..DISPLAY_BUFFERS {
            let memory = vram.alloc(buffer_bytes.next_multiple_of(1024 * 1024), 4096)?;
            // SAFETY: freshly allocated, not yet used by the GPU.
            unsafe { std::ptr::write_bytes(memory.ptr, 0, buffer_bytes as usize) };
            // SAFETY: an all-zero surface is a valid out-parameter for its initializer.
            let mut surface: SceGxmColorSurface = unsafe { std::mem::zeroed() };
            // SAFETY: the memory holds a whole 960 x 544 RGBA8 surface.
            check("sceGxmColorSurfaceInit", unsafe {
                sceGxmColorSurfaceInit(
                    &mut surface,
                    SCE_GXM_COLOR_FORMAT_A8B8G8R8,
                    SCE_GXM_COLOR_SURFACE_LINEAR,
                    SCE_GXM_COLOR_SURFACE_SCALE_NONE,
                    SCE_GXM_OUTPUT_REGISTER_SIZE_32BIT,
                    DISPLAY_WIDTH,
                    DISPLAY_HEIGHT,
                    DISPLAY_STRIDE,
                    memory.ptr.cast(),
                )
            })?;
            let mut sync = std::ptr::null_mut();
            // SAFETY: creates a sync object owned by this buffer.
            check("sceGxmSyncObjectCreate", unsafe {
                sceGxmSyncObjectCreate(&mut sync)
            })?;
            display.push(DisplayBuffer {
                memory,
                surface,
                sync,
            });
        }

        // Depth: 32-bit float, aligned to whole tiles, and an 8-bit stencil beside it (the
        // glowing entities' outline, `pipeline::Stencil`). Their contents stay on chip during a
        // scene and are never written back (no force-store), so the memory is backing only; each
        // scene starts from the background values (stencil 0).
        let depth_width = DISPLAY_WIDTH.next_multiple_of(SCE_GXM_TILE_SIZEX);
        let depth_height = DISPLAY_HEIGHT.next_multiple_of(SCE_GXM_TILE_SIZEY);
        let depth_memory = vram.alloc(
            4 * depth_width * depth_height,
            SCE_GXM_DEPTHSTENCIL_SURFACE_ALIGNMENT,
        )?;
        let stencil_memory = vram.alloc(
            depth_width * depth_height,
            SCE_GXM_DEPTHSTENCIL_SURFACE_ALIGNMENT,
        )?;
        // SAFETY: an all-zero surface is a valid out-parameter for its initializer.
        let mut depth: SceGxmDepthStencilSurface = unsafe { std::mem::zeroed() };
        // SAFETY: the memory holds a whole tile-aligned depth surface and its stencil.
        check("sceGxmDepthStencilSurfaceInit", unsafe {
            sceGxmDepthStencilSurfaceInit(
                &mut depth,
                SCE_GXM_DEPTH_STENCIL_FORMAT_DF32M_S8,
                SCE_GXM_DEPTH_STENCIL_SURFACE_LINEAR,
                depth_width,
                depth_memory.ptr.cast(),
                stencil_memory.ptr.cast(),
            )
        })?;
        // SAFETY: the surface was just initialised.
        unsafe { sceGxmDepthStencilSurfaceSetBackgroundStencil(&mut depth, 0) };

        // Shader patcher: links registered programs into vertex and fragment programs.
        let patcher_buffer = vram.alloc(64 * 1024, 4)?;
        let vertex_usse = vram.alloc(64 * 1024, 4096)?;
        let fragment_usse = vram.alloc(64 * 1024, 4096)?;
        let (mut vertex_offset, mut fragment_offset) = (0, 0);
        // SAFETY: maps two ranges of the heap as USSE code memory for the patcher.
        unsafe {
            check(
                "sceGxmMapVertexUsseMemory",
                sceGxmMapVertexUsseMemory(
                    vertex_usse.ptr.cast(),
                    vertex_usse.size,
                    &mut vertex_offset,
                ),
            )?;
            check(
                "sceGxmMapFragmentUsseMemory(patcher)",
                sceGxmMapFragmentUsseMemory(
                    fragment_usse.ptr.cast(),
                    fragment_usse.size,
                    &mut fragment_offset,
                ),
            )?;
        }
        // SAFETY: all-zero parameters are valid before the fields below are set (null callbacks).
        let mut patcher_params: SceGxmShaderPatcherParams = unsafe { std::mem::zeroed() };
        patcher_params.hostAllocCallback = Some(patcher_host_alloc);
        patcher_params.hostFreeCallback = Some(patcher_host_free);
        patcher_params.bufferMem = patcher_buffer.ptr.cast();
        patcher_params.bufferMemSize = patcher_buffer.size;
        patcher_params.vertexUsseMem = vertex_usse.ptr.cast();
        patcher_params.vertexUsseMemSize = vertex_usse.size;
        patcher_params.vertexUsseOffset = vertex_offset;
        patcher_params.fragmentUsseMem = fragment_usse.ptr.cast();
        patcher_params.fragmentUsseMemSize = fragment_usse.size;
        patcher_params.fragmentUsseOffset = fragment_offset;
        let mut patcher = std::ptr::null_mut();
        // SAFETY: the memory named lives as long as the `Gpu`.
        check("sceGxmShaderPatcherCreate", unsafe {
            sceGxmShaderPatcherCreate(&patcher_params, &mut patcher)
        })?;

        let mut gpu = Self {
            context,
            patcher,
            render_target,
            display,
            depth,
            depth_memory,
            stencil_memory,
            rings: vec![vdm, vertex, fragment],
            context_host,
            vertex_usse,
            fragment_usse,
            patcher_buffer,
            context_usse,
            vram,
            back: 0,
            front: DISPLAY_BUFFERS - 1,
            frame_index: 0,
            retired: VecDeque::new(),
            frame_wait: Duration::ZERO,
            last_shown: None,
            stats: FrameStats::default(),
            clear: None,
            gamma_power: None,
            gamma: None,
            gamma_error: None,
            gamma_short: false,
            gamma_frame: None,
        };
        gpu.clear = Some(crate::pipeline::ClearPipeline::new(&mut gpu)?);
        Ok(gpu)
    }

    /// Which of the [`DISPLAY_BUFFERS`] frame slots the frame being built uses. Memory written per
    /// frame (streamed vertices) keeps one region per slot: when a frame begins, the last frame
    /// that used its slot has been shown, so its region is free to overwrite.
    pub fn frame_slot(&self) -> usize {
        self.back
    }

    pub fn vram(&mut self) -> &mut VramHeap {
        &mut self.vram
    }

    /// Frees an allocation once every frame that may read it has been shown.
    pub fn retire(&mut self, alloc: GpuAlloc) {
        self.retired
            .push_back((self.frame_index + DISPLAY_BUFFERS as u64, alloc));
    }

    /// Legacy Gamma from the next frame on: each channel of the finished picture raised to
    /// `power`, or none for the picture as drawn. Its pass (a 3 MiB surface and two shaders) is
    /// made the first time; if that fails, frames go on without it.
    pub fn set_gamma(&mut self, power: Option<f32>) {
        self.gamma_power = power;
    }

    /// Why Legacy Gamma's pass couldn't be made, if it couldn't.
    pub fn gamma_error(&self) -> Option<&str> {
        self.gamma_error.as_deref()
    }

    /// The VMEM Legacy Gamma is on but waits for: what the terrain leaves free, and lets go of,
    /// until the pass is made. 0 when nothing waits.
    pub fn gamma_waiting(&self) -> u32 {
        if self.gamma_power.is_some() && self.gamma.is_none() && self.gamma_short {
            crate::gamma::GammaPass::BYTES
        } else {
            0
        }
    }

    /// The viewport: GL-style clip space, x and y from -1 to 1 with y up, z from -1 (near) to 1
    /// (far) mapped to depth 0..1. The system takes these floats in VFP registers, as this
    /// hard-float target passes them.
    fn set_viewport(&self) {
        // SAFETY: a scene is open on this context.
        unsafe {
            sceGxmSetViewportEnable(self.context, SCE_GXM_VIEWPORT_ENABLED);
            sceGxmSetViewport(
                self.context,
                DISPLAY_WIDTH as f32 / 2.0,
                DISPLAY_WIDTH as f32 / 2.0,
                DISPLAY_HEIGHT as f32 / 2.0,
                -(DISPLAY_HEIGHT as f32) / 2.0,
                0.5,
                0.5,
            );
        }
    }

    /// Starts a frame: the scene draws into the back buffer, cleared to `clear` (RGBA, 0..1).
    /// With Legacy Gamma on it draws into the pass's surface, and [`Frame::end`] draws that.
    pub fn begin_frame(&mut self, clear: [f32; 4]) -> Result<Frame<'_>, GxmError> {
        while self
            .retired
            .front()
            .is_some_and(|&(frame, _)| frame <= self.frame_index)
        {
            let (_, alloc) = self.retired.pop_front().expect("checked above");
            self.vram.free(alloc);
        }
        // Tried again while only room was missing: the old world's terrain or far sections let go.
        if self.gamma_power.is_some()
            && self.gamma.is_none()
            && (self.gamma_error.is_none() || self.gamma_short)
        {
            match crate::gamma::GammaPass::new(self) {
                Ok(pass) => {
                    self.gamma = Some(pass);
                    self.gamma_short = false;
                    self.gamma_error = None;
                }
                Err(e) => {
                    self.gamma_short = matches!(e, GxmError::OutOfVram { .. });
                    self.gamma_error = Some(e.to_string());
                }
            }
        }
        self.gamma_frame = self.gamma_power.filter(|_| self.gamma.is_some());
        let back = &self.display[self.back];
        // Off-screen with Legacy Gamma: the display buffer is written by the pass, which waits
        // for the display (its sync object) instead.
        let (surface, sync) = match (&self.gamma, self.gamma_frame) {
            (Some(pass), Some(_)) => (&pass.surface, std::ptr::null_mut()),
            _ => (&back.surface, back.sync),
        };
        let scene_requested = Instant::now();
        // SAFETY: the target, surfaces and sync object were created in `new`; the sync object makes
        // the GPU wait until the display has let go of this buffer.
        check("sceGxmBeginScene", unsafe {
            sceGxmBeginScene(
                self.context,
                0,
                self.render_target,
                std::ptr::null(),
                std::ptr::null_mut(),
                sync,
                surface,
                &self.depth,
            )
        })?;
        self.frame_wait = scene_requested.elapsed();
        self.set_viewport();
        let mut frame = Frame {
            gpu: self,
            ended: false,
        };
        frame.clear(clear);
        Ok(frame)
    }

    fn finish_frame(&mut self) -> Result<(), GxmError> {
        // SAFETY: a scene is open (begun in `begin_frame`).
        check("sceGxmEndScene", unsafe {
            sceGxmEndScene(self.context, std::ptr::null(), std::ptr::null())
        })?;
        if let (Some(power), Some(mut pass)) = (self.gamma_frame.take(), self.gamma.take()) {
            // The pass: a second scene into the display buffer, reading the first one's surface
            // (scenes on one context run in order).
            let back = &self.display[self.back];
            let scene_requested = Instant::now();
            // SAFETY: as in `begin_frame`, for the display buffer and its sync object.
            let begun = check("sceGxmBeginScene(gamma)", unsafe {
                sceGxmBeginScene(
                    self.context,
                    0,
                    self.render_target,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    back.sync,
                    &back.surface,
                    &self.depth,
                )
            });
            self.frame_wait += scene_requested.elapsed();
            if let Err(e) = begun {
                self.gamma = Some(pass);
                return Err(e);
            }
            self.set_viewport();
            let drawn = {
                let mut frame = Frame {
                    gpu: self,
                    // Ended here: dropping it must not end the frame again.
                    ended: true,
                };
                pass.draw(&mut frame, power)
            };
            self.gamma = Some(pass);
            // SAFETY: the pass's scene is open.
            check("sceGxmEndScene(gamma)", unsafe {
                sceGxmEndScene(self.context, std::ptr::null(), std::ptr::null())
            })?;
            drawn?;
        }
        let data = DisplayData {
            address: self.display[self.back].memory.ptr.cast(),
        };
        let queue_requested = Instant::now();
        // SAFETY: queues the finished back buffer behind the front one; `data` is copied by sceGxm.
        check("sceGxmDisplayQueueAddEntry", unsafe {
            sceGxmDisplayQueueAddEntry(
                self.display[self.front].sync,
                self.display[self.back].sync,
                (&raw const data).cast(),
            )
        })?;
        self.front = self.back;
        self.back = (self.back + 1) % DISPLAY_BUFFERS;
        self.frame_index += 1;

        let now = Instant::now();
        // The queue blocks while the display catches up: waiting, not work.
        let wait = self.frame_wait + (now - queue_requested);
        if let Some(last) = self.last_shown {
            let interval = now - last;
            let work = interval.saturating_sub(wait);
            self.stats.frames += 1;
            self.stats.cpu_total += work;
            self.stats.cpu_max = self.stats.cpu_max.max(work);
            self.stats.wait_total += wait;
            self.stats.interval_total += interval;
            self.stats.interval_max = self.stats.interval_max.max(interval);
        }
        self.last_shown = Some(now);
        Ok(())
    }

    /// VMEM use for build summaries and logs: used, total and peak.
    pub fn vram_line(&self) -> String {
        format!(
            "VMEM {:.1} of {:.1} MiB used (peak {:.1})",
            mib(self.vram.used()),
            mib(self.vram.size()),
            mib(self.vram.peak())
        )
    }

    /// The stats since the last call, as a log line, and resets them.
    pub fn take_stats_line(&mut self) -> String {
        let line = self.stats.line(&self.vram);
        self.stats = FrameStats::default();
        line
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: waits for the GPU and the display queue, then tears down in reverse order.
        unsafe {
            sceGxmFinish(self.context);
            sceGxmDisplayQueueFinish();
            self.clear = None;
            sceGxmShaderPatcherDestroy(self.patcher);
            sceGxmUnmapFragmentUsseMemory(self.fragment_usse.ptr.cast());
            sceGxmUnmapVertexUsseMemory(self.vertex_usse.ptr.cast());
            for buffer in &self.display {
                sceGxmSyncObjectDestroy(buffer.sync);
            }
            sceGxmDestroyRenderTarget(self.render_target);
            sceGxmDestroyContext(self.context);
            sceGxmUnmapFragmentUsseMemory(self.context_usse.ptr.cast());
            sceGxmTerminate();
        }
        let _ = (
            &self.depth_memory,
            &self.stencil_memory,
            &self.rings,
            &self.context_host,
            &self.patcher_buffer,
        );
    }
}

/// One frame being drawn. Ending it (or dropping it) queues it for display.
pub struct Frame<'a> {
    pub(crate) gpu: &'a mut Gpu,
    ended: bool,
}

impl Frame<'_> {
    pub fn gpu(&mut self) -> &mut Gpu {
        self.gpu
    }

    /// Fills the whole target with `rgba` and resets depth to the far plane.
    pub fn clear(&mut self, rgba: [f32; 4]) {
        if let Some(clear) = self.gpu.clear.take() {
            let clear = crate::pipeline::ClearPipeline::draw(clear, self, rgba);
            self.gpu.clear = Some(clear);
        }
    }

    /// Ends the scene and queues it for display.
    pub fn end(mut self) -> Result<(), GxmError> {
        self.ended = true;
        self.gpu.finish_frame()
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        if !self.ended {
            let _ = self.gpu.finish_frame();
        }
    }
}
