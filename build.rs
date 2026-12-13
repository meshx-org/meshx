//! Builds the wasm meshx embeds and leaves it in `OUT_DIR`:
//! - the drivers for the `local` target (`drivers/`), for
//!   wasm32-unknown-unknown, each turned into a component, for
//!   `meshx::render::builtin`;
//! - the components meshx runs itself (`components/`), for wasm32-wasip2,
//!   which `meshx dev` hosts.
//!
//! This needs both targets (`rustup target add wasm32-unknown-unknown
//! wasm32-wasip2`). To embed wasm built elsewhere instead, set
//! `MESHX_PREBUILT_DRIVERS` to a directory holding `<driver>.wasm` and
//! `<component>.wasm` components. Where the toolchain building meshx can't
//! target wasm (a distribution's Rust), set `MESHX_DRIVERS_TOOLCHAIN` to a
//! rustup toolchain that can, and the wasm builds with it.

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
    "records",
];

/// The components under `components/`, by package name.
const COMPONENTS: &[&str] = &["app-registry"];

fn main() {
    println!("cargo:rerun-if-changed=drivers");
    println!("cargo:rerun-if-changed=components");
    println!("cargo:rerun-if-changed=crates/meshx-query-store/wit");
    println!("cargo:rerun-if-changed=crates/meshx-driver/wit");
    println!("cargo:rerun-if-changed=schemas/app-metadata.schema.json");
    println!("cargo:rerun-if-env-changed=MESHX_PREBUILT_DRIVERS");
    println!("cargo:rerun-if-env-changed=MESHX_DRIVERS_TOOLCHAIN");

    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("set by cargo"));

    if let Some(prebuilt) = env::var_os("MESHX_PREBUILT_DRIVERS") {
        let prebuilt = PathBuf::from(prebuilt);
        for name in DRIVERS.iter().chain(COMPONENTS) {
            let from = prebuilt.join(format!("{name}.wasm"));
            std::fs::copy(&from, out.join(format!("{name}.wasm")))
                .unwrap_or_else(|e| panic!("failed to copy {}: {e}", from.display()));
        }
        return;
    }

    let target_dir = out.join("drivers-target");
    let status = cargo()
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

    // wasm32-wasip2 links a component already. The crates are rlibs, so their
    // tests link natively; the cdylib is asked for here.
    let target_dir = out.join("components-target");
    for component in COMPONENTS {
        let status = cargo()
            .args([
                "rustc",
                "--release",
                "--locked",
                "--target",
                "wasm32-wasip2",
                "--crate-type",
                "cdylib",
                "--package",
                component,
                "--manifest-path",
            ])
            .arg(root.join("components/Cargo.toml"))
            .env("CARGO_TARGET_DIR", &target_dir)
            .status()
            .expect("failed to run cargo for the built-in components");
        assert!(
            status.success(),
            "building {component} failed. It builds for wasm32-wasip2: \
             run `rustup target add wasm32-wasip2`, or set MESHX_PREBUILT_DRIVERS"
        );
        let from = target_dir
            .join("wasm32-wasip2/release")
            .join(format!("{}.wasm", component.replace('-', "_")));
        std::fs::copy(&from, out.join(format!("{component}.wasm")))
            .unwrap_or_else(|e| panic!("failed to copy {}: {e}", from.display()));
    }
}

/// Cargo for a wasm build: `MESHX_DRIVERS_TOOLCHAIN`'s, else the outer one,
/// without the outer build's host flags.
fn cargo() -> Command {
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
    command
        // The outer build's flags are for the host, not for wasm.
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET");
    command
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
