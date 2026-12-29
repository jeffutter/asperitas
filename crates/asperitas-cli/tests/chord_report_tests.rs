//! The `chord-corpus` report against the committed table, and a floor under its accuracy.

use asperitas_cli::chord_report::{report, run_corpus, score_corpus, Split};
use std::path::Path;

fn repo(path: &str) -> String {
    format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn accuracy_holds_and_the_committed_table_is_current() {
    let clips = score_corpus(&repo("audio/chords"), None).unwrap();
    for (split, total, floor) in [(Split::Dev, 22, 20), (Split::Holdout, 15, 13)] {
        let played = || {
            clips
                .iter()
                .filter(|c| c.label.split == split && c.label.root_played)
        };
        assert_eq!(played().count(), total, "{split:?}");
        let hits = played().filter(|c| c.hit(0)).count();
        assert!(hits >= floor, "{split:?}: {hits} of {total}, floor {floor}");
    }
    let committed = std::fs::read_to_string(repo("docs/reference/chord-root/table.md")).unwrap();
    assert!(
        report(&clips) == committed,
        "docs/reference/chord-root/table.md is stale; run \
         `cargo run --release -p asperitas-cli -- chord-corpus docs/reference/chord-root/table.md`"
    );
}

#[test]
fn one_split_can_be_scored_alone() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("dev.md");
    let text = run_corpus(
        &repo("audio/chords"),
        out.to_str().unwrap(),
        Some(Split::Dev),
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(out).unwrap(), text);
    assert!(text.contains("01_Gs_maj_p02") && !text.contains("holdout"));
}

#[test]
fn bad_corpora_are_refused_naming_the_cause() {
    let error = |dir: &Path| score_corpus(dir.to_str().unwrap(), None).err().unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(error(dir.path()).contains("labels.csv"));
    let header = "file,root,quality,bass,inverted,root_played,split\n";
    for (rows, want) in [
        ("", "no clips"),
        ("x.wav,H,maj,C,false,true,dev\n", "unknown root 'H'"),
        ("x.wav,C,maj,C,false,true,test\n", "bad row"),
        ("x.wav,C,maj,C,false,true,dev\n", "x.wav"),
    ] {
        std::fs::write(dir.path().join("labels.csv"), format!("{header}{rows}")).unwrap();
        let e = error(dir.path());
        assert!(e.contains(want), "{e}");
    }
}
