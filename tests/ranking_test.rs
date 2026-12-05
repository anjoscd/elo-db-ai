use elo_ctx::{
    config::Config,
    hook,
    live::load_items,
    store::{NewItem, Store},
};
use serde_json::json;

#[test]
fn live_ranking_and_explain_share_usage_adjustments() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    std::fs::write(
        dir.path().join("elo.toml"),
        "[workspace]\nfull_min_score=0\n",
    )
    .unwrap();
    for id in ["A", "B"] {
        store
            .insert_item(&NewItem {
                id,
                kind: "rule",
                scope: "global",
                title: "Rule",
                body: "Short rule body.",
                origin: "user",
            })
            .unwrap();
    }
    store
        .conn
        .execute(
            "UPDATE items SET triggers=?1",
            [json!({"keywords":["ranking"],"paths":[],"always":true}).to_string()],
        )
        .unwrap();
    store
        .conn
        .execute(
            "INSERT INTO item_access VALUES ('old','B',?1)",
            [elo_ctx::store::now_seconds()],
        )
        .unwrap();
    let output = hook::prepare(
        "user-prompt-submit",
        &json!({"cwd":dir.path(),"session_id":"new","prompt":"ranking"}).to_string(),
    )
    .unwrap()
    .unwrap();
    assert!(
        output.find("B:").unwrap() < output.find("A:").unwrap(),
        "{output}"
    );
    let items = load_items(&store).unwrap();
    let item = items.iter().find(|item| item.id == "B").unwrap();
    let report = elo_ctx::explain::item_report(dir.path(), &Config::default(), item);
    assert!(
        report.contains("ranking: use=+0.050 unused=-0.000 recent=+0.000 total=+0.050"),
        "{report}"
    );
}
