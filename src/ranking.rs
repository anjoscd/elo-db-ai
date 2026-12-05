//! Real prompt ranking evidence, independent of eligibility and abstention.
use std::collections::BTreeMap;

use crate::bench::fixture::{Item, Kind};
use crate::config::Ranking;
use crate::store::Store;

#[derive(Debug, Clone, Default)]
pub struct Adjustment {
    pub use_bonus: f64,
    pub unused_penalty: f64,
    pub recent_bonus: f64,
}

impl Adjustment {
    pub fn total(&self) -> f64 {
        self.use_bonus - self.unused_penalty + self.recent_bonus
    }
}

impl Ranking {
    pub fn enabled(&self) -> bool {
        self.use_bonus != 0.0 || self.unused_penalty != 0.0 || self.recent_bonus != 0.0
    }
}

/// Usage evidence per item over the last 30 days: (used, delivery sessions).
pub type Evidence = BTreeMap<String, (bool, u64)>;

/// Missing or incompatible tables disable the whole adjustment, including recency.
pub fn load(
    store: &Store,
    items: &[Item],
    config: &Ranking,
    now: i64,
) -> BTreeMap<String, Adjustment> {
    if !config.enabled() {
        return BTreeMap::new();
    }
    match evidence(store, now) {
        Some(evidence) => adjust(items, config, &evidence, now),
        None => BTreeMap::new(),
    }
}

/// The aggregate read of the usage tables; `None` when they are missing or incompatible.
pub fn evidence(store: &Store, now: i64) -> Option<Evidence> {
    let query = || -> rusqlite::Result<Evidence> {
        // `item_access` is created on the first open: until then it counts as no access.
        let has_access: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='item_access')",
            [],
            |r| r.get(0),
        )?;
        let access = if has_access {
            "UNION ALL SELECT item_id, 1, 0 FROM item_access WHERE at BETWEEN ?1 AND ?2"
        } else {
            ""
        };
        let mut statement = store.conn.prepare(&format!(
            "WITH signals AS (
                SELECT item_id, 1 AS used, 0 AS sessions FROM auto_usage WHERE at BETWEEN ?1 AND ?2
                {access}
                UNION ALL SELECT item_id, 1, 0 FROM feedback WHERE verdict='good' AND at BETWEEN ?1 AND ?2
                UNION ALL SELECT item_id, 1, 0 FROM agent_feedback WHERE verdict='used' AND at BETWEEN ?1 AND ?2
                UNION ALL SELECT item_id, 0, COUNT(DISTINCT session_id) FROM injections
                    WHERE mode IN ('full','pointer') AND at BETWEEN ?1 AND ?2 GROUP BY item_id
            ) SELECT item_id, MAX(used), SUM(sessions) FROM signals GROUP BY item_id
            HAVING MAX(used) = 1 OR SUM(sessions) >= 5"
        ))?;
        let rows = statement
            .query_map(
                rusqlite::params![now.saturating_sub(30 * 86400), now],
                |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))),
            )?
            .collect();
        rows
    };
    query().ok()
}

