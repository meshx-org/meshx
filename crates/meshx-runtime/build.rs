//! Builds the two yel programs the runtime uses from their source, into
//! OUT_DIR: the run adapter (adapter/src), which the shell composes with every
//! app it runs, and the test guest (tests/guest), for tests/guest.rs.
//!
//! They need yel's compiler and the WASI SDK:
//! - `YEL`: a yel2 checkout with its compiler built (`./bootstrap.sh` makes
//!   `build/yelc2`); by default meshx-shell's, beside this repository
//!   (`../meshx-shell/external/yel2`).
//! - `WASI_SDK`: wasi-sdk 34; by default `~/wasi-sdk-34.0-<arch>-<os>`.
//! - `WASM_TOOLS`: wasm-tools, to strip them; `wasm-tools` on PATH by default.
//!
//! Without yel or the SDK, each is left empty and the build says so: the shell
//! then takes the adapter from `MESHX_RUN_ADAPTER`, and the guest's tests skip.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let repo = manifest.join("../..");

    for var in ["YEL", "WASI_SDK", "WASM_TOOLS"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    for path in ["adapter/src", "wit", "tests/guest/src", "tests/guest/build.yel"] {
        println!("cargo:rerun-if-changed={}", manifest.join(path).display());
    }
    for path in ["wit/yel-ui", "wit/meshx-data"] {
        println!("cargo:rerun-if-changed={}", repo.join(path).display());
    }

    let adapter = out.join("run-adapter.wasm");
    let guest = out.join("guest.wasm");
    match Tools::find(&repo) {
        Ok(tools) => {
            println!("cargo:rerun-if-changed={}", tools.yelc.display());
            tools.adapter(&manifest, &repo, &out, &adapter);
            tools.guest(&manifest, &repo, &out, &guest);
        }
        Err(missing) => {
            println!(
                "cargo:warning=the run adapter and the test guest aren't built: {missing}. Set YEL and \
                 WASI_SDK (see crates/meshx-runtime/build.rs), or MESHX_RUN_ADAPTER when running the shell."
            );
            fs::write(&adapter, b"").unwrap();
            fs::write(&guest, b"").unwrap();
        }
    }
}

struct Tools {
    /// The yel2 checkout: its runtime/ and examples/.
    yel: PathBuf,
    yelc: PathBuf,
    sdk: PathBuf,
    wasm_tools: PathBuf,
}

impl Tools {
    fn find(repo: &Path) -> Result<Tools, String> {
        let yel = env::var_os("YEL")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("../meshx-shell/external/yel2"));
        let yelc = yel.join("build/yelc2");
        if !yelc.is_file() {
            return Err(format!("no yel compiler at {}", yelc.display()));
        }
        let sdk = match env::var_os("WASI_SDK") {
            Some(sdk) => PathBuf::from(sdk),
            None => {
                let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
                let os = if cfg!(target_os = "macos") { "macos" } else { "linux" };
                let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                home.join(format!("wasi-sdk-34.0-{arch}-{os}"))
            }
        };
        if !sdk.join("bin/clang").is_file() {
            return Err(format!("no WASI SDK at {}", sdk.display()));
        }
        let wasm_tools = env::var_os("WASM_TOOLS").map_or_else(|| "wasm-tools".into(), PathBuf::from);
        Ok(Tools { yel: canonical(&yel), yelc: canonical(&yelc), sdk, wasm_tools })
    }

    /// The run adapter, a WASI 0.3 command: yel to C, then the SDK's clang, as
    /// yel's own component tests build one (std:build makes only reactors).
    fn adapter(&self, manifest: &Path, repo: &Path, out: &Path, to: &Path) {
        let work = out.join("adapter");
        fs::create_dir_all(&work).unwrap();
        let (c, wit, object, linked) =
            (work.join("run-adapter.c"), work.join("run-adapter-wit"), work.join("yel-wasm.o"), work.join("run-adapter.wasm"));
        let clang = self.sdk.join("bin/clang");
        run(Command::new(&self.yelc)
            .current_dir(&self.yel)
            .arg(manifest.join("adapter/src"))
            .arg(&c)
            .arg("-I")
            .arg(repo.join("wit/yel-ui"))
            .arg("-I")
            .arg(manifest.join("wit/deps/meshx-shell"))
            .arg("--wit")
            .arg(&wit));
        run(Command::new(&clang)
            .current_dir(&self.yel)
            .args(["--target=wasm32-wasip3", "-Oz", "-Iruntime", "-c", "-o"])
            .arg(&object)
            .arg("runtime/yel.c"));
        run(Command::new(&clang)
            .current_dir(&self.yel)
            .args(["--target=wasm32-wasip3", "-Oz", "-flto", "-Iruntime", "-Wl,-z,stack-size=8388608"])
            .args(["-Xlinker", "--component-type", "-Xlinker"])
            .arg(&wit)
            .arg("-o")
            .arg(&linked)
            .arg(&c)
            .arg(&object)
            .arg("-lm"));
        self.strip(&linked, to);
    }

    /// The test guest, with its build.yel, in a copy under OUT_DIR: yel's
    /// build writes its cache beside the package.
    fn guest(&self, manifest: &Path, repo: &Path, out: &Path, to: &Path) {
        let work = out.join("guest");
        let _ = fs::remove_dir_all(&work);
        copy_dir(&manifest.join("tests/guest/src"), &work.join("src"));
        fs::copy(manifest.join("tests/guest/build.yel"), work.join("build.yel")).unwrap();
        run(Command::new(&self.yelc)
            .current_dir(&work)
            .arg("build")
            .arg(format!("-Dwasi-sdk={}", self.sdk.display()))
            .arg(format!("-Dwit={}", canonical(&repo.join("wit")).display()))
            .arg(format!("-Dyel={}", self.yel.display())));
        self.strip(&work.join("yel-out/guest.wasm"), to);
    }

    fn strip(&self, from: &Path, to: &Path) {
        run(Command::new(&self.wasm_tools).arg("strip").arg("-a").arg(from).arg("-o").arg(to));
    }
}

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|e| panic!("running {command:?}: {e}"));
    assert!(status.success(), "{command:?} failed: {status}");
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}
