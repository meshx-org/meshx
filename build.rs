//! Builds the drivers meshx ships for the `local` target (`drivers/`) for
//! wasm32-unknown-unknown, turns each into a component and leaves it in
//! `OUT_DIR` for `meshx::render::builtin` to embed.
//!
//! This needs the wasm32-unknown-unknown target
//! (`rustup target add wasm32-unknown-unknown`). To embed drivers built
//! elsewhere instead, set `MESHX_PREBUILT_DRIVERS` to a directory holding
//! `<driver>.wasm` components. Where the toolchain building meshx can't target
//! wasm (a distribution's Rust), set `MESHX_DRIVERS_TOOLCHAIN` to a rustup
//! toolchain that can, and the drivers build with it.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The driver crates, by directory under `drivers/`.
const DRIVERS: &[&str] = &[
    "service",
    "app",
    "intents",
    "http-server",
    "http-client",
    "blobstore",
    "messaging",
    "egress-secret",
];

fn main() {
    println!("cargo:rerun-if-changed=drivers");
    println!("cargo:rerun-if-changed=crates/meshx-driver/wit");
    println!("cargo:rerun-if-changed=schemas/app-metadata.schema.json");
    println!("cargo:rerun-if-env-changed=MESHX_PREBUILT_DRIVERS");
    println!("cargo:rerun-if-env-changed=MESHX_DRIVERS_TOOLCHAIN");

    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("set by cargo"));

    if let Some(prebuilt) = env::var_os("MESHX_PREBUILT_DRIVERS") {
        let prebuilt = PathBuf::from(prebuilt);
        for driver in DRIVERS {
            let from = prebuilt.join(format!("{driver}.wasm"));
            std::fs::copy(&from, out.join(format!("{driver}.wasm")))
                .unwrap_or_else(|e| panic!("failed to copy {}: {e}", from.display()));
        }
        return;
    }

    let target_dir = out.join("drivers-target");
    let mut command = match env::var("MESHX_DRIVERS_TOOLCHAIN") {
        Ok(toolchain) => {
            let mut command = Command::new("rustup");
            command.args(["run", &toolchain, "cargo"]);
            // The outer build's rustc can't target wasm, which is why this
            // toolchain is used.
            command.env_remove("RUSTC");
            command
        }
        Err(_) => Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into())),
    };
    let status = command
        .args([
            "build",
            "--release",
            "--locked",
            "--target",
            "wasm32-unknown-unknown",
            "--manifest-path",
        ])
        .arg(root.join("drivers/Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target_dir)
        // The outer build's flags are for the host, not for wasm.
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .status()
        .expect("failed to run cargo for the built-in drivers");
    assert!(
        status.success(),
        "building the built-in drivers failed. They build for wasm32-unknown-unknown: \
         run `rustup target add wasm32-unknown-unknown`, or set MESHX_PREBUILT_DRIVERS"
    );

    for driver in DRIVERS {
        let module = target_dir
            .join("wasm32-unknown-unknown/release")
            .join(format!("meshx_local_{}.wasm", driver.replace('-', "_")));
        componentize(&module, &out.join(format!("{driver}.wasm")));
    }
}

fn componentize(module: &Path, to: &Path) {
    let bytes = std::fs::read(module)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", module.display()));
    let component = wit_component::ComponentEncoder::default()
        .module(&bytes)
        .and_then(|encoder| encoder.validate(true).encode())
        .unwrap_or_else(|e| panic!("{} is not a driver: {e:?}", module.display()));
    std::fs::write(to, component)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", to.display()));
}
