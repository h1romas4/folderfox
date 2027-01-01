use core::prelude::v1::test;

use super::*;
use crate::bench::{Dir, measure};

/// A heavy but plausible session: 30 split tabs with history.
fn sample() -> Session {
    let path = |i: usize| PathBuf::from(format!("/home/user/projects/client-{i}/documents/2026"));
    let pane = |i: usize| {
        SessionNode::Pane(SessionPane {
            path: path(i),
            back: (0..20).map(path).collect(),
            forward: (0..5).map(path).collect(),
        })
    };
    let tabs = (0..30)
        .map(|i| SessionTab {
            left: path(i),
            right: Some(path(i + 1)),
            layout: Some(SessionLayout {
                tree: SessionNode::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 0.5,
                    first: Box::new(pane(i)),
                    second: Box::new(pane(i + 1)),
                },
                active: 0,
            }),
            ..Default::default()
        })
        .collect();
    Session { tabs, pins: (0..50).map(path).collect(), recent: (0..100).map(path).collect(), ..Default::default() }
}

#[test]
#[ignore = "benchmark"]
fn bench_json_session() {
    let dir = Dir::new("session");
    let file = dir.path().join("session.json");
    let session = sample();
    save_to(&file, &session).unwrap();
    let bytes = std::fs::metadata(&file).unwrap().len();
    // Saves include the fsync of the file and of its folder.
    measure("json_save_session", 50, Some(bytes), || save_to(&file, &session).unwrap());
    measure("json_load_session", 100, Some(bytes), || load_from(&file).expect("session"));
}
