//! Session-level retrieval evaluation using the production recall engine.
use crate::{
    recall::{self, Query},
    store::Store,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Instant,
};

pub const NOTICE: &str = "Retrieval recall only, not answer accuracy. Published memory-system scores often measure answer accuracy with a judge model and are not directly comparable.";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Recall(#[from] recall::RecallError),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("invalid LongMemEval input: {0}")]
    Invalid(String),
}
#[derive(Deserialize)]
struct Turn {
    role: String,
    content: String,
}
#[derive(Deserialize)]
struct Question {
    question_id: String,
    question_type: String,
    question: String,
    question_date: String,
    answer_session_ids: Vec<String>,
    haystack_session_ids: Vec<String>,
    haystack_dates: Vec<String>,
    haystack_sessions: Vec<Vec<Turn>>,
}
#[derive(Debug, Default, Serialize)]
pub struct Metrics {
    pub recall_any: f64,
    pub recall_all: f64,
    pub ndcg: f64,
}
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub questions: usize,
    pub seconds: f64,
    pub at_k: BTreeMap<usize, Metrics>,
}
#[derive(Debug, Serialize)]
pub struct Report {
    pub measurement: &'static str,
    pub notice: &'static str,
    pub excluded_abstentions: usize,
    pub total: Summary,
    pub by_question_type: BTreeMap<String, Summary>,
}
fn timestamp(date: &str) -> Result<i64, Error> {
    chrono::NaiveDateTime::parse_from_str(date, "%Y/%m/%d (%a) %H:%M")
        .map(|d| d.and_utc().timestamp())
        .map_err(|_| Error::Invalid(format!("invalid date: {date}")))
}
pub fn metrics(ranking: &[String], evidence: &BTreeSet<String>, k: usize) -> Metrics {
    let hits = ranking
        .iter()
        .take(k)
        .filter(|id| evidence.contains(*id))
        .count();
    let dcg: f64 = ranking
        .iter()
        .take(k)
        .enumerate()
        .filter(|(_, id)| evidence.contains(*id))
        .map(|(i, _)| 1.0 / ((i + 2) as f64).log2())
        .sum();
    let ideal: f64 = (0..k.min(evidence.len()))
        .map(|i| 1.0 / ((i + 2) as f64).log2())
        .sum();
    Metrics {
        recall_any: f64::from(hits > 0),
        recall_all: f64::from(hits == evidence.len()),
        ndcg: if ideal > 0.0 { dcg / ideal } else { 0.0 },
    }
}
fn accumulate(summary: &mut Summary, values: &BTreeMap<usize, Metrics>, seconds: f64) {
    summary.questions += 1;
    summary.seconds += seconds;
    for (&k, m) in values {
        let a = summary.at_k.entry(k).or_default();
        a.recall_any += m.recall_any;
        a.recall_all += m.recall_all;
        a.ndcg += m.ndcg;
    }
}
fn average(summary: &mut Summary) {
    if summary.questions > 0 {
        for m in summary.at_k.values_mut() {
            m.recall_any /= summary.questions as f64;
            m.recall_all /= summary.questions as f64;
            m.ndcg /= summary.questions as f64;
        }
    }
}
pub fn measure(path: &Path, ks: &[usize], limit: Option<usize>) -> Result<Report, Error> {
    let started = Instant::now();
    if ks.is_empty() || ks.contains(&0) {
        return Err(Error::Invalid("k must be positive".into()));
    }
    let questions: Vec<Question> = serde_json::from_slice(&fs::read(path)?)?;
    // Development aid: one JSON line per question (ranking, evidence and dates).
    let dump = std::env::var_os("ELO_LONGMEMEVAL_DUMP")
        .filter(|path| !path.is_empty())
        .map(fs::File::create)
        .transpose()?
        .map(std::cell::RefCell::new);
    let mut report = Report {
        measurement: "session retrieval",
        notice: NOTICE,
        excluded_abstentions: questions
            .iter()
            .filter(|q| q.question_id.ends_with("_abs"))
            .count(),
        total: Summary {
            at_k: ks.iter().map(|&k| (k, Metrics::default())).collect(),
            ..Summary::default()
        },
        by_question_type: BTreeMap::new(),
    };
    for q in questions
        .iter()
        .filter(|q| !q.question_id.ends_with("_abs"))
        .take(limit.unwrap_or(usize::MAX))
    {
        let start = Instant::now();
        let evidence: BTreeSet<_> = q.answer_session_ids.iter().cloned().collect();
        let sessions: BTreeSet<_> = q.haystack_session_ids.iter().cloned().collect();
        if evidence.is_empty()
            || !evidence.is_subset(&sessions)
            || q.haystack_dates.len() != q.haystack_sessions.len()
            || q.haystack_session_ids.len() != q.haystack_sessions.len()
        {
            return Err(Error::Invalid(format!(
                "inconsistent sessions or evidence in {}",
                q.question_id
            )));
        }
        let now = timestamp(&q.question_date)?;
        // Explicit temporary path only: never discover or open a workspace store.
        let temp = tempfile::tempdir()?;
        let mut store = Store::create_at(&temp.path().join("bench.db"))?;
        let transaction = store.conn.transaction()?;
        let mut mapping = BTreeMap::new();
        for (i, turns) in q.haystack_sessions.iter().enumerate() {
            let id = format!("session-{i:06}");
            let title = format!("Session {}", q.haystack_dates[i]);
            let body = turns
                .iter()
                .map(|t| format!("{}: {}", t.role, t.content))
                .collect::<Vec<_>>()
                .join("\n");
            let date = timestamp(&q.haystack_dates[i])?;
            transaction.execute("INSERT INTO items (id,kind,scope,title,body,origin,created_at,updated_at) VALUES (?1,'note','global',?2,?3,'import',?4,?4)", rusqlite::params![id,title,body,date])?;
            mapping.insert(id, q.haystack_session_ids[i].clone());
        }
        transaction.commit()?;
        let query = Query {
            text: q.question.clone(),
            limit: q.haystack_sessions.len(),
            ..Query::default()
        };
        let hits = match recall::recall(&store, &query, now) {
            Ok(hits) => hits,
            Err(recall::RecallError::EmptyQuery) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut seen = BTreeSet::new();
        let ranking: Vec<_> = hits
            .iter()
            .map(|h| mapping[&h.id].clone())
            .filter(|id| seen.insert(id.clone()))
            .collect();
        drop(store);
        temp.close()?;
        if let Some(dump) = &dump {
            use std::io::Write;
            let dates: BTreeMap<_, _> = q
                .haystack_session_ids
                .iter()
                .cloned()
                .zip(q.haystack_dates.iter().cloned())
                .collect();
            let line = serde_json::json!({
                "id": q.question_id, "type": q.question_type, "question": q.question,
                "date": q.question_date, "evidence": evidence,
                "evidence_dates": evidence.iter().map(|e| dates.get(e).cloned().unwrap_or_default()).collect::<Vec<_>>(),
                "top": ranking.iter().take(10).map(|r| (r.clone(), dates.get(r).cloned().unwrap_or_default())).collect::<Vec<_>>(),
            });
            writeln!(dump.borrow_mut(), "{line}")?;
        }
        let values = ks
            .iter()
            .map(|&k| (k, metrics(&ranking, &evidence, k)))
            .collect();
        let seconds = start.elapsed().as_secs_f64();
        accumulate(&mut report.total, &values, seconds);
        accumulate(
            report
                .by_question_type
                .entry(q.question_type.clone())
                .or_default(),
            &values,
            seconds,
        );
        if report.total.questions.is_multiple_of(50) {
            eprintln!(
                "LongMemEval: {} questions completed ({:.1}s)",
                report.total.questions,
                started.elapsed().as_secs_f64()
            );
        }
    }
    average(&mut report.total);
    for summary in report.by_question_type.values_mut() {
        average(summary);
    }
    report.total.seconds = started.elapsed().as_secs_f64();
    Ok(report)
}
impl Report {
    pub fn table(&self) -> String {
        let mut out = format!(
            "LongMemEval — session retrieval\n{}\nExcluded abstentions: {}\n",
            self.notice, self.excluded_abstentions
        );
        out.push_str("question_type                 questions   seconds   k recall_any@k recall_all@k   ndcg@k\n");
        for (name, s) in std::iter::once(("TOTAL", &self.total))
            .chain(self.by_question_type.iter().map(|(n, s)| (n.as_str(), s)))
        {
            for (k, m) in &s.at_k {
                out.push_str(&format!(
                    "{name:29} {:9} {:9.2} {k:3} {:12.4} {:12.4} {:8.4}\n",
                    s.questions, s.seconds, m.recall_any, m.recall_all, m.ndcg
                ));
            }
        }
        out
    }
}
pub fn run(
    path: &Path,
    ks: &[usize],
    limit: Option<usize>,
    json: Option<&Path>,
) -> Result<String, Error> {
    let report = measure(path, ks, limit)?;
    if let Some(path) = json {
        fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(report.table())
}
