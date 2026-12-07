//! Time expressions in a query ("last week", "two weeks ago", "in March", "semana passada",
//! "há 3 dias", "em março de 2024"). A query that names a time is about items recorded near
//! that time: `elo recall` adds closeness to that window to the score (LongMemEval, Wu et al.
//! 2024: time-aware retrieval). Deterministic and local: no model, only words, the instant
//! `now` and the user's UTC offset (calendar days, weeks and months are local ones).
use chrono::{Datelike, Duration, Months, NaiveDate, Weekday};
use unicode_normalization::UnicodeNormalization;

const DAY: i64 = 86_400;

/// A time window named by the query, in unix seconds, and the query words it used.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// First second inside the window.
    pub start: i64,
    /// Last second inside the window.
    pub end: i64,
    /// Outside the window, closeness halves roughly every `tolerance × ln 2` seconds.
    pub tolerance: i64,
    /// Words of the expression, lowercase and without accents.
    pub words: Vec<String>,
    /// Words of month expressions that named no valid time ("from July 2024 to October
    /// 2023"): not subject words either.
    pub ignored: Vec<String>,
}

impl Window {
    /// 1.0 inside the window; outside it, `exp(-distance / tolerance)`.
    pub fn closeness(&self, at: i64) -> f64 {
        let distance = if at < self.start {
            self.start.saturating_sub(at)
        } else if at > self.end {
            at.saturating_sub(self.end)
        } else {
            return 1.0;
        };
        (-(distance as f64) / self.tolerance.max(1) as f64).exp()
    }

    /// The span outside which closeness is below `minimum` (for an SQL prefilter).
    pub fn reach(&self, minimum: f64) -> (i64, i64) {
        // Rounded up, plus a second: the SQL prefilter must never cut an item that the
        // closeness test would keep.
        let margin =
            (-(minimum.clamp(1e-9, 1.0)).ln() * self.tolerance.max(1) as f64).ceil() as i64;
        let margin = margin.saturating_add(1);
        (
            self.start.saturating_sub(margin),
            self.end.saturating_add(margin),
        )
    }
}

fn fold(word: &str) -> String {
    word.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Words with their original spelling and their folded form (lowercase, no accents).
fn tokens(text: &str) -> Vec<(String, String)> {
    let normalized: String = text.nfc().collect();
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| (w.to_string(), fold(w)))
        .collect()
}

