//! This crate's own tests and examples find libreeflow where reeflow-sys
//! put it. A host does the same in its build script (or copies the
//! libraries beside its binary): `DEP_REEFLOW_LIB` names the directory.
fn main() {
    println!("cargo:rerun-if-env-changed=DEP_REEFLOW_LIB");
    if let Ok(lib) = std::env::var("DEP_REEFLOW_LIB") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{lib}");
        println!("cargo:rustc-link-arg=-Wl,-rpath-link,{lib}");
    }
}
