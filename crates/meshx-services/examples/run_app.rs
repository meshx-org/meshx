//! Runs a yel app headless, with the local store, and prints its tree once
//! it's quiet: `cargo run -p meshx-services --example run_app -- <app.wasm>
//! [uri]`. The store is the shell's (`MESHX_DATABASE`,
//! `MESHX_CLOUD_SERVICES`); `MESHX_SERVICES=0`: none.

fn main() -> anyhow::Result<()> {
    env_logger_lite();
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: run_app <app.wasm> [uri]");
    let intent = args.next().map(runtime::Intent::view).unwrap_or_default();
    let bytes = std::fs::read(&path)?;
    let engine = runtime::engine()?;
    let store = (std::env::var("MESHX_SERVICES").map_or(true, |v| v != "0")).then(
        || -> runtime::StoreLink { Box::new(|| services::spawn(services::Config::default())) },
    );
    let network = runtime::egress::Policy::from_dev_settings();
    let (_app, updates) = runtime::start(engine, "app".into(), bytes, intent, store, network);
    // Every turn until the app has been quiet for a second: a load it
    // started at mount comes as a turn of its own.
    let mut tree = runtime::dom::Tree::default();
    let (mut turns, mut count, mut refused, mut title) = (0, 0, 0, String::new());
    let quiet = std::time::Duration::from_secs(1);
    loop {
        let next = if turns == 0 {
            updates.recv_blocking().ok()
        } else {
            let updates = updates.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(updates.recv_blocking().ok());
            });
            rx.recv_timeout(quiet).ok().flatten()
        };
        match next {
            None => break,
            Some(runtime::Update::Waiting(what)) => eprintln!("{what}"),
            Some(runtime::Update::Turn { ops, title: now }) => {
                turns += 1;
                count += ops.len();
                refused += tree.apply(ops);
                title = now;
            }
            Some(runtime::Update::Stopped(why)) => anyhow::bail!("stopped: {why}"),
        }
    }
    println!(
        "title: {title:?}; {turns} turns, {count} ops, {refused} refused, {} nodes",
        tree.len()
    );
    print!("{}", tree.dump());
    Ok(())
}

fn env_logger_lite() {
    struct Stderr;
    impl log::Log for Stderr {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Info
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                eprintln!("{} {}", r.level(), r.args());
            }
        }
        fn flush(&self) {}
    }
    let _ = log::set_logger(&Stderr);
    log::set_max_level(log::LevelFilter::Info);
}