fn number(word: &str) -> Option<u32> {
    if let Ok(n) = word.parse::<u32>() {
        return (1..=10_000).contains(&n).then_some(n);
    }
    Some(match word {
        "a" | "an" | "one" | "um" | "uma" => 1,
        "two" | "couple" | "dois" | "duas" => 2,
        "three" | "few" | "tres" | "alguns" | "algumas" => 3,
        "four" | "quatro" => 4,
        "five" | "cinco" => 5,
        "six" | "seis" => 6,
        "seven" | "sete" => 7,
        "eight" | "oito" => 8,
        "nine" | "nove" => 9,
        "ten" | "dez" => 10,
        "eleven" | "onze" => 11,
        "twelve" | "doze" => 12,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Day,
    Week,
    Month,
    Year,
}

fn unit(word: &str) -> Option<Unit> {
    Some(match word {
        "day" | "days" | "dia" | "dias" => Unit::Day,
        "week" | "weeks" | "semana" | "semanas" => Unit::Week,
        "month" | "months" | "mes" | "meses" => Unit::Month,
        "year" | "years" | "ano" | "anos" => Unit::Year,
        _ => return None,
    })
}

fn plural_unit(word: &str) -> bool {
    matches!(
        word,
        "days" | "weeks" | "months" | "years" | "dias" | "semanas" | "meses" | "anos"
    )
}

/// `date` moved back by `n` units on the calendar.
fn back(date: NaiveDate, n: u32, unit: Unit) -> Option<NaiveDate> {
    match unit {
        Unit::Day => date.checked_sub_signed(Duration::days(n.into())),
        Unit::Week => date.checked_sub_signed(Duration::days(7 * i64::from(n))),
        Unit::Month => date.checked_sub_months(Months::new(n)),
        Unit::Year => date.checked_sub_months(Months::new(n.checked_mul(12)?)),
    }
}

fn weekday(word: &str) -> Option<Weekday> {
    Some(match word {
        "monday" | "segunda" => Weekday::Mon,
        "tuesday" | "terca" => Weekday::Tue,
        "wednesday" | "quarta" => Weekday::Wed,
        "thursday" | "quinta" => Weekday::Thu,
        "friday" | "sexta" => Weekday::Fri,
        "saturday" | "sabado" => Weekday::Sat,
        "sunday" | "domingo" => Weekday::Sun,
        _ => return None,
    })
}

const EN_MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const PT_MONTHS: [&str; 12] = [
    "janeiro",
    "fevereiro",
    "marco",
    "abril",
    "maio",
    "junho",
    "julho",
    "agosto",
    "setembro",
    "outubro",
    "novembro",
    "dezembro",
];

/// How a month name relates to the time asked: the month itself, or from it until now.
#[derive(Clone, Copy, PartialEq)]
enum Relation {
    In,
    Since,
}

/// A month name at `i`, only in a time context, since month names are also names and common
/// words ("Ask August", "may I", "marco do projeto"): a preposition of time before it or a year
/// after it. Inside a range ("from July to October") the second month follows `to`/`a`.
/// "may", "march" and "marco" (without the cedilla) never take "of", "de" or "no" alone.
/// "since July", "desde julho" and a lone "from July" mean from that month until now; other
/// relations ("before", "after", "until" outside a range) are not read as a month.
fn month_at(words: &[(String, String)], i: usize, in_range: bool) -> Option<(u32, Relation)> {
    let (original, folded) = words.get(i)?;
    let before = i
        .checked_sub(1)
        .and_then(|j| words.get(j))
        .map(|t| t.1.as_str());
    let year_after = year_at(words, i + 1).is_some();
    let (start, anchored) = expression_start(words, i, in_range);
    // Inside a range the second month follows "to"/"a", maybe after a day or a part of it.
    let range_word = in_range
        && matches!(
            start
                .checked_sub(1)
                .and_then(|j| words.get(j))
                .map(|t| t.1.as_str()),
            Some("to" | "through" | "until" | "a" | "ate")
        );
    // "before July 2024", "after July", "until July", "antes de julho", "depois de julho":
    // relations this window cannot express are not read as the month itself.
    let relation_word = |j: usize| {
        words.get(j).is_some_and(|t| {
            matches!(
                t.1.as_str(),
                "before" | "after" | "until" | "till" | "by" | "antes" | "depois" | "apos" | "ate"
            )
        })
    };
    let unsupported = !range_word
        && (start.checked_sub(1).is_some_and(relation_word)
            || (start >= 2
                && matches!(words[start - 1].1.as_str(), "de" | "do" | "dos" | "of")
                && relation_word(start - 2)));
    if unsupported {
        return None;
    }
    let (m, ambiguous, strong_in, since, weak_in) =
        if let Some(m) = PT_MONTHS.iter().position(|m| m == folded) {
            let cedilla = original.contains(['ç', 'Ç']);
            (
                m,
                folded == "marco" && !cedilla,
                matches!(before, Some("em" | "durante")),
                matches!(before, Some("desde")),
                matches!(before, Some("de" | "no" | "do")),
            )
        } else {
            let m = EN_MONTHS.iter().position(|m| m == folded)?;
            (
                m,
                matches!(folded.as_str(), "may" | "march"),
                matches!(before, Some("in" | "during" | "early" | "late" | "mid")),
                matches!(before, Some("since" | "from")),
                // "of" alone is weak; after a day ("the 15th of March") it is a date.
                matches!(before, Some("of"))
                    && i.checked_sub(2)
                        .and_then(|j| words.get(j))
                        .is_some_and(|t| day_number(&t.1)),
            )
        };
    // "since the beginning of July", "desde o início de julho": the relation before the start.
    let since = since
        || (start < i
            && matches!(
                start
                    .checked_sub(1)
                    .and_then(|j| words.get(j))
                    .map(|t| t.1.as_str()),
                Some("since" | "from" | "desde")
            ));
    let month = m as u32 + 1;
    // "the 15th of March", "15 de marco", "early July": a day or a part of the month
    // before it makes it a date, even for the ambiguous ones.
    let dated = anchored;
    if since && !in_range {
        return Some((month, Relation::Since));
    }
    (year_after || range_word || strong_in || since || dated || (weak_in && !ambiguous))
        .then_some((month, Relation::In))
}

/// Where a month expression starts, crossing a day ("the 15th of March", "o dia 15 de
/// março"), a part of the month ("early July", "the end of July", "meados de julho") and
/// their articles; and whether a day or a part was crossed (which makes the month a date).
/// `in_range`: reading the end of a range, so a bare day before "may"/"march" may lean on
/// the month before the connector ("July 2022 to 15 March"); outside a range it may not
/// ("the march to 10 may take years").
fn expression_start(words: &[(String, String)], i: usize, in_range: bool) -> (usize, bool) {
    let w = |j: usize| words.get(j).map(|t| t.1.as_str());
    let mut start = i;
    let mut anchored = false;
    for _ in 0..4 {
        let Some(prev) = start.checked_sub(1).and_then(w) else {
            break;
        };
        let before_prev = start.checked_sub(2).and_then(w);
        if matches!(prev, "of" | "de")
            && before_prev.is_some_and(|t| {
                day_number(t)
                    || matches!(
                        t,
                        "end"
                            | "beginning"
                            | "start"
                            | "middle"
                            | "fim"
                            | "inicio"
                            | "final"
                            | "meados"
                            | "comeco"
                    )
            })
        {
            start -= 2;
            anchored = true;
        } else if start == i
            && day_number(prev)
            && (!(matches!(w(i), Some("may" | "march"))
                || (w(i) == Some("marco")
                    && !words.get(i).is_some_and(|t| t.0.contains(['ç', 'Ç']))))
                || year_at(words, i + 1).is_some()
                // "July 2022 to 15 March": the end of a range that opened on a month.
                // An article may stand before the day ("to the 15 March", "ate o dia 15").
                || in_range && start
                    .checked_sub(2)
                    .and_then(|mut c| {
                        // Up to two: "ate o dia 15", "to the 15".
                        for _ in 0..2 {
                            if matches!(w(c), Some("the" | "o" | "dia" | "day")) {
                                c = c.checked_sub(1)?;
                            }
                        }
                        Some(c)
                    })
                    .is_some_and(|c| {
                        matches!(w(c), Some("to" | "through" | "until" | "a" | "ate"))
                            // The month (and its year) ends right before the connector.
                            && (c.saturating_sub(3)..c).any(|j| {
                                month_name(w(j))
                                    && year_at(words, j + 1).map_or(j, |(_, at)| at) + 1 == c
                            })
                    })
                // "15 March to 20 April 2022": the start of a range whose end is a date that
                // begins right after the connector.
                || (matches!(w(i + 1), Some("to" | "through" | "until" | "a" | "ate"))
                    && (i + 2..=i + 6)
                        .any(|j| month_name(w(j)) && expression_start(words, j, true).0 == i + 2)))
        {
            // "15 March 2024", "15 julho": a bare day right before the month.
            start -= 1;
            anchored = true;
        } else if matches!(prev, "early" | "late" | "mid") {
            start -= 1;
            anchored = true;
        } else if matches!(prev, "the" | "o" | "dia" | "day") && start < i {
            start -= 1;
        } else {
            break;
        }
    }
    (start, anchored)
}

/// A day of the month: "15", "15th", "1st", "2nd", "3rd".
fn day_number(word: &str) -> bool {
    let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &word[digits.len()..];
    matches!(suffix, "" | "st" | "nd" | "rd" | "th")
        && digits.parse::<u32>().is_ok_and(|d| (1..=31).contains(&d))
}

/// A four-digit year at `i`, or after "de"/"of" at `i`.
fn year_at(words: &[(String, String)], i: usize) -> Option<(i32, usize)> {
    let at = |j: usize| {
        words
            .get(j)
            .and_then(|t| t.1.parse::<i32>().ok())
            .filter(|y| (1900..=2200).contains(y) && words[j].1.len() == 4)
    };
    if let Some(y) = at(i) {
        return Some((y, i));
    }
    if matches!(words.get(i).map(|t| t.1.as_str()), Some("de" | "of")) {
        return at(i + 1).map(|y| (y, i + 1));
    }
    None
}

/// The most recent `month` that does not start after `limit` (a year and month).
fn latest(month: u32, limit: (i32, u32)) -> (i32, u32) {
    if month > limit.1 {
        (limit.0 - 1, month)
    } else {
        (limit.0, month)
    }
}

fn first_of(year: i32, month: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year, month, 1)
}

/// The last `day` strictly before `today` (a week back when today is that day).
fn last_weekday(today: NaiveDate, day: Weekday) -> Option<NaiveDate> {
    let back = (today.weekday().num_days_from_monday() + 7 - day.num_days_from_monday()) % 7;
    today.checked_sub_signed(Duration::days(if back == 0 { 7 } else { back.into() }))
}

/// A recognized expression: local dates [first, last] (or up to `now` when `until_now`),
/// the tolerance in days and the word span it used.
struct Found {
    first: NaiveDate,
    last: NaiveDate,
    until_now: bool,
    tolerance_days: i64,
    span: (usize, usize),
}

fn days(first: NaiveDate, last: NaiveDate, tolerance_days: i64, span: (usize, usize)) -> Found {
    Found {
        first,
        last,
        until_now: false,
        tolerance_days,
        span,
    }
}

fn since(first: NaiveDate, today: NaiveDate, tolerance_days: i64, span: (usize, usize)) -> Found {
    Found {
        first,
        last: today,
        until_now: true,
        tolerance_days,
        span,
    }
}

/// The whole calendar unit before the current one ("last week" is Monday to Sunday).
fn previous(today: NaiveDate, unit: Unit, span: (usize, usize)) -> Option<Found> {
    let (first, last, tolerance) = match unit {
        Unit::Day => {
            let d = back(today, 1, Unit::Day)?;
            (d, d, 1)
        }
        Unit::Week => {
            let monday = back(today, today.weekday().num_days_from_monday(), Unit::Day)?;
            (back(monday, 7, Unit::Day)?, back(monday, 1, Unit::Day)?, 2)
        }
        Unit::Month => {
            let this = first_of(today.year(), today.month())?;
            (back(this, 1, Unit::Month)?, back(this, 1, Unit::Day)?, 3)
        }
        Unit::Year => (
            NaiveDate::from_ymd_opt(today.year() - 1, 1, 1)?,
            NaiveDate::from_ymd_opt(today.year() - 1, 12, 31)?,
            15,
        ),
    };
    Some(days(first, last, tolerance, span))
}

/// The current calendar unit up to now ("this month" starts on the 1st).
fn current(today: NaiveDate, unit: Unit, span: (usize, usize)) -> Option<Found> {
    let first = match unit {
        Unit::Day => today,
        Unit::Week => back(today, today.weekday().num_days_from_monday(), Unit::Day)?,
        Unit::Month => first_of(today.year(), today.month())?,
        Unit::Year => NaiveDate::from_ymd_opt(today.year(), 1, 1)?,
    };
    Some(since(first, today, 2, span))
}

/// Saturday and Sunday of the last weekend; on a Sunday, the weekend before.
fn last_weekend(today: NaiveDate, span: (usize, usize)) -> Option<Found> {
    let mut saturday = last_weekday(today, Weekday::Sat)?;
    if today.weekday() == Weekday::Sun {
        saturday = back(saturday, 7, Unit::Day)?;
    }
    let sunday = saturday.checked_add_signed(Duration::days(1))?;
    Some(days(saturday, sunday, 1, span))
}

/// `skipped` collects the words of month expressions that named no valid time.
fn recognize(
    words: &[(String, String)],
    today: NaiveDate,
    skipped: &mut Vec<usize>,
) -> Option<Found> {
    let w = |i: usize| words.get(i).map(|t| t.1.as_str());
    // Words of a month expression that named no valid time are not read again.
    let mut skip_to = 0;
    for i in 0..words.len() {
        if i < skip_to {
            continue;
        }
        let here = words[i].1.as_str();
        // "N units ago" / "N units atrás": that day, tolerant in proportion to the distance.
        if let (Some(n), Some(u)) = (number(here), w(i + 1).and_then(unit)) {
            if matches!(w(i + 2), Some("ago" | "atras")) {
                let d = back(today, n, u)?;
                let distance = (today - d).num_days();
                return Some(days(d, d, 1 + distance / 4, (i, i + 2)));
            }
        }
        // "há N units", "faz N units"
        if matches!(here, "ha" | "faz") {
            if let (Some(n), Some(u)) = (w(i + 1).and_then(number), w(i + 2).and_then(unit)) {
                let d = back(today, n, u)?;
                let distance = (today - d).num_days();
                // "há 3 dias atrás" also uses the redundant "atrás".
                let last = if w(i + 3) == Some("atras") {
                    i + 3
                } else {
                    i + 2
                };
                return Some(days(d, d, 1 + distance / 4, (i, last)));
            }
        }
        // "past N units", "last N units", "últimos N dias", "in the past month": rolling.
        if matches!(
            here,
            "past" | "last" | "ultimos" | "ultimas" | "ultimo" | "ultima"
        ) {
            let (number_given, j) = match w(i + 1).and_then(number) {
                Some(n) => (Some(n), i + 2),
                None => (None, i + 1),
            };
            if let Some(u) = w(j).and_then(unit) {
                let plural = w(j).is_some_and(plural_unit);
                // "past weeks", "últimos dias": a few of them.
                let n = number_given.unwrap_or(if plural { 3 } else { 1 });
                if matches!(here, "last" | "ultimo" | "ultima") && n == 1 && !plural {
                    // "last week/month/year": the previous calendar unit.
                    return previous(today, u, (i, j));
                }
                let first = back(today, n, u)?;
                let span_days = (today - first).num_days();
                return Some(since(first, today, (span_days / 4).max(2), (i, j)));
            }
        }
        // "fim de semana passado", "final de semana passado"
        if matches!(here, "fim" | "final")
            && w(i + 1) == Some("de")
            && w(i + 2) == Some("semana")
            && matches!(w(i + 3), Some("passado" | "passada"))
        {
            return last_weekend(today, (i, i + 3));
        }
        // "semana passada", "mês passado", "ano passado"
        if matches!(w(i + 1), Some("passada" | "passado")) {
            if let Some(u) = unit(here) {
                return previous(today, u, (i, i + 1));
            }
        }
        // "sábado passado", "segunda-feira passada", "last Saturday": that whole day.
        if let Some(d) = weekday(here) {
            let feira = w(i + 1) == Some("feira");
            let after = if feira { i + 2 } else { i + 1 };
            if matches!(w(after), Some("passada" | "passado")) {
                let day = last_weekday(today, d)?;
                return Some(days(day, day, 1, (i, after)));
            }
            if i > 0 && w(i - 1) == Some("last") {
                let day = last_weekday(today, d)?;
                return Some(days(day, day, 1, (i - 1, i)));
            }
        }
        if here == "last" && w(i + 1) == Some("weekend") {
            return last_weekend(today, (i, i + 1));
        }
        match here {
            "yesterday" | "ontem" => return previous(today, Unit::Day, (i, i)),
            "anteontem" => {
                let d = back(today, 2, Unit::Day)?;
                return Some(days(d, d, 1, (i, i)));
            }
            "today" | "hoje" => return current(today, Unit::Day, (i, i)),
            "this" | "este" | "esta" | "nesta" | "neste" => {
                if let Some(u) = w(i + 1).and_then(unit) {
                    return current(today, u, (i, i + 1));
                }
            }
            "recently" | "recentemente" => {
                return Some(since(back(today, 30, Unit::Day)?, today, 7, (i, i)));
            }
            _ => {}
        }
        if let Some((m, relation)) = month_at(words, i, false) {
            let mut span = (i, i);
            match month_range(words, i, m, relation, today, &mut span) {
                Some(found) => return Some(found),
                None => {
                    let last = span.1;
                    skipped.extend(lead_in(words, span.0)..=last);
                    skip_to = last + 1;
                }
            }
        }
    }
    None
}

/// "in March", "March 2024", "março de 2024", "from July to October", "de julho a outubro
/// de 2023": whole months, the end resolved first and the start the latest one before it.
fn month_range(
    words: &[(String, String)],
    i: usize,
    m: u32,
    relation: Relation,
    today: NaiveDate,
    span: &mut (usize, usize),
) -> Option<Found> {
    let w = |j: usize| words.get(j).map(|t| t.1.as_str());
    let now = (today.year(), today.month());
    // The day or part of the month before it, and the preposition that made it a time
    // ("since", "desde", "in"), are part of it.
    let (start, _) = expression_start(words, i, false);
    let first_word = match start.checked_sub(1).and_then(w) {
        Some(
            "in" | "during" | "since" | "from" | "of" | "on" | "at" | "em" | "durante" | "desde"
            | "de" | "no" | "do" | "na",
        ) => start - 1,
        _ => start,
    };
    let mut last_word = i;
    let mut start_year = None;
    if let Some((y, at)) = year_at(words, i + 1) {
        start_year = Some(y);
        last_word = at;
    }
    let mut end = None;
    let mut explicit_end = false;
    if matches!(
        w(last_word + 1),
        Some("to" | "through" | "until" | "a" | "ate")
    ) {
        // The end month, maybe after a day or a part of it ("to the end of October", "a 20
        // de abril").
        let end_at = (last_word + 2..=last_word + 6).find(|&j| {
            month_at(words, j, true).is_some()
                && expression_start(words, j, true).0 == last_word + 2
        });
        if let Some((j, (m2, _))) = end_at.and_then(|j| month_at(words, j, true).map(|r| (j, r))) {
            let year2 = year_at(words, j + 1);
            let e = match (year2, start_year) {
                (Some((y, _)), _) => (y, m2),
                (None, Some(y)) => (if m2 < m { y + 1 } else { y }, m2),
                (None, None) => latest(m2, now),
            };
            end = Some(e);
            explicit_end = true;
            last_word = year2.map_or(j, |(_, at)| at);
        }
    }
    let (start, end) = match (start_year, end) {
        (Some(y), Some(e)) => ((y, m), e),
        (Some(y), None) => ((y, m), (y, m)),
        (None, Some(e)) => (latest(m, e), e),
        (None, None) => {
            let s = latest(m, now);
            (s, s)
        }
    };
    *span = (first_word, last_word);
    let first = first_of(start.0, start.1)?;
    if relation == Relation::Since && !explicit_end {
        // "since July": from that month until now.
        return (first <= today).then(|| since(first, today, 3, (first_word, last_word)));
    }
    let after = first_of(end.0, end.1)?.checked_add_months(Months::new(1))?;
    let last = back(after, 1, Unit::Day)?;
    // An inverted range ("from July 2024 to October 2023") names no time.
    (first <= last).then(|| days(first, last, 3, (first_word, last_word)))
}

/// How calendar days map to instants: UTC, a fixed offset in seconds east of UTC, or the
/// machine's time zone (with its daylight saving rules applied on each date).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Zone {
    #[default]
    Utc,
    Fixed(i32),
    Local,
}

