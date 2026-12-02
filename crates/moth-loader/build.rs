//! The loader is injected into another app, so its dylib must be loadable from
//! the host app's `Frameworks` via that app's `@rpath`. Set the install name
//! (`LC_ID_DYLIB`) explicitly to `@rpath/libmoth.dylib` rather than relying on
//! the toolchain default — an injector that inserts a load command referencing
//! the install name then resolves correctly. iOS `cdylib` link only; a no-op on
//! every other target, so host builds are unaffected.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libmoth.dylib");
    }
}
