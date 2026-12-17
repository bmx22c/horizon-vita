//! Gives the Windows executable Horizon's icon and its stack, as horizon-client's
//! (`packaging/windows/exe.rs`). On the PS Vita it reserves room for the module tables.
#[path = "../../packaging/windows/exe.rs"]
mod windows_exe;

fn main() {
    windows_exe::resources("horizon-client");
    // VitaSDK's `vita-elf-create` appends the Vita's module tables (imports, exports, module
    // info) after the code segment, so the 64 KiB-aligned data segment must leave room for them.
    // How much room there is otherwise depends on where the code happens to end: one build
    // left 1,384 bytes for 2,516. VitaSDK's linker script adds `__sce_headroom` before aligning
    // the data segment.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        println!("cargo:rustc-link-arg-bins=-Wl,--defsym=__sce_headroom=0x4000");
        // Every new thread spreads over the user cores first (`horizon_threads::vita_posix`).
        println!("cargo:rustc-link-arg-bins=-Wl,--wrap=pthread_create");
    }
}