/// Adjustments from already read evidence; recency is always computed from the items.
pub fn adjust(
    items: &[Item],
    config: &Ranking,
    evidence: &Evidence,
    now: i64,
) -> BTreeMap<String, Adjustment> {
    if !config.enabled() {
        return BTreeMap::new();
    }
    items
        .iter()
        .filter(|item| item.kind != Kind::Law)
        .map(|item| {
            let (used, sessions) = evidence.get(&item.id).copied().unwrap_or_default();
            let recent = matches!(item.kind, Kind::Decision | Kind::Note)
                && [&item.created_at, &item.updated_at].iter().any(|date| {
                    chrono::DateTime::parse_from_rfc3339(date).is_ok_and(|date| {
                        (now.saturating_sub(7 * 86400)..=now).contains(&date.timestamp())
                    })
                });
            (
                item.id.clone(),
                Adjustment {
                    use_bonus: if used { config.use_bonus } else { 0.0 },
                    unused_penalty: if !used && sessions >= 5 {
                        config.unused_penalty
                    } else {
                        0.0
                    },
                    recent_bonus: if recent { config.recent_bonus } else { 0.0 },
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_all_evidence_sessions_and_time_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create_at(&dir.path().join("elo.db")).unwrap();
        store.conn.execute_batch(crate::usage::ACCESS_SQL).unwrap();
        let now = 1_800_000_000;
        let mut items = crate::bench::load_fixture("bench/fixture/v0")
            .unwrap()
            .items;
        let base = items[0].clone();
        items = (0..10)
            .map(|n| {
                let mut item = base.clone();
                item.id = n.to_string();
                item.kind = Kind::Rule;
                item.created_at = "2020-01-01T00:00:00Z".into();
                item.updated_at = item.created_at.clone();
                item
            })
            .collect();
        for (table, extra, values, id) in [
            (
                "auto_usage",
                ",session_id,event_seq,kind,scope",
                ",'s',1,'rule','global'",
                "0",
            ),
            ("item_access", ",session_id", ",'s'", "1"),
            (
                "feedback",
                ",verdict,kind,scope",
                ",'good','rule','global'",
                "2",
            ),
            (
                "agent_feedback",
                ",session_id,event_seq,verdict",
                ",'s',1,'used'",
                "3",
            ),
        ] {
            store
                .conn
                .execute(
                    &format!("INSERT INTO {table}(item_id,at{extra}) VALUES (?1,?2{values})"),
                    rusqlite::params![id, now - 30 * 86400],
                )
                .unwrap();
        }
        for id in ["0", "4", "5", "6"] {
            for n in 0..5 {
                store.conn.execute("INSERT INTO injections(session_id,event_seq,item_id,mode,kind,scope,at) VALUES (?1,?2,?3,?4,'rule','global',?5)", rusqlite::params![if id == "5" { 0 } else { n }, n, id, if n % 2 == 0 { "full" } else { "pointer" }, if id == "6" { now - 30 * 86400 - 1 } else { now }]).unwrap();
            }
        }
        items[7].kind = Kind::Decision;
        items[7].created_at = chrono::DateTime::from_timestamp(now - 7 * 86400, 0)
            .unwrap()
            .to_rfc3339();
        items[8].kind = Kind::Note;
        items[8].updated_at = chrono::DateTime::from_timestamp(now, 0)
            .unwrap()
            .to_rfc3339();
        items[9].kind = Kind::Law;
        let config = Ranking::default();
        let result = load(&store, &items, &config, now);
        for id in ["0", "1", "2", "3"] {
            assert_eq!(result[id].total(), 0.05);
        }
        assert_eq!(result["4"].total(), -0.05);
        for id in ["5", "6"] {
            assert_eq!(result[id].total(), 0.0);
        }
        for id in ["7", "8"] {
            assert_eq!(result[id].total(), 0.03);
        }
        assert!(!result.contains_key("9"));
        assert!(load(
            &store,
            &items,
            &Ranking {
                use_bonus: 0.0,
                unused_penalty: 0.0,
                recent_bonus: 0.0
            },
            now
        )
        .is_empty());
        store.conn.execute_batch("DROP TABLE item_access").unwrap();
        // The optional table is read as no access: the other evidence still counts.
        assert!(!load(&store, &items, &config, now).is_empty());
        store
            .conn
            .execute_batch("CREATE TABLE item_access(wrong TEXT)")
            .unwrap();
        assert!(load(&store, &items, &config, now).is_empty());
    }

    #[test]
    fn ranking_configuration_defaults_and_validation() {
        let parse = |text: &str| crate::config::Config::parse(text, std::path::Path::new("test"));
        assert_eq!(parse("").unwrap().ranking.use_bonus, 0.05);
        for value in ["-1", "nan", "inf"] {
            for name in ["use_bonus", "unused_penalty", "recent_bonus"] {
                assert!(parse(&format!("[ranking]\n{name}={value}")).is_err());
            }
        }
        assert!(
            !parse("[ranking]\nuse_bonus=0\nunused_penalty=0\nrecent_bonus=0")
                .unwrap()
                .ranking
                .enabled()
        );
    }
}
