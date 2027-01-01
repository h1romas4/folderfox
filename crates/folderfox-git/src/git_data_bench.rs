//! History, trees, blame and patches of a generated repository.

use core::prelude::v1::test;

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::git_data::{self, Field, Graph, Query, Running};
use folderfox_core::bench::{Dir, Rng, measure};

const COMMITS: usize = 3_000;
/// Every this many commits the hot file gets a new revision.
const HOT_EVERY: usize = 5;
const HOT_LINES: usize = 5_000;
const MANY_FILES: usize = 2_000;
const BIG_FILES: usize = 300;
const BIG_LINES: usize = 200;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git").arg("-C").arg(dir).args(args).status().expect("git");
    assert!(status.success(), "git {args:?}");
}

fn data(out: &mut String, text: &str) {
    write!(out, "data {}\n{text}\n", text.len()).unwrap();
}

fn commit(out: &mut String, branch: &str, mark: usize, subject: &str) {
    write!(out, "commit refs/heads/{branch}\nmark :{mark}\ncommitter Bench <bench@example.com> {} +0000\n", 1_700_000_000 + mark * 60)
        .unwrap();
    data(out, subject);
}

fn file(out: &mut String, path: &str, text: &str) {
    writeln!(out, "M 100644 inline {path}").unwrap();
    data(out, text);
}

fn big_text(version: usize, i: usize) -> String {
    (0..BIG_LINES).map(|l| format!("version {version} file {i} line {l}\n")).collect()
}

/// A history of `COMMITS` commits with a side branch every 50, ending in one
/// commit that rewrites `BIG_FILES` files.
fn stream() -> String {
    let mut out = String::new();
    let mut hot: Vec<String> = (0..HOT_LINES).map(|i| format!("line {i} of the first revision\n")).collect();
    let mut rng = Rng::new(5);
    commit(&mut out, "main", 1, "initial");
    file(&mut out, "hot.txt", &hot.concat());
    for i in 0..MANY_FILES {
        file(&mut out, &format!("many/file_{i:05}.txt"), &format!("file {i}\n"));
    }
    for i in 0..BIG_FILES {
        file(&mut out, &format!("big/file_{i:04}.txt"), &big_text(0, i));
    }
    let mut mark = 1;
    let mut n = 1;
    while n < COMMITS - 1 {
        let side = n.is_multiple_of(50).then(|| {
            mark += 1;
            commit(&mut out, "side", mark, &format!("side work {n}"));
            writeln!(out, "from :{}", mark - 1).unwrap();
            file(&mut out, &format!("side/{n}.txt"), "side\n");
            mark
        });
        mark += 1;
        n += 1;
        commit(&mut out, "main", mark, &format!("change {n}: update the report"));
        if let Some(side) = side {
            // The first parent is the commit before the side one.
            writeln!(out, "from :{}\nmerge :{side}", side - 1).unwrap();
            n += 1;
        }
        if n.is_multiple_of(HOT_EVERY) {
            for _ in 0..20 {
                let at = rng.next() as usize % HOT_LINES;
                hot[at] = format!("line {at} changed by commit {n}\n");
            }
            file(&mut out, "hot.txt", &hot.concat());
        } else {
            file(&mut out, &format!("work/{}.txt", n % 40), &format!("commit {n}\n"));
        }
    }
    mark += 1;
    commit(&mut out, "main", mark, "rewrite the big folder");
    for i in 0..BIG_FILES {
        file(&mut out, &format!("big/file_{i:04}.txt"), &big_text(1, i));
    }
    out.push_str("done\n");
    out
}

fn repository(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["fast-import", "--quiet", "--done"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("git fast-import");
    child.stdin.take().unwrap().write_all(stream().as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    git(dir, &["reset", "-q", "--hard"]);
    git(dir, &["gc", "-q"]);
}

#[test]
#[ignore = "benchmark"]
fn bench_git_data() {
    let dir = Dir::new("git");
    let repo = dir.path();
    repository(repo);

    // The check that runs before every command of git_data.
    measure("git_trust_check", 30, None, || assert!(crate::gitcmd::auto_query_allowed(repo)));
    let page = git_data::log(repo, git_data::PAGE).unwrap();
    assert_eq!(page.len(), git_data::PAGE);
    measure("git_log_500", 10, None, || git_data::log(repo, git_data::PAGE).unwrap().len());
    let history = |name: &str, query: Query, skip: usize| {
        measure(name, 10, None, || git_data::history(repo, &query, skip, &Running::default()).unwrap().len());
    };
    history("git_history_first_page", Query::default(), 0);
    history("git_history_page_at_2000", Query::default(), 2_000);
    history("git_history_all_branches", Query { all: true, ..Default::default() }, 0);
    history("git_history_search_message", Query { text: "change 1".into(), ..Default::default() }, 0);
    history("git_history_search_change", Query { text: "changed by".into(), field: Field::Change, ..Default::default() }, 0);
    history("git_history_of_file", Query { file: Some("hot.txt".into()), ..Default::default() }, 0);
    measure("git_graph_500_rows", 30, None, || {
        let mut graph = Graph::default();
        page.iter().map(|c| graph.add(c)).collect::<Vec<_>>()
    });

    let head = &page[0].hash;
    for (name, rel, count) in [("git_list_tree_root", "", 4), ("git_list_tree_2k", "many", MANY_FILES)] {
        assert!(git_data::list_tree(repo, head, rel).unwrap().0.len() >= count);
        measure(name, 10, None, || git_data::list_tree(repo, head, rel).unwrap().0.len());
    }

    assert_eq!(git_data::blame(repo, "hot.txt").unwrap().len(), HOT_LINES);
    measure(&format!("git_blame_5k_lines_{}_revisions", COMMITS / HOT_EVERY), 5, None, || {
        git_data::blame(repo, "hot.txt").unwrap().len()
    });

    let patch = git_data::commit_patch(repo, head, None).unwrap();
    let bytes = patch.data.len() as u64;
    measure("git_commit_patch_300_files", 10, Some(bytes), || git_data::commit_patch(repo, head, None).unwrap().data.len());
    measure("git_hunks_300_files", 10, Some(bytes), || git_data::hunks(&patch.data).len());

    let text: String = (0..100_000).map(|i| format!("uncommitted line {i}\n")).collect();
    std::fs::write(repo.join("hot.txt"), text).unwrap();
    let bytes = git_data::file_patch(repo, "hot.txt", false).unwrap().data.len() as u64;
    measure("git_file_patch_100k_lines", 10, Some(bytes), || {
        git_data::file_patch(repo, "hot.txt", false).unwrap().data.len()
    });

    // A trusted repository skips the reading of its settings. Trusting is
    // saved, so only with a config folder of the benchmarks' own.
    if std::env::var_os("FOLDERFOX_CONFIG_DIR").is_some() {
        crate::gitcmd::trust(repo).unwrap();
        measure("git_trust_check_trusted", 30, None, || assert!(crate::gitcmd::auto_query_allowed(repo)));
        measure("git_log_500_trusted", 10, None, || git_data::log(repo, git_data::PAGE).unwrap().len());
    } else {
        println!("\nBENCH-SKIP git_trusted: FOLDERFOX_CONFIG_DIR is not set");
    }
}
