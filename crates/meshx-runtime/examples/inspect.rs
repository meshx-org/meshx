//! Lists a component's imports and exports: `cargo run -p meshx-runtime
//! --example inspect -- app.wasm`.

use wasmtime::component::Component;
use wasmtime::{Config, Engine};

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("a .wasm path");
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.wasm_component_model_async(true);
    let engine = Engine::new(&config)?;
    let component = Component::from_file(&engine, &path)?;
    let ty = component.component_type();
    println!("imports:");
    for (name, _) in ty.imports(&engine) {
        println!("  {name}");
    }
    println!("exports:");
    for (name, item) in ty.exports(&engine) {
        println!("  {name}");
        if let wasmtime::component::types::ComponentItem::ComponentInstance(instance) = item.ty {
            for (func, _) in instance.exports(&engine) {
                println!("    {func}");
            }
        }
    }
    Ok(())
}
