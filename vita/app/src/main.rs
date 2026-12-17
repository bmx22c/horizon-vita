//! Horizon on the PS Vita: the hardware probe.
//!
//! On the console it reads the clocks, grows the memory budget through DMR, pins one worker per
//! core (the fourth through CapUnlocker) and runs Horizon's own terrain-noise code on each, then
//! shows the results and writes them to `ux0:data/horizon-vita/probe.txt`. On the PC the same
//! benchmark runs on four threads, so the two reports divide into a measured speed ratio.

#[cfg(target_os = "vita")]
mod vita;
#[cfg(not(target_os = "vita"))]
use horizon_vita::bench;

#[cfg(target_os = "vita")]
fn main() {
    vita::main();
}

#[cfg(not(target_os = "vita"))]
fn main() {
    let cores = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4);
    let report = bench::run(cores, |_| true, bench::RUN_TIME);
    for line in report.lines() {
        println!("{line}");
    }
}
