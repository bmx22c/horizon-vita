//! Shaders: Cg source compiled to GXM programs on the console, cached, and registered with the
//! shader patcher.
//!
//! Lookup order for a program named `n` whose source hashes to `h`:
//! 1. `app0:shaders/n-h.gxp`: shipped in the VPK, so players never need the compiler;
//! 2. `ux0:data/horizon/shaders/n-h.gxp`: compiled earlier on this console;
//! 3. compile now with vitaShaRK (needs the console's decrypted `ur0:data/libshacccg.suprx`), and
//!    save to 2. Copy that folder into the VPK's `shaders/` for a release.
//!
//! The hash covers the source, so an edited shader never loads a stale binary.

use crate::gpu::Gpu;
use crate::shader_name::{Stage, source_hash};
use crate::{GxmError, check};
use std::ffi::{CStr, CString, c_char, c_int};
use std::sync::Mutex;
use vitasdk_sys::*;

const SHIPPED_DIR: &str = "app0:shaders";
const CACHE_DIR: &str = "ux0:data/horizon/shaders";

unsafe extern "C" {
    fn shark_init(path: *const c_char) -> c_int;
    fn shark_compile_shader_extended(
        src: *const c_char,
        size: *mut u32,
        kind: c_int,
        opt: c_int,
        fastmath: i32,
        fastprecision: i32,
        fastint: i32,
    ) -> *mut SceGxmProgram;
    fn shark_clear_output();
    fn shark_install_log_cb(cb: extern "C" fn(*const c_char, c_int, c_int));
}

/// vitaShaRK's `SHARK_OPT_DEFAULT` (-O2).
const SHARK_OPT_DEFAULT: c_int = 2;

static COMPILER: Mutex<Option<bool>> = Mutex::new(None);
static COMPILE_LOG: Mutex<String> = Mutex::new(String::new());

extern "C" fn shark_log(message: *const c_char, level: c_int, line: c_int) {
    // SAFETY: vitaShaRK passes a NUL-terminated message.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let kind = ["info", "warning", "error"]
        .get(level as usize)
        .copied()
        .unwrap_or("?");
    let mut log = COMPILE_LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_str(&format!("line {line} {kind}: {text}\n"));
}

/// Starts the runtime compiler once; false when the console has no `libshacccg.suprx`.
fn compiler_ready() -> bool {
    let mut state = COMPILER.lock().unwrap_or_else(|e| e.into_inner());
    *state.get_or_insert_with(|| {
        // SAFETY: a null path makes vitaShaRK load the module from its default location.
        let ready = unsafe { shark_init(std::ptr::null()) } >= 0;
        if ready {
            // SAFETY: installs a callback that only appends to `COMPILE_LOG`.
            unsafe { shark_install_log_cb(shark_log) };
        }
        ready
    })
}

/// A GXM program, registered with the shader patcher. Its words are kept alive while registered.
pub struct Program {
    pub(crate) name: String,
    pub(crate) stage: Stage,
    words: Box<[u32]>,
    pub(crate) id: SceGxmShaderPatcherId,
}

impl Program {
    pub(crate) fn gxm(&self) -> *const SceGxmProgram {
        self.words.as_ptr().cast()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Loads or compiles `source`, then registers it with `gpu`'s shader patcher.
    pub fn load(gpu: &mut Gpu, name: &str, stage: Stage, source: &str) -> Result<Self, GxmError> {
        let file = format!("{name}-{:016x}.gxp", source_hash(source, stage));
        let bytes = std::fs::read(format!("{SHIPPED_DIR}/{file}"))
            .or_else(|_| std::fs::read(format!("{CACHE_DIR}/{file}")))
            .ok()
            .filter(|bytes| valid(bytes))
            .map_or_else(|| compile(name, stage, source, &file), Ok)?;
        // Copy into u32 words so the program is 4-byte aligned, as sceGxm reads it.
        let mut words = vec![0u32; bytes.len().div_ceil(4)].into_boxed_slice();
        // SAFETY: `words` holds at least `bytes.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), words.as_mut_ptr().cast(), bytes.len())
        };
        let mut id = std::ptr::null_mut();
        // SAFETY: the program words outlive the registration (unregistered in `Program::release`).
        check("sceGxmShaderPatcherRegisterProgram", unsafe {
            sceGxmShaderPatcherRegisterProgram(gpu.patcher, words.as_ptr().cast(), &mut id)
        })?;
        Ok(Self {
            name: name.to_owned(),
            stage,
            words,
            id,
        })
    }

    /// Unregisters the program; the pipelines made from it must be released first.
    pub fn release(self, gpu: &mut Gpu) {
        // SAFETY: `id` was registered with this patcher in `load`.
        unsafe { sceGxmShaderPatcherUnregisterProgram(gpu.patcher, self.id) };
    }
}

fn valid(bytes: &[u8]) -> bool {
    // SAFETY: sceGxmProgramCheck only reads the header it is given; too-short input is refused first.
    bytes.len() >= 16 && unsafe { sceGxmProgramCheck(bytes.as_ptr().cast()) } >= 0
}

fn compile(name: &str, stage: Stage, source: &str, file: &str) -> Result<Vec<u8>, GxmError> {
    let fail = |log: String| GxmError::Shader {
        name: name.to_owned(),
        log,
    };
    if !compiler_ready() {
        return Err(fail(format!(
            "no shipped or cached {file}, and the runtime compiler needs ur0:data/libshacccg.suprx"
        )));
    }
    let source = CString::new(source).map_err(|_| fail("source contains a NUL byte".into()))?;
    COMPILE_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    // In: the source's length (vitaShaRK compiles exactly that many bytes). Out: the program's.
    let mut size = source.as_bytes().len() as u32;
    let kind = match stage {
        Stage::Vertex => 0,
        Stage::Fragment => 1,
    };
    // SAFETY: compiles a NUL-terminated source; the result stays valid until `shark_clear_output`.
    let program = unsafe {
        shark_compile_shader_extended(source.as_ptr(), &mut size, kind, SHARK_OPT_DEFAULT, 0, 0, 0)
    };
    let log = std::mem::take(&mut *COMPILE_LOG.lock().unwrap_or_else(|e| e.into_inner()));
    if program.is_null() || size == 0 {
        // SAFETY: frees whatever the failed attempt left.
        unsafe { shark_clear_output() };
        return Err(fail(log));
    }
    // SAFETY: `program` points at `size` bytes, copied before the output is cleared.
    let bytes = unsafe { std::slice::from_raw_parts(program.cast::<u8>(), size as usize) }.to_vec();
    // SAFETY: done with the output.
    unsafe { shark_clear_output() };
    let _ = std::fs::create_dir_all(CACHE_DIR)
        .and_then(|()| std::fs::write(format!("{CACHE_DIR}/{file}"), &bytes));
    Ok(bytes)
}
