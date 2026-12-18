//! The shell's test guest (`tests/guest`, the C++ runtime's too):
//! mounted, clicked, and its tree as the shell would build it. build.rs builds
//! it when it finds yel; without, these skip.

use runtime::dom::{Kind, Tree, Value};
use runtime::{Event, Intent, Update};

fn guest() -> Option<Vec<u8>> {
    let built: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/guest.wasm"));
    if built.is_empty() {
        eprintln!("skipped: the test guest isn't built (yel wasn't found; see build.rs)");
        return None;
    }
    Some(built.to_vec())
}

/// The next turn, applied to `tree`.
fn turn(updates: &async_channel::Receiver<Update>, tree: &mut Tree) -> String {
    match updates.recv_blocking().expect("the app's updates") {
        Update::Turn { ops, title } => {
            assert_eq!(tree.apply(ops), 0, "no op refused");
            title
        }
        Update::Stopped(why) => panic!("the guest stopped: {why}"),
        Update::Waiting(what) => panic!("the guest waits for {what}"),
    }
}

/// The node with `aria-label` `label`.
fn labelled(tree: &Tree, label: &str) -> u32 {
    let mut stack = vec![runtime::dom::ROOT];
    while let Some(id) = stack.pop() {
        let node = tree.get(id).unwrap();
        if node.attribute("aria-label") == Some(&Value::Str(label.into())) {
            return id;
        }
        stack.extend(&node.children);
    }
    panic!("no {label:?} in\n{}", tree.dump());
}

/// The text of the guest's `Text` (its news).
fn said(tree: &Tree) -> String {
    let stack = tree.get(tree.root().children[0]).unwrap();
    let text = tree.get(stack.children[0]).unwrap();
    assert_eq!(text.tag(), Some("Text"));
    text.children
        .iter()
        .filter_map(|&c| match &tree.get(c)?.kind {
            Kind::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

type Started = (runtime::AppHandle, async_channel::Receiver<Update>);

#[test]
fn mounts_and_hears_clicks() {
    let Some(guest) = guest() else { return };
    let engine = runtime::engine().unwrap();
    hears_clicks(runtime::start(
        engine,
        "guest".into(),
        guest,
        Intent::default(),
        None,
        Default::default(),
    ));
}

fn hears_clicks((app, updates): Started) {
    let _ = env_logger::builder().is_test(true).try_init();
    let mut tree = Tree::default();
    assert_eq!(turn(&updates, &mut tree), "Guest");
    assert_eq!(said(&tree), "");

    let count = labelled(&tree, "count");
    let handler = tree
        .get(count)
        .unwrap()
        .listener("click")
        .expect("a click listener");
    let click = Event::Click {
        ctrl: false,
        shift: false,
        alt: false,
        meta: false,
    };
    app.dispatch(handler, click.clone());
    turn(&updates, &mut tree);
    app.dispatch(handler, click);
    turn(&updates, &mut tree);
    assert_eq!(said(&tree), "++");

    // Nothing answers a pick yet: as if cancelled.
    let pick = labelled(&tree, "pick");
    let handler = tree.get(pick).unwrap().listener("click").unwrap();
    app.dispatch(handler, Event::None);
    turn(&updates, &mut tree);
    assert_eq!(said(&tree), "none");
}

/// An app that traps is started again by wash and mounted where it was: its old tree goes, a new one comes, and it goes on.
#[test]
fn a_service_that_traps_starts_again() {
    let _ = env_logger::builder().is_test(true).try_init();
    let Some(guest) = guest() else { return };
    let engine = runtime::engine().unwrap();
    let (app, updates) = runtime::start(engine, "guest".into(), guest, Intent::default(), None, Default::default());
    let mut tree = Tree::default();
    assert_eq!(turn(&updates, &mut tree), "Guest");
    let click = Event::Click {
        ctrl: false,
        shift: false,
        alt: false,
        meta: false,
    };
    let count = labelled(&tree, "count");
    let handler = tree.get(count).unwrap().listener("click").unwrap();
    app.dispatch(handler, click.clone());
    turn(&updates, &mut tree);
    assert_eq!(said(&tree), "+");
    let before = tree.root().children.clone();

    app.trap();
    // The trapped call's turn: the old tree gone.
    turn(&updates, &mut tree);
    // The remount's: a new one, the app's state starting over.
    while tree.root().children.is_empty() {
        turn(&updates, &mut tree);
    }
    assert_ne!(tree.root().children, before, "a new tree");
    assert_eq!(said(&tree), "");

    let count = labelled(&tree, "count");
    let handler = tree.get(count).unwrap().listener("click").unwrap();
    app.dispatch(handler, click);
    turn(&updates, &mut tree);
    assert_eq!(said(&tree), "+");
}

/// Past its restarts, an app that traps stops.
#[test]
fn a_service_stops_past_its_restarts() {
    let Some(guest) = guest() else { return };
    let engine = runtime::engine().unwrap();
    let (app, updates) = runtime::start(engine, "guest".into(), guest, Intent::default(), None, Default::default());
    let mut tree = Tree::default();
    turn(&updates, &mut tree);
    for _ in 0..=runtime::service::MAX_RESTARTS {
        app.trap();
    }
    let stopped = loop {
        match updates.recv_blocking().expect("the app's updates") {
            Update::Stopped(why) => break why,
            Update::Turn { ops, .. } => {
                tree.apply(ops);
            }
            Update::Waiting(_) => {}
        }
    };
    assert!(stopped.contains("the app stopped"), "{stopped}");
}
