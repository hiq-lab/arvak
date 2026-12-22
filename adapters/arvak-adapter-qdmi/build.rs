// SPDX-License-Identifier: Apache-2.0
//! Link setup for the `system-qdmi` feature.
//!
//! - `QDMI_LIB_NAME`: driver library to link (default `qdmi`).
//! - `QDMI_LIB_DIR`: directory to search, also added as rpath on unix.

fn main() {
    println!("cargo:rerun-if-env-changed=QDMI_LIB_NAME");
    println!("cargo:rerun-if-env-changed=QDMI_LIB_DIR");
    if std::env::var_os("CARGO_FEATURE_SYSTEM_QDMI").is_none() {
        return;
    }
    let name = std::env::var("QDMI_LIB_NAME").unwrap_or_else(|_| "qdmi".into());
    println!("cargo:rustc-link-lib=dylib={name}");
    if let Ok(dir) = std::env::var("QDMI_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        if std::env::var("CARGO_CFG_UNIX").is_ok() {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
        }
    }
}
