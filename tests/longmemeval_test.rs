use elo_ctx::bench::longmemeval::{measure, metrics};
use std::{collections::BTreeSet, path::PathBuf, process::Command};
fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/longmemeval.json")
}
#[test]
fn retrieval_metrics_and_filtering() {
    let report = measure(&fixture(), &[1, 2, 5], None).unwrap();
    assert_eq!(report.total.questions, 2);
    assert_eq!(report.excluded_abstentions, 1);
    assert_eq!(report.by_question_type.len(), 2);
    assert_eq!(report.total.at_k[&1].recall_any, 1.0);
    assert_eq!(report.total.at_k[&1].recall_all, 0.5);
    assert_eq!(report.total.at_k[&2].recall_all, 1.0);
    assert_eq!(report.total.at_k[&2].ndcg, 1.0);
    assert_eq!(
        measure(&fixture(), &[5], Some(1)).unwrap().total.questions,
        1
    );
    assert_eq!(
        measure(&fixture(), &[5], Some(0)).unwrap().total.questions,
        0
    );
    assert!(measure(&fixture(), &[0], None).is_err());
    assert!(report.table().contains("not answer accuracy"));
}
#[test]
fn binary_ndcg_uses_rank_discount_and_missing_evidence() {
    let evidence = BTreeSet::from(["a".into(), "b".into()]);
    let m = metrics(&["x".into(), "a".into()], &evidence, 2);
    assert_eq!(m.recall_any, 1.0);
    assert_eq!(m.recall_all, 0.0);
    assert!((m.ndcg - (1.0 / 3f64.log2()) / (1.0 + 1.0 / 3f64.log2())).abs() < 1e-12);
    assert_eq!(metrics(&[], &evidence, 5).ndcg, 0.0);
}
#[test]
fn cli_never_opens_creates_or_migrates_workspace_store() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let data = temp.path().join(".elo");
    std::fs::create_dir(&data).unwrap();
    let db = data.join("elo.db");
    std::fs::write(&db, b"invalid database sentinel").unwrap();
    let json = temp.path().join("result.json");
    let output = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(&child)
        .args(["bench", "--longmemeval"])
        .arg(fixture())
        .arg("--json")
        .arg(&json)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read(&db).unwrap(), b"invalid database sentinel");
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&child).unwrap().count(), 0);
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    assert_eq!(report["total"]["questions"], 2);
    assert!(report["total"]["at_k"].get("5").is_some());
    assert!(report["total"]["at_k"].get("10").is_some());
    let output = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(&child)
        .args(["bench", "--longmemeval"])
        .arg(fixture())
        .args(["--k", "1,2", "--limit", "1"])
        .output()
        .unwrap();
    assert!(output.status.success());
    std::fs::remove_dir_all(data).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(temp.path())
        .args(["bench", "--longmemeval"])
        .arg(fixture())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!temp.path().join(".elo").exists());
}

#[test]
fn annotations_are_not_searchable_and_invalid_evidence_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("input.json");
    let mut input: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture()).unwrap()).unwrap();
    input[0]["question"] = "unused secret".into();
    std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    let report = measure(&path, &[5], Some(1)).unwrap();
    assert_eq!(report.total.at_k[&5].recall_any, 0.0);
    input[0]["answer_session_ids"] = serde_json::json!(["missing"]);
    std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    assert!(measure(&path, &[5], None)
        .unwrap_err()
        .to_string()
        .contains("inconsistent"));
}

#[test]
fn progress_and_temporary_store_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let stores = temp.path().join("stores");
    std::fs::create_dir(&stores).unwrap();
    let input: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture()).unwrap()).unwrap();
    let path = temp.path().join("input.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![input[0].clone(); 50]).unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(temp.path())
        .env("TMPDIR", &stores)
        .env("TMP", &stores)
        .env("TEMP", &stores)
        .args(["bench", "--longmemeval"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("50 questions completed"));
    assert_eq!(std::fs::read_dir(stores).unwrap().count(), 0);
}

#[test]
fn repeated_session_ids_count_only_once_before_cutoffs() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("input.json");
    let input: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture()).unwrap()).unwrap();
    let mut q = input[2].clone();
    q["haystack_session_ids"] = serde_json::json!(["a", "a", "b"]);
    q["haystack_sessions"] = serde_json::json!([[{"role":"user","content":"cobalt"}],[{"role":"user","content":"cobalt"}],[{"role":"user","content":"cobalt"}]]);
    std::fs::write(&path, serde_json::to_vec(&vec![q]).unwrap()).unwrap();
    let report = measure(&path, &[1, 2], None).unwrap();
    assert_eq!(report.total.at_k[&1].recall_all, 0.0);
    assert_eq!(report.total.at_k[&2].recall_all, 1.0);
    assert_eq!(report.total.at_k[&2].ndcg, 1.0);
}
