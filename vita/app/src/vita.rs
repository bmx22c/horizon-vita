//! The console side of the probe: display, clocks, memory budget, core pinning and the report.
//! It draws straight into a framebuffer (no GPU yet), so it needs nothing beyond the SDK's stubs.

use horizon_vita::screen::Screen;
use horizon_vita::{
    bench,
    screen::{BAD, GOOD, NOTE, WHITE},
};
use std::fmt::Write as _;
use vitasdk_sys::*;

/// The fourth core's affinity bit. Game apps may only use it with CapUnlocker installed.
const CPU_MASK_USER_3: u32 = 0x8_0000;
const CORE_MASKS: [u32; 4] = [
    SCE_KERNEL_CPU_MASK_USER_0,
    SCE_KERNEL_CPU_MASK_USER_1,
    SCE_KERNEL_CPU_MASK_USER_2,
    CPU_MASK_USER_3,
];
/// DMR raises the main budget from 256 MiB to its 381 MiB ceiling: a grow of 125 MiB (DMR's sample).
const DMR_GROW: u32 = 125 * 1024 * 1024;
const TARGET_CPU_MHZ: i32 = 500;
const TARGET_GPU_MHZ: i32 = 222;
const RAM_TARGET_MIB: u32 = 381;
const REPORT_DIR: &str = "ux0:data/horizon-vita";
const REPORT_FILE: &str = "ux0:data/horizon-vita/probe.txt";

unsafe extern "C" {
    /// SceAppMgr's budget grow, opened to game apps by DMR (not in the Rust bindings yet).
    fn sceAppMgrGrowMemory(size: u32, kill_mini_apps: i32) -> i32;
}

/// The report: each line drawn on screen (when the display came up) and kept for the file.
struct Log {
    screen: Option<Screen>,
    lines: Vec<String>,
}

impl Log {
    fn say(&mut self, text: String, colour: u32) {
        if let Some(screen) = self.screen.as_mut() {
            screen.line(&text, colour);
        }
        self.lines.push(text);
    }
}

fn free_memory() -> Option<SceKernelFreeMemorySizeInfo> {
    let mut info = SceKernelFreeMemorySizeInfo {
        size: size_of::<SceKernelFreeMemorySizeInfo>() as i32,
        size_user: 0,
        size_cdram: 0,
        size_phycont: 0,
    };
    // SAFETY: `info` is sized for the call.
    (unsafe { sceKernelGetFreeMemorySize(&mut info) } >= 0).then_some(info)
}

fn mib(bytes: u32) -> f64 {
    f64::from(bytes) / (1024.0 * 1024.0)
}

/// Holds the calling thread on `core` (0..4); false when the system refuses.
fn pin(core: usize) -> bool {
    let Some(&mask) = CORE_MASKS.get(core) else {
        return false;
    };
    // SAFETY: thread 0 is the calling thread; the mask names one user core.
    unsafe { sceKernelChangeThreadCpuAffinityMask(0, mask as i32) >= 0 }
}

pub fn main() {
    let mut log = Log {
        screen: Screen::new(),
        lines: Vec::new(),
    };

    log.say(
        format!("Horizon Vita probe {}", env!("CARGO_PKG_VERSION")),
        WHITE,
    );

    // Clocks: the port targets 500 MHz CPU / 222 MHz GPU, which the player sets with an overclocking plugin.
    // SAFETY: plain getters.
    let (cpu, gpu) = unsafe {
        (
            scePowerGetArmClockFrequency(),
            scePowerGetGpuClockFrequency(),
        )
    };
    let clocks_ok = cpu >= TARGET_CPU_MHZ && gpu >= TARGET_GPU_MHZ;
    log.say(
        format!(
            "Clocks: CPU {cpu} MHz, GPU {gpu} MHz (target {TARGET_CPU_MHZ}/{TARGET_GPU_MHZ}){}",
            if clocks_ok {
                ""
            } else {
                " [CPU-bound] below target: set the overclock before testing"
            }
        ),
        if clocks_ok { GOOD } else { NOTE },
    );

    // Memory: free main RAM before and after asking DMR to grow the budget by 125 MiB. (The budget
    // query, sceAppMgrGetBudgetInfo, answers only system applications.)
    let before = free_memory();
    // SAFETY: asks SceAppMgr to grow this app's main budget; refused (negative) without DMR.
    let grow = unsafe { sceAppMgrGrowMemory(DMR_GROW, 1) };
    let after = free_memory();
    match (before, after) {
        (Some(before), Some(after)) => {
            let gained = mib(after.size_user as u32) - mib(before.size_user as u32);
            let ok = grow >= 0 && gained > 100.0;
            log.say(
                format!(
                    "RAM: {:.1} MiB free -> {:.1} MiB after the DMR grow (0x{grow:08X}, target budget {RAM_TARGET_MIB} MiB){}",
                    mib(before.size_user as u32),
                    mib(after.size_user as u32),
                    if ok {
                        ""
                    } else {
                        " [RAM-bound] no grow: DMR inactive (needs *KERNEL in ur0:tai/config.txt and firmware 3.55-3.65)"
                    }
                ),
                if ok { GOOD } else { BAD },
            );
            log.say(
                format!(
                    "VMEM (CDRAM) free: {:.1} MiB, physically contiguous: {:.1} MiB",
                    mib(after.size_cdram as u32),
                    mib(after.size_phycont as u32)
                ),
                WHITE,
            );
        }
        _ => log.say(format!("RAM: unreadable, grow 0x{grow:08X}"), BAD),
    }

    // Cores: the fourth only takes a thread with CapUnlocker.
    let fourth = std::thread::spawn(|| pin(3)).join().unwrap_or(false);
    log.say(
        format!(
            "Fourth core: {}",
            if fourth {
                "available (CapUnlocker active)"
            } else {
                "refused [CPU-bound] install CapUnlocker under *KERNEL"
            }
        ),
        if fourth { GOOD } else { BAD },
    );

    log.say(
        "Running the noise benchmark (about 4 s)...".to_owned(),
        NOTE,
    );
    let result = bench::run(if fourth { 4 } else { 3 }, pin, bench::RUN_TIME);
    for line in result.lines() {
        log.say(line, WHITE);
    }

    let mut text = String::new();
    for line in &log.lines {
        let _ = writeln!(text, "{line}");
    }
    let saved =
        std::fs::create_dir_all(REPORT_DIR).and_then(|()| std::fs::write(REPORT_FILE, &text));
    let colour = if saved.is_ok() { GOOD } else { BAD };
    log.say(
        match saved {
            Ok(()) => format!("Saved to {REPORT_FILE}. Press START to exit."),
            Err(error) => format!("Could not save {REPORT_FILE}: {error}. Press START to exit."),
        },
        colour,
    );

    loop {
        // SAFETY: an all-zero pad struct is valid; the call fills one sample.
        let mut pad: SceCtrlData = unsafe { std::mem::zeroed() };
        // SAFETY: reads one sample of port 0 into `pad`, then waits for the next vertical blank.
        unsafe {
            sceCtrlPeekBufferPositive(0, &mut pad, 1);
            if pad.buttons & SCE_CTRL_START != 0 {
                sceKernelExitProcess(0);
            }
            sceDisplayWaitVblankStart();
        }
    }
}