impl Zone {
    /// The calendar date of the instant `now` in this zone.
    pub fn today(self, now: i64) -> Option<NaiveDate> {
        let utc = chrono::DateTime::from_timestamp(now, 0)?;
        Some(match self {
            Zone::Utc => utc.date_naive(),
            Zone::Fixed(offset) => utc
                .checked_add_signed(Duration::seconds(offset.into()))?
                .date_naive(),
            Zone::Local => utc.with_timezone(&chrono::Local).date_naive(),
        })
    }

    /// The instant a local `date` starts (the first valid local time on a gap day).
    fn midnight(self, date: NaiveDate) -> Option<i64> {
        let naive = date.and_hms_opt(0, 0, 0)?;
        match self {
            Zone::Utc => Some(naive.and_utc().timestamp()),
            Zone::Fixed(offset) => Some(
                naive
                    .and_utc()
                    .timestamp()
                    .saturating_sub(i64::from(offset)),
            ),
            Zone::Local => {
                use chrono::TimeZone;
                (0..4).find_map(|hour| {
                    chrono::Local
                        .from_local_datetime(&date.and_hms_opt(hour, 0, 0)?)
                        .earliest()
                        .map(|t| t.timestamp())
                })
            }
        }
    }
}

/// The start of an expression with the little words that only lead into it ("in the last
/// week", "na semana passada", "during the past month"), at most two.
fn lead_in(words: &[(String, String)], start: usize) -> usize {
    let mut first = start;
    while first > 0 && start - first < 2 {
        let before = words[first - 1].1.as_str();
        if !matches!(
            before,
            "in" | "the"
                | "during"
                | "over"
                | "within"
                | "on"
                | "em"
                | "na"
                | "no"
                | "nos"
                | "nas"
                | "durante"
                | "ao"
                | "longo"
        ) {
            break;
        }
        first -= 1;
    }
    first
}

