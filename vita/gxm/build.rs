//! Links the runtime Cg compiler on the PS Vita: vitaShaRK (LGPL-3.0, from VitaSDK), the ShaccCg
//! extensions it patches in, and the taiHEN stubs those need. Nothing is linked elsewhere.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        println!("cargo:rustc-link-lib=static=vitashark");
        println!("cargo:rustc-link-lib=static=SceShaccCgExt");
        println!("cargo:rustc-link-lib=static=taihen_stub");
    }
}