/// Finds the first time expression in `text`, relative to `now` (unix seconds), on the
/// calendar of `zone`.
/// The skipped words, one empty string between two separate stretches, so each stretch
/// leaves the text on its own.
fn spans(words: &[(String, String)], skipped: &[usize]) -> Vec<String> {
    let mut out = Vec::new();
    for (n, &j) in skipped.iter().enumerate() {
        if n > 0 && skipped[n - 1] + 1 != j {
            out.push(String::new());
        }
        out.push(words[j].1.clone());
    }
    out
}

/// A month name, English or Portuguese (folded).
fn month_name(word: Option<&str>) -> bool {
    word.is_some_and(|t| EN_MONTHS.contains(&t) || PT_MONTHS.contains(&t))
}

/// Words of month expressions that named no valid time, for a text with no window at all:
/// they still leave the strict match ("from July 2024 to October 2023").
pub fn ignored_words(text: &str, now: i64, zone: Zone) -> Vec<String> {
    let Some(today) = zone.today(now) else {
        return Vec::new();
    };
    let words = tokens(text);
    let mut skipped = Vec::new();
    let _ = recognize(&words, today, &mut skipped);
    spans(&words, &skipped)
}

pub fn parse(text: &str, now: i64, zone: Zone) -> Option<Window> {
    let today = zone.today(now)?;
    let words = tokens(text);
    let mut skipped = Vec::new();
    let found = recognize(&words, today, &mut skipped)?;
    let start = zone.midnight(found.first)?;
    let end = if found.until_now {
        now
    } else {
        zone.midnight(found.last.checked_add_signed(Duration::days(1))?)?
            .saturating_sub(1)
    };
    Some(Window {
        start,
        end: end.max(start),
        tolerance: found.tolerance_days.max(1).saturating_mul(DAY),
        words: words[lead_in(&words, found.span.0)..=found.span.1]
            .iter()
            .map(|t| t.1.clone())
            .collect(),
        ignored: spans(&words, &skipped),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(date: &str) -> i64 {
        NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
    }
    fn day(ts: i64) -> String {
        chrono::DateTime::from_timestamp(ts, 0)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string()
    }
    fn bounds(text: &str, now: &str) -> (String, String) {
        let w = parse(text, at(now), Zone::Utc).unwrap();
        (day(w.start), day(w.end))
    }
    fn pair(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    #[test]
    fn days_and_weekdays_are_exact() {
        // 2023-03-09 is a Thursday.
        assert_eq!(
            bounds("jewelry last Saturday", "2023-03-09"),
            pair("2023-03-04", "2023-03-04")
        );
        assert_eq!(
            bounds("o que mudou ontem", "2023-03-09"),
            pair("2023-03-08", "2023-03-08")
        );
        assert_eq!(
            bounds("segunda-feira passada", "2023-03-09"),
            pair("2023-03-06", "2023-03-06")
        );
        assert_eq!(
            bounds("last weekend", "2023-03-09"),
            pair("2023-03-04", "2023-03-05")
        );
        // On a Sunday, "last weekend" is the previous one.
        assert_eq!(
            bounds("last weekend", "2023-03-12"),
            pair("2023-03-04", "2023-03-05")
        );
        let w = parse(
            "which book did I finish a week ago",
            at("2023-03-09"),
            Zone::Utc,
        )
        .unwrap();
        assert_eq!(day(w.start), "2023-03-02");
        assert!(w.closeness(at("2023-03-02")) == 1.0);
        assert!(w.closeness(at("2023-01-10")) < 0.01);
    }

    #[test]
    fn calendar_units_follow_the_calendar() {
        // 2026-12-06 is a Sunday: last week is Monday 23/11 to Sunday 29/11.
        assert_eq!(
            bounds("semana passada", "2026-12-06"),
            pair("2026-11-23", "2026-11-29")
        );
        assert_eq!(
            bounds("last month", "2026-03-01"),
            pair("2026-02-01", "2026-02-28")
        );
        assert_eq!(
            bounds("this month", "2026-03-01"),
            pair("2026-03-01", "2026-03-01")
        );
        assert_eq!(
            bounds("ano passado", "2026-12-06"),
            pair("2025-01-01", "2025-12-31")
        );
        assert_eq!(
            bounds("this year", "2026-12-06"),
            pair("2026-01-01", "2026-12-06")
        );
        assert_eq!(
            bounds("in the past two months", "2026-03-31"),
            pair("2026-01-31", "2026-03-31")
        );
        assert_eq!(
            bounds("nos últimos 3 dias", "2026-12-06"),
            pair("2026-12-03", "2026-12-06")
        );
        assert_eq!(
            bounds("nos últimos dias", "2026-12-06"),
            pair("2026-12-03", "2026-12-06")
        );
        assert_eq!(
            bounds("no último mês", "2026-12-06"),
            pair("2026-11-01", "2026-11-30")
        );
        // Monday 2026-12-07: the weekend before is 05-06/12, not a point a week back.
        assert_eq!(
            bounds("fim de semana passado", "2026-12-07"),
            pair("2026-12-05", "2026-12-06")
        );
    }

    #[test]
    fn months_years_and_ranges() {
        assert_eq!(
            bounds("appointments in March", "2023-05-05"),
            pair("2023-03-01", "2023-03-31")
        );
        assert_eq!(
            bounds("in july", "2023-05-05"),
            pair("2022-07-01", "2022-07-31")
        );
        assert_eq!(
            bounds("what did I do in December", "2023-05-05"),
            pair("2022-12-01", "2022-12-31")
        );
        assert_eq!(
            bounds("from July to October", "2023-11-01"),
            pair("2023-07-01", "2023-10-31")
        );
        // In August, the last October is in 2022, so July is July 2022.
        assert_eq!(
            bounds("from July to October", "2023-08-15"),
            pair("2022-07-01", "2022-10-31")
        );
        assert_eq!(
            bounds("from November to February", "2023-12-15"),
            pair("2022-11-01", "2023-02-28")
        );
        assert_eq!(
            bounds("em março de 2024", "2026-12-06"),
            pair("2024-03-01", "2024-03-31")
        );
        assert_eq!(
            bounds("EM MARÇO", "2026-12-06"),
            pair("2026-03-01", "2026-03-31")
        );
        assert_eq!(
            bounds("March 2024 decisions", "2026-12-06"),
            pair("2024-03-01", "2024-03-31")
        );
        assert_eq!(
            bounds("de julho a outubro de 2023", "2026-12-06"),
            pair("2023-07-01", "2023-10-31")
        );
    }

    #[test]
    fn ambiguous_words_are_not_months() {
        let now = at("2023-05-05");
        assert!(parse("may I ask what we should march toward?", now, Zone::Utc).is_none());
        assert!(parse("the marco of the project", now, Zone::Utc).is_none());
        assert!(parse("definição de marco do projeto", now, Zone::Utc).is_none());
        assert!(parse("decisão sobre o gancho", now, Zone::Utc).is_none());
        assert!(parse("Ask August about the deploy", now, Zone::Utc).is_none());
        assert!(parse("send an email to May", now, Zone::Utc).is_none());
        assert!(parse("estado de marco do projeto", now, Zone::Utc).is_none());
        assert!(parse("no marco zero", now, Zone::Utc).is_none());
        assert!(parse("deploy before July", now, Zone::Utc).is_none());
        assert!(parse("the march of time", now, Zone::Utc).is_none());
        assert_eq!(
            parse("the 15th of march", now, Zone::Utc).map(|w| day(w.start)),
            Some("2023-03-01".to_string())
        );
        assert!(parse("from July 2024 to October 2023", now, Zone::Utc).is_none());
        // An invalid range is skipped whole; a later time in the sentence still counts.
        let w = parse(
            "from July 2024 to October 2023, and yesterday?",
            now,
            Zone::Utc,
        )
        .unwrap();
        assert_eq!(w.words, ["yesterday"]);
        assert_eq!(w.ignored, ["from", "july", "2024", "to", "october", "2023"]);
        for text in [
            "deploy before July 2024",
            "after July 2024",
            "until July 2024",
            "antes de julho de 2022",
            "depois de março de 2022",
            "before the 15th of March 2024",
            "antes de 15 de março de 2024",
            "until the end of July 2024",
            "before early July",
            "depois de 15 de março",
            "deploy before 15 March 2024",
            "antes de 15 março 2024",
        ] {
            assert!(parse(text, now, Zone::Utc).is_none(), "{text}");
        }
        // An explicit end equal to the start is that month, not "since".
        let w = parse("from July 2022 to July 2022", now, Zone::Utc).unwrap();
        assert_eq!(
            (day(w.start), day(w.end)),
            ("2022-07-01".into(), "2022-07-31".into())
        );
        // The day before "of" belongs to the expression.
        let w = parse("deploy on the 15th of March", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["on", "the", "15th", "of", "march"]);
        let w = parse("deploy em 15 de março", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["em", "15", "de", "marco"]);
        let w = parse("o que mudou no dia 15 de marco", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["no", "dia", "15", "de", "marco"]);
        assert!(parse("the march of time", now, Zone::Utc).is_none());
        assert!(parse("chapter 5 may be long", now, Zone::Utc).is_none());
        for text in ["antes do dia 15 de março", "depois do fim de julho"] {
            assert!(parse(text, now, Zone::Utc).is_none(), "{text}");
        }
        let w = parse("deploy at the end of July 2022", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["at", "the", "end", "of", "july", "2022"]);
        let w = parse("from July 2022 to the end of October 2022", now, Zone::Utc).unwrap();
        assert_eq!(
            (day(w.start), day(w.end)),
            ("2022-07-01".into(), "2022-10-31".into())
        );
        let w = parse("o que mudou em 15 março", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["em", "15", "marco"]);
        let w = parse("from 15 March to 20 April 2022", now, Zone::Utc).unwrap();
        assert_eq!(
            (day(w.start), day(w.end)),
            ("2022-03-01".into(), "2022-04-30".into())
        );
        let w = parse(
            "changes since July 2022 to improve May sales",
            now,
            Zone::Utc,
        )
        .unwrap();
        assert_eq!(day(w.start), "2022-07-01");
        assert!(!w.ignored.iter().any(|t| t == "improve" || t == "sales"));
        // A bare day before "may"/"march" outside a range is no date.
        for text in [
            "up to 5 may fail",
            "items 1 to 10 may break",
            "versions from 2 may break",
            "since 2 may not be enough",
            "item 2 marco a definir",
            "15 march to the station",
            "15 march to the station in April",
            "the march to 10 may take years",
            "deploy before July, a 5 may fail",
            "we may go to 15 march with July",
        ] {
            let w = parse(text, now, Zone::Utc);
            assert!(
                w.as_ref()
                    .is_none_or(|w| !w.words.iter().any(|t| t == "march" || t == "may")),
                "{text}"
            );
        }
        let w = parse(
            "what did I do in July to fix what may break",
            now,
            Zone::Utc,
        )
        .unwrap();
        assert_eq!(w.words, ["in", "july"]);
        // An unreadable range end takes its year out too, with or without a window.
        let w = parse(
            "deploy from July 2024 to October 2023, and yesterday?",
            now,
            Zone::Utc,
        )
        .unwrap();
        assert!(w.ignored.iter().any(|t| t == "2023"), "{:?}", w.ignored);
        assert!(parse("deploy from July 2024 to October 2023", now, Zone::Utc).is_none());
        assert!(
            ignored_words("deploy from July 2024 to October 2023", now, Zone::Utc)
                .iter()
                .any(|t| t == "october"),
        );
        // Two invalid ranges leave the text one at a time, the subject's "from 2023" stays.
        let text = "note from 2023: deploy from July 2024 to October 2023 and from May 2024 to January 2023";
        let ignored = ignored_words(text, now, Zone::Utc);
        assert!(ignored.iter().any(String::is_empty), "{ignored:?}");
        let left = crate::recall::without_words(text, &ignored);
        assert!(left.starts_with("note from 2023 deploy"), "{left}");
        let w = parse("de julho de 2022 ate o dia 15 marco", now, Zone::Utc).unwrap();
        assert_eq!(day(w.end), "2023-03-31");
        let w = parse("from July 2022 to the 15 March", now, Zone::Utc).unwrap();
        assert_eq!(day(w.end), "2023-03-31");
        let w = parse("item 2 marco a entregar em julho", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["em", "julho"]);
        let w = parse("from July 2022 to 15 March", now, Zone::Utc).unwrap();
        assert_eq!(
            (day(w.start), day(w.end)),
            ("2022-07-01".into(), "2023-03-31".into())
        );
        let w = parse("de 15 de março a 20 de abril de 2022", now, Zone::Utc).unwrap();
        assert_eq!(
            (day(w.start), day(w.end)),
            ("2022-03-01".into(), "2022-04-30".into())
        );
        let w = parse("deploy on 15 March 2022", now, Zone::Utc).unwrap();
        assert_eq!(w.words, ["on", "15", "march", "2022"]);
        // "since" before a part of the month still runs until now.
        for text in [
            "since the beginning of July 2022",
            "desde o início de julho de 2022",
        ] {
            let w = parse(text, now, Zone::Utc).unwrap();
            assert_eq!((day(w.start), w.end), ("2022-07-01".into(), now), "{text}");
        }
        // The whole invalid range is ignored, from its preposition and qualifiers on.
        let w = parse(
            "deploy from early July 2024 to October 2023 yesterday",
            now,
            Zone::Utc,
        )
        .unwrap();
        assert_eq!(
            w.ignored,
            ["from", "early", "july", "2024", "to", "october", "2023"]
        );
        // Since and a lone "from" run until now.
        for text in ["since July", "desde julho", "from July"] {
            let w = parse(text, now, Zone::Utc).unwrap();
            assert_eq!((day(w.start), w.end), ("2022-07-01".into(), now), "{text}");
        }
    }

    #[test]
    fn local_offset_moves_the_calendar_day() {
        // 2026-12-07 01:00 UTC is still 2026-12-06 22:00 in São Paulo (UTC-3).
        let now = at("2026-12-07") - 11 * 3600;
        let utc = parse("ontem", now, Zone::Utc).unwrap();
        let sp = parse("ontem", now, Zone::Fixed(-3 * 3600)).unwrap();
        assert_eq!(day(utc.start), "2026-12-06");
        assert_eq!(day(sp.start + 3 * 3600), "2026-12-05");
    }

    #[test]
    fn extremes_never_panic() {
        let w = Window {
            start: 0,
            end: 1,
            tolerance: DAY,
            words: vec![],
            ignored: vec![],
        };
        assert!(w.closeness(i64::MIN) >= 0.0);
        assert!(w.closeness(i64::MAX) >= 0.0);
        for text in [
            "last Saturday",
            "400 years ago",
            "ontem",
            "in March",
            "last week",
        ] {
            for zone in [
                Zone::Utc,
                Zone::Local,
                Zone::Fixed(i32::MAX),
                Zone::Fixed(i32::MIN),
            ] {
                let _ = parse(text, i64::MIN / 2, zone);
                let _ = parse(text, i64::MAX / 2, zone);
                let _ = parse(text, 0, zone);
            }
        }
    }
}
