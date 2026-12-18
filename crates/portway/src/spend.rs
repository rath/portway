//! What the day has cost, per model: the engines' own token counts added up
//! and priced.
//!
//! The `u` screen (and the web console's usage view) reads this straight out of the database rather than out of
//! the counters in memory, so it covers the whole local day even for a
//! dashboard that started a minute ago, and the written record is the only
//! place the two can be compared.
//!
//! Prices are supplied by the user in `portway.toml`. These are estimates,
//! not billing records. There is no built-in provider or price table.
//!
//! Three shapes of "not known" stay apart instead of folding into a zero:
//! a request whose answer carried no `usage` object is counted as blind and
//! left out of the sums, an answer whose engine reported no cache detail is
//! billed at the input rate and flagged, and a model the price table does not
//! name gets no cost at all rather than a free one.
//!
//! A request whose prompt passes its rates' long-context line is billed at
//! that line's rates for all of its tokens, the way a vendor that draws one
//! bills it; the rest of the row keeps the ordinary rates.
//!
//! A model is added up once per tier its requests named, because a
//! vendor bills a faster class at rates of its own: a tier the price table
//! does not name gets no cost either, rather than the standard one.

use std::path::Path;

use rusqlite::params;

use crate::logfmt;
use crate::store;

/// What the usage screen is measuring: four windows, each of which starts at a
/// local midnight, in the order the selector draws them.
///
/// `yesterday` is the whole of the day before and the only one that ends at a
/// midnight; the rest run to now, so `7 days` is today and the six days under
/// it rather than 168 hours — a spend question is asked about days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Today,
    Yesterday,
    Week,
    Month,
}

impl Range {
    /// Draw order, and the order the arrow keys walk.
    pub const ALL: [Range; 4] = [Range::Today, Range::Yesterday, Range::Week, Range::Month];

    /// What the selector calls it.
    pub fn label(self) -> &'static str {
        match self {
            Range::Today => "today",
            Range::Yesterday => "yesterday",
            Range::Week => "7 days",
            Range::Month => "30 days",
        }
    }

    /// The half-open window `[since, until)` this range names, measured from
    /// `now`.
    ///
    /// Every boundary is the local midnight of the day it starts, taken from
    /// that day: a clock change inside the window makes it an hour longer or
    /// shorter rather than moving its start.
    pub fn window(self, now: f64) -> (f64, f64) {
        let midnight = logfmt::midnight(now);
        match self {
            Range::Today => (midnight, now),
            // A second before today's midnight is yesterday, whatever length
            // the clocks gave that one.
            Range::Yesterday => (logfmt::midnight(midnight - 1.0), midnight),
            Range::Week => (logfmt::midnight_days_ago(now, 6), now),
            Range::Month => (logfmt::midnight_days_ago(now, 29), now),
        }
    }

    /// The name a URL or a JSON body uses for it.
    pub fn key(self) -> &'static str {
        match self {
            Range::Today => "today",
            Range::Yesterday => "yesterday",
            Range::Week => "week",
            Range::Month => "month",
        }
    }

    pub fn from_key(key: &str) -> Option<Range> {
        Range::ALL.into_iter().find(|range| range.key() == key)
    }

    /// The range `delta` steps away in `ALL`, wrapping at both ends.
    pub fn step(self, delta: isize) -> Range {
        let count = Range::ALL.len() as isize;
        let at = Range::ALL
            .iter()
            .position(|range| *range == self)
            .unwrap_or(0) as isize;
        Range::ALL[(at + delta).rem_euclid(count) as usize]
    }
}

use crate::config::Prices;
pub use crate::config::{Price, Rates};

/// Where the money went: the four parts of one model's bill, kept apart so
/// the screen can show which of them the day is actually made of.
#[derive(Clone, Copy, Debug, Default)]
pub struct Charge {
    /// The context that was prefilled, at the input rate.
    pub input: f64,
    /// The context the prefix cache served, at the cache rate.
    pub cache_read: f64,
    /// Total cache-write cost and its disjoint lifetime components.
    pub cache_write: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_write_30m: f64,
    pub cache_write_12h: f64,

    /// Everything the engine generated, thinking included, at the output rate.
    pub output: f64,
}

impl Charge {
    pub fn total(&self) -> f64 {
        self.input + self.cache_read + self.cache_write + self.output
    }
}

impl std::ops::Add for Charge {
    type Output = Charge;

    fn add(self, other: Charge) -> Charge {
        Charge {
            input: self.input + other.input,
            cache_read: self.cache_read + other.cache_read,
            output: self.output + other.output,
            cache_write: self.cache_write + other.cache_write,
            cache_write_5m: self.cache_write_5m + other.cache_write_5m,
            cache_write_1h: self.cache_write_1h + other.cache_write_1h,
            cache_write_30m: self.cache_write_30m + other.cache_write_30m,
            cache_write_12h: self.cache_write_12h + other.cache_write_12h,
        }
    }
}

/// One model's day in one tier: what the engines counted, and what it would
/// cost.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub model: String,
    /// The tier the requests named; `None` for the standard class.
    pub tier: Option<String>,
    pub requests: u64,
    /// The context every answer read, the cached part included.
    pub prompt: u64,
    /// The part a prefix cache served. An answer that reported no cache detail
    /// rides here at zero and is counted in `unreported`.
    pub cached: u64,
    pub cache_write: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_write_30m: u64,
    pub cache_write_12h: u64,
    /// Requests without a write total, with unknown lifetime, or fallback rates.
    pub write_unreported: u64,
    pub write_unknown: u64,
    pub write_fallback: u64,

    /// Answers that said nothing about their cache — the count that makes
    /// `cached` a floor rather than a fact.
    pub unreported: u64,
    pub completion: u64,
    /// The thinking inside `completion`, which is billed as output.
    pub reasoning: u64,
    /// Answers whose prompt passed their rates' long-context line, and so were
    /// charged whole at its rates. Zero where the rates draw no line.
    pub long: u64,
    /// `None` when no price row names this model, or this tier of it.
    pub charge: Option<Charge>,
}

/// How a model is named next to the tier it ran in: `model-a · tier-a`, and
/// the model alone for the standard class. One spelling for every screen.
pub fn label(model: &str, tier: Option<&str>) -> String {
    match tier {
        Some(tier) => format!("{model} · {tier}"),
        None => model.to_string(),
    }
}

impl Row {
    /// What the screens call the row.
    pub fn label(&self) -> String {
        label(&self.model, self.tier.as_deref())
    }

    /// What was prefilled at the base input rate rather than read from or
    /// written to the cache.
    pub fn uncached(&self) -> u64 {
        self.prompt
            .saturating_sub(self.cached)
            .saturating_sub(self.cache_write)
    }

    /// The share the prefix cache served, or `None` when nothing reported one.
    pub fn hit_rate(&self) -> Option<f64> {
        (self.prompt > 0 && self.unreported < self.requests)
            .then(|| self.cached as f64 / self.prompt as f64)
    }

    pub fn cost(&self) -> Option<f64> {
        self.charge.map(|charge| charge.total())
    }
}

/// A local day, added up. `blind` is what the sums are missing: requests whose
/// answer carried no `usage` object, `cut` of which ended early.
#[derive(Default, Debug, Clone)]
pub struct Table {
    pub since: f64,
    pub until: f64,
    /// When the first request inside the window that named a model was
    /// recorded, blind ones included; `None` when nothing was. A catalog fetch
    /// or a health probe names none and is not the day's work beginning.
    /// `starts` is what a title shows.
    pub first: Option<f64>,
    pub rows: Vec<Row>,
    /// The same columns as a model, pooled: what the day costs is one row of
    /// the same arithmetic, and the screen draws it with the same code.
    pub total: Row,
    /// Rows the price table does not price — a model it does not name, or a
    /// tier of one it does: their tokens are in `total`, their money is not.
    pub unpriced: usize,
    pub blind: u64,
    pub cut: u64,
}

impl Table {
    /// Nothing was recorded in the window — said apart from a database that
    /// could not be read at all.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn cost(&self) -> Option<f64> {
        self.total.cost()
    }

    /// Where the window a title describes begins. A day in progress starts at
    /// its first request rather than at midnight: the hours before it were
    /// not used, and `00:00:00 .. now` says nothing about when the work
    /// began. Every other range keeps its midnight, since `7 days` that
    /// started last Thursday would misname the window it adds up.
    pub fn starts(&self, range: Range) -> f64 {
        match (range, self.first) {
            (Range::Today, Some(first)) => first,
            _ => self.since,
        }
    }

    fn absorb(&mut self, row: &Row) {
        let total = &mut self.total;
        total.model = "total".to_string();
        total.requests = total.requests.saturating_add(row.requests);
        total.prompt = total.prompt.saturating_add(row.prompt);
        total.cached = total.cached.saturating_add(row.cached);
        total.cache_write = total.cache_write.saturating_add(row.cache_write);
        total.cache_write_5m = total.cache_write_5m.saturating_add(row.cache_write_5m);
        total.cache_write_1h = total.cache_write_1h.saturating_add(row.cache_write_1h);
        total.cache_write_30m = total.cache_write_30m.saturating_add(row.cache_write_30m);
        total.cache_write_12h = total.cache_write_12h.saturating_add(row.cache_write_12h);
        total.write_unreported = total.write_unreported.saturating_add(row.write_unreported);
        total.write_unknown = total.write_unknown.saturating_add(row.write_unknown);
        total.write_fallback = total.write_fallback.saturating_add(row.write_fallback);

        total.unreported = total.unreported.saturating_add(row.unreported);
        total.completion = total.completion.saturating_add(row.completion);
        total.reasoning = total.reasoning.saturating_add(row.reasoning);
        total.long = total.long.saturating_add(row.long);
        match (row.charge, &mut total.charge) {
            (Some(charge), Some(sum)) => {
                *sum = *sum + charge;
            }
            (Some(charge), sum @ None) => *sum = Some(charge),
            (None, _) => self.unpriced += 1,
        }
    }
}

/// What the numbers are not, in the order a reader would ask: whose money,
/// and which part of it is a floor. Every screen that shows a `Table` writes
/// these under it, word for word.
pub fn notes(table: &Table) -> Vec<String> {
    notes_named(table, Row::label)
}

/// Render names without changing the rows used for accounting.
pub fn notes_named(table: &Table, label: impl Fn(&Row) -> String) -> Vec<String> {
    let mut notes = Vec::new();
    if table.blind > 0 {
        notes.push(format!(
            "{} request(s) in this window reported no usage ({} ended early): their tokens are missing from these sums",
            table.blind, table.cut
        ));
    }
    for row in &table.rows {
        if row.requests > 0 && row.unreported == row.requests {
            notes.push(format!(
                "{}: no cache read detail reported; unclassified input uses the input rate",
                label(row)
            ));
        }
    }
    for row in &table.rows {
        // A row none of whose answers reported writes says so in its own
        // column; only a mixed row has a write count that reads like a fact.
        let mut parts = Vec::new();
        if row.write_unreported > 0 && row.write_unreported < row.requests {
            parts.push(format!(
                "{} of {} request(s) reported none, so theirs stay in the input estimate",
                row.write_unreported, row.requests
            ));
        }
        if row.write_unknown > 0 {
            parts.push(format!(
                "{} with an unknown lifetime, at the default write rate (or input)",
                row.write_unknown
            ));
        }
        if row.write_fallback > 0 {
            parts.push(format!(
                "{} at a fallback rate: no rate of their own",
                row.write_fallback
            ));
        }
        if !parts.is_empty() {
            notes.push(format!(
                "{}: cache writes — {}",
                label(row),
                parts.join("; ")
            ));
        }
    }
    if table.unpriced > 0 {
        notes.push(format!(
            "{} model(s) or tier(s) have no price here: their tokens are in the totals, their money is not",
            table.unpriced
        ));
    }
    if table.total.long > 0 {
        notes.push(format!(
            "{} request(s) passed a long-context line: all their tokens are charged at its rates",
            table.total.long
        ));
    }
    if table.total.completion > 0 {
        notes.push(format!(
            "{} of the {} output tokens were thinking — inside the output rate, not on top of it",
            logfmt::human_count(table.total.reasoning),
            logfmt::human_count(table.total.completion),
        ));
    }
    notes.push(
        "estimates use configured USD rates per million tokens; they are not a bill".to_string(),
    );
    notes
}

fn safe_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate >= 0.0 {
        rate
    } else {
        0.0
    }
}

fn sum_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: f64 = row.get(index)?;
    if !value.is_finite() || value <= 0.0 {
        Ok(0)
    } else if value >= u64::MAX as f64 {
        Ok(u64::MAX)
    } else {
        Ok(value as u64)
    }
}

fn count_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(index)?.max(0) as u64)
}

/// `(prompt - cached) × input + cached × cache_read + completion × output`,
/// per million tokens. Reasoning tokens are inside `completion` and never
/// added twice.
fn charge(uncached: u64, cached: u64, completion: u64, rates: Rates) -> Charge {
    Charge {
        input: uncached as f64 * safe_rate(rates.input) / 1e6,
        cache_read: cached as f64 * safe_rate(rates.cache_read) / 1e6,
        output: completion as f64 * safe_rate(rates.output) / 1e6,
        ..Charge::default()
    }
}

/// The tokens per model and tier, and the requests that carried none.
/// `tier` is the column, or `NULL` for a file older than it — a reader may not
/// migrate a database another build is still writing to.
///
/// Uses SQLite `TOTAL()` for token sums so large upstream token counts cannot
/// trigger `SQLITE_ERROR: integer overflow`.
fn aggregate(tier: &str, writes: bool) -> String {
    let write_sums = write_sums(writes);
    format!(
        "SELECT
    model,
    {tier},
    COUNT(*),
    TOTAL(prompt_tokens),
    TOTAL(cached_tokens),
    SUM(cached_tokens IS NULL),
    TOTAL(completion_tokens),
    TOTAL(reasoning_tokens),
    {write_sums}
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix < ?2 AND prompt_tokens IS NOT NULL
  GROUP BY model, {tier}"
    )
}

/// The answers of one row whose prompt passed a long-context line: the same
/// sums, over those answers alone. `tier` is what `aggregate` was given, and
/// `IS` matches the NULL of the standard class as well as a name.
fn long_part(tier: &str, writes: bool) -> String {
    let write_sums = write_sums(writes);
    format!(
        "SELECT
    COUNT(*),
    TOTAL(prompt_tokens),
    TOTAL(cached_tokens),
    TOTAL(completion_tokens),
    {write_sums}
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix < ?2 AND prompt_tokens IS NOT NULL
    AND model = ?3 AND {tier} IS ?4 AND prompt_tokens > ?5"
    )
}

/// Token sums over some of a row's answers, in the shape a charge is
/// computed from.
#[derive(Clone, Copy, Default)]
struct Part {
    requests: u64,
    prompt: u64,
    cached: u64,
    completion: u64,
    writes: [u64; 5],
}

impl Part {
    fn of(row: &Row) -> Part {
        Part {
            requests: row.requests,
            prompt: row.prompt,
            cached: row.cached,
            completion: row.completion,
            writes: [
                row.cache_write,
                row.cache_write_5m,
                row.cache_write_1h,
                row.cache_write_30m,
                row.cache_write_12h,
            ],
        }
    }

    /// What is left of this one once `other`, a part of it, is taken out.
    fn less(self, other: Part) -> Part {
        Part {
            requests: self.requests.saturating_sub(other.requests),
            prompt: self.prompt.saturating_sub(other.prompt),
            cached: self.cached.saturating_sub(other.cached),
            completion: self.completion.saturating_sub(other.completion),
            writes: std::array::from_fn(|i| self.writes[i].saturating_sub(other.writes[i])),
        }
    }

    fn charge(self, rates: Rates) -> Charge {
        let [total, m5, h1, m30, h12] = self.writes;
        let counts = [m5, h1, m30, h12];
        let fallback = safe_rate(rates.cache_write.unwrap_or(rates.input));
        let costs: [f64; 4] = std::array::from_fn(|i| {
            counts[i] as f64 * safe_rate(write_rates(rates)[i].unwrap_or(fallback)) / 1e6
        });
        let known = counts.into_iter().fold(0u64, u64::saturating_add);
        let unknown = total.saturating_sub(known);
        let mut cost = charge(
            self.prompt
                .saturating_sub(self.cached)
                .saturating_sub(total),
            self.cached,
            self.completion,
            rates,
        );
        cost.cache_write = costs.iter().sum::<f64>() + unknown as f64 * fallback / 1e6;
        [
            cost.cache_write_5m,
            cost.cache_write_1h,
            cost.cache_write_30m,
            cost.cache_write_12h,
        ] = costs;
        cost
    }
}

fn write_rates(rates: Rates) -> [Option<f64>; 4] {
    [
        rates.cache_write_5m,
        rates.cache_write_1h,
        rates.cache_write_30m,
        rates.cache_write_12h,
    ]
}

const WRITE_COLUMNS: [&str; 5] = [
    "cache_write_tokens",
    "cache_write_5m_tokens",
    "cache_write_1h_tokens",
    "cache_write_30m_tokens",
    "cache_write_12h_tokens",
];

fn unknown_writes() -> String {
    format!(
        "COALESCE(cache_write_tokens, 0) > {}",
        WRITE_COLUMNS[1..]
            .iter()
            .map(|c| format!("COALESCE({c}, 0)"))
            .collect::<Vec<_>>()
            .join(" + ")
    )
}

fn write_sums(writes: bool) -> String {
    if !writes {
        return "0.0, 0.0, 0.0, 0.0, 0.0, COUNT(*), 0".into();
    }
    let mut columns = WRITE_COLUMNS
        .iter()
        .map(|c| format!("TOTAL({c})"))
        .collect::<Vec<_>>();
    columns.push("COALESCE(SUM(cache_write_tokens IS NULL), 0)".into());
    columns.push(format!("COALESCE(SUM({}), 0)", unknown_writes()));
    columns.join(", ")
}

/// Count fallback use per request, not once per missing lifetime on the request.
fn fallback_condition(rates: Rates) -> String {
    let mut conditions = write_rates(rates)
        .iter()
        .zip(&WRITE_COLUMNS[1..])
        .filter(|(rate, _)| rate.is_none())
        .map(|(_, column)| format!("COALESCE({column}, 0) > 0"))
        .collect::<Vec<_>>();
    if rates.cache_write.is_none() {
        conditions.push(unknown_writes());
    }
    if conditions.is_empty() {
        "0".into()
    } else {
        conditions.join(" OR ")
    }
}

/// When the window's first request of a model was recorded, blind or not.
/// Codex fetches its catalog with a bodiless `GET …/models` every time it
/// starts, and a health probe names no model either: neither is the day
/// beginning, so a title drawn from them would start hours too early.
const FIRST: &str = "SELECT MIN(ts_unix) FROM requests
  WHERE ts_unix >= ?1 AND ts_unix < ?2 AND model <> ''";

/// Requests the sums above had to skip, and how many of them were cut short.
const BLIND: &str = "SELECT COUNT(*), COALESCE(SUM(complete = 0), 0)
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix < ?2 AND prompt_tokens IS NULL";

/// Read `[since, until)` back out of the database, priced. Anything that makes
/// the read impossible is an error for the screen to show: a dashboard with a
/// wrong number on it is worse than one that says why it has none.
pub fn load(db: &Path, since: f64, until: f64, prices: &Prices) -> Result<Table, String> {
    let Some(connection) = store::open_existing(db)? else {
        return Err(format!(
            "no database at {}: nothing has been recorded yet",
            db.display()
        ));
    };
    // One read transaction holds a single WAL snapshot across aggregate,
    // long-context, fallback, blind, and first-request queries.
    let snapshot = connection.unchecked_transaction().map_err(sqlite)?;
    let version = store::schema_version(&snapshot)?;
    if version < 2 {
        return Err(format!(
            "{} predates the token counts: nothing to add up",
            db.display()
        ));
    }

    let mut table = Table {
        since,
        until,
        total: Row {
            model: "total".to_string(),
            ..Row::default()
        },
        ..Table::default()
    };

    let tier = if version >= 5 { "tier" } else { "NULL" };
    let writes = version >= 7;
    let mut statement = snapshot.prepare(&aggregate(tier, writes)).map_err(sqlite)?;
    let rows = statement
        .query_map(params![since, until], |row| {
            Ok(Row {
                model: row.get(0)?,
                tier: row.get(1)?,
                requests: count_u64(row, 2)?,
                prompt: sum_u64(row, 3)?,
                cached: sum_u64(row, 4)?,
                unreported: count_u64(row, 5)?,
                completion: sum_u64(row, 6)?,
                reasoning: sum_u64(row, 7)?,
                cache_write: sum_u64(row, 8)?,
                cache_write_5m: sum_u64(row, 9)?,
                cache_write_1h: sum_u64(row, 10)?,
                cache_write_30m: sum_u64(row, 11)?,
                cache_write_12h: sum_u64(row, 12)?,
                write_unreported: count_u64(row, 13)?,
                write_unknown: count_u64(row, 14)?,
                write_fallback: 0,

                long: 0,
                charge: None,
            })
        })
        .map_err(sqlite)?
        .collect::<rusqlite::Result<Vec<Row>>>()
        .map_err(sqlite)?;
    let mut long = snapshot.prepare(&long_part(tier, writes)).map_err(sqlite)?;
    for mut row in rows {
        let rates = prices
            .get(&row.model)
            .and_then(|price| price.rates(row.tier.as_deref()));
        row.charge = match rates {
            None => None,
            Some(rates) => Some(match rates.long_context {
                None => Part::of(&row).charge(rates),
                Some(line) => {
                    let above = i64::try_from(line.above).unwrap_or(i64::MAX);
                    let past = long
                        .query_row(params![since, until, row.model, row.tier, above], |sums| {
                            Ok(Part {
                                requests: count_u64(sums, 0)?,
                                prompt: sum_u64(sums, 1)?,
                                cached: sum_u64(sums, 2)?,
                                completion: sum_u64(sums, 3)?,
                                writes: [
                                    sum_u64(sums, 4)?,
                                    sum_u64(sums, 5)?,
                                    sum_u64(sums, 6)?,
                                    sum_u64(sums, 7)?,
                                    sum_u64(sums, 8)?,
                                ],
                            })
                        })
                        .map_err(sqlite)?;
                    row.long = past.requests;
                    Part::of(&row).less(past).charge(rates) + past.charge(line.rates())
                }
            }),
        };
        if writes && let Some(rates) = rates {
            let short_cond = fallback_condition(rates);
            let condition = if let Some(line) = rates.long_context {
                let long_cond = fallback_condition(line.rates());
                if short_cond == "0" && long_cond == "0" {
                    None
                } else {
                    Some(format!(
                        "CASE WHEN prompt_tokens > {} THEN ({long_cond}) ELSE ({short_cond}) END",
                        line.above.min(i64::MAX as u64),
                    ))
                }
            } else if short_cond == "0" {
                None
            } else {
                Some(short_cond)
            };
            if let Some(condition) = condition {
                row.write_fallback = snapshot
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM requests WHERE ts_unix >= ?1 AND ts_unix < ?2
                    AND prompt_tokens IS NOT NULL AND model = ?3 AND {tier} IS ?4 AND ({condition})"
                        ),
                        params![since, until, row.model, row.tier],
                        |r| count_u64(r, 0),
                    )
                    .map_err(sqlite)?;
            }
        }
        table.absorb(&row);
        table.rows.push(row);
    }

    let (blind, cut) = snapshot
        .query_row(BLIND, params![since, until], |row| {
            Ok((count_u64(row, 0)?, count_u64(row, 1)?))
        })
        .map_err(sqlite)?;
    table.blind = blind;
    table.cut = cut;
    table.first = snapshot
        .query_row(FIRST, params![since, until], |row| {
            row.get::<_, Option<f64>>(0)
        })
        .map_err(sqlite)?;
    drop(statement);
    drop(long);
    snapshot.commit().map_err(sqlite)?;

    // Most expensive first, which is the one question the screen is opened to
    // answer. A model that could not be priced goes last: its tokens are still
    // in the totals, its money is not.
    table.rows.sort_by(|a, b| match (a.cost(), b.cost()) {
        (Some(left), Some(right)) => right.total_cmp(&left),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.prompt.cmp(&a.prompt),
    });
    Ok(table)
}

fn sqlite(err: rusqlite::Error) -> String {
    format!("sqlite: {err}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use http::Method;

    use super::*;
    use crate::config::LongContext;
    use std::collections::BTreeMap;
    fn rates(model: &str) -> Option<Rates> {
        fixture_prices().get(model)?.rates(None)
    }
    fn fixture_prices() -> Prices {
        [
            (
                "model-alpha".into(),
                Price {
                    input: 0.09,
                    output: 0.3,
                    cache_read: 0.018,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
            (
                "model-beta".into(),
                Price {
                    input: 0.16,
                    output: 0.47,
                    cache_read: 0.016,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
            (
                "model-gamma".into(),
                Price {
                    input: 0.2,
                    output: 2.5,
                    cache_read: 0.05,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
            (
                "model-delta".into(),
                Price {
                    input: 0.15,
                    output: 0.6,
                    cache_read: 0.003,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
            (
                "model-epsilon".into(),
                Price {
                    input: 1.7,
                    output: 8.5,
                    cache_read: 0.17,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
            (
                "model-zeta".into(),
                Price {
                    input: 0.91,
                    output: 2.86,
                    cache_read: 0.169,
                    long_context: None,
                    tiers: BTreeMap::new(),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                },
            ),
        ]
        .into()
    }
    fn load(db: &Path, since: f64, until: f64) -> Result<Table, String> {
        super::load(db, since, until, &fixture_prices())
    }

    use crate::forwarder::Coding;
    const MODEL_UPSTREAMS: &[(&str, &str)] = &[("model-alpha", "http://example.test")];
    use crate::telemetry::{Event, RequestRecord};
    use crate::usage::Usage;

    /// A budget in one row: a million tokens of context, nine tenths of it
    /// served by the cache, and a thousand generated.
    fn row(model: &str, prompt: u64, cached: u64, completion: u64) -> Row {
        Row {
            model: model.to_string(),
            tier: None,
            requests: 1,
            prompt,
            cached,
            unreported: 0,
            completion,
            reasoning: 0,
            long: 0,
            charge: rates(model).map(|rates| charge(prompt - cached, cached, completion, rates)),
            ..Row::default()
        }
    }

    /// Every boundary is the local midnight of the day it starts, whatever the
    /// machine's zone is — so the assertions are in `logfmt`'s calendar rather
    /// than in fixed numbers.
    #[test]
    fn a_range_starts_at_the_midnight_of_the_day_it_names() {
        let now = 1_790_008_865.0;
        let day = logfmt::datetime(logfmt::midnight(now));
        assert!(day.ends_with(" 00:00:00"), "{day}");

        let (since, until) = Range::Today.window(now);
        assert_eq!(logfmt::datetime(since), day);
        assert_eq!(until, now);

        // Yesterday is the whole day before, and the only window that ends at
        // a midnight rather than at now.
        let (since, until) = Range::Yesterday.window(now);
        assert!(until < now, "yesterday is over");
        assert_eq!(logfmt::datetime(until), day, "it ends where today starts");
        assert!(logfmt::datetime(since).ends_with(" 00:00:00"));
        assert_ne!(
            &logfmt::datetime(since)[..10],
            &day[..10],
            "a different day from today"
        );
        assert_eq!(logfmt::midnight(since), since, "and is a midnight itself");

        // A week of days is today plus the six under it, however long the
        // clocks made them.
        let (since, until) = Range::Week.window(now);
        assert_eq!(until, now);
        assert!(since <= logfmt::midnight(now) - 6.0 * 86_400.0 + 3_600.0);
        assert!(since >= logfmt::midnight(now) - 6.0 * 86_400.0 - 3_600.0);
        assert_eq!(logfmt::midnight(since), since);

        let (since, _) = Range::Month.window(now);
        assert!(since < Range::Week.window(now).0);
    }

    #[test]
    fn calendar_windows_cross_daylight_saving_transitions() {
        // Set TZ before the child starts; changing it inside a parallel test
        // would race every other caller of localtime/mktime.
        if std::env::var_os("PORTWAY_TEST_CALENDAR_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "spend::tests::calendar_windows_cross_daylight_saving_transitions",
                    "--nocapture",
                ])
                .env("TZ", "Europe/Berlin")
                .env("PORTWAY_TEST_CALENDAR_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        for (now, week, month) in [
            (
                1_774_864_800.0,
                "2026-03-24 00:00:00",
                "2026-03-01 00:00:00",
            ),
            (
                1_792_998_000.0,
                "2026-10-20 00:00:00",
                "2026-09-27 00:00:00",
            ),
        ] {
            assert_eq!(logfmt::datetime(Range::Week.window(now).0), week);
            assert_eq!(logfmt::datetime(Range::Month.window(now).0), month);
        }
    }

    #[test]
    fn the_arrows_walk_the_ranges_and_wrap() {
        assert_eq!(Range::Today.step(1), Range::Yesterday);
        assert_eq!(Range::Month.step(1), Range::Today);
        assert_eq!(Range::Today.step(-1), Range::Month);
        assert_eq!(Range::Week.step(-2), Range::Today);
        // The labels are what the selector draws, in the same order.
        assert_eq!(
            Range::ALL.map(Range::label),
            ["today", "yesterday", "7 days", "30 days"]
        );
    }

    #[test]
    fn every_registered_upstream_has_a_price() {
        for (model, _) in MODEL_UPSTREAMS {
            assert!(
                rates(model).is_some(),
                "{model} is registered but unpriced: add it to PRICES"
            );
        }
    }

    #[test]
    fn a_cost_splits_the_context_into_cached_and_not() {
        // model-epsilon: 0.1M uncached at 1.7, 0.9M cached at 0.17, 1k out at 8.5.
        let priced = row("model-epsilon", 1_000_000, 900_000, 1_000);
        let charge = priced.charge.unwrap();
        assert!((charge.input - 0.17).abs() < 1e-9, "{charge:?}");
        assert!((charge.cache_read - 0.153).abs() < 1e-9, "{charge:?}");
        assert!((charge.output - 0.0085).abs() < 1e-9, "{charge:?}");
        assert!((charge.total() - 0.3315).abs() < 1e-9, "{charge:?}");
        assert_eq!(priced.uncached(), 100_000);
        assert_eq!(priced.hit_rate(), Some(0.9));
    }

    #[test]
    fn an_engine_that_reports_no_cache_is_billed_as_uncached() {
        // model-alpha reports no `prompt_tokens_details` at all, so its
        // whole context is charged at the input rate and the row is marked.
        let mut priced = row("model-alpha", 1_000_000, 0, 0);
        priced.unreported = 1;
        priced.charge = rates("model-alpha").map(|rates| charge(1_000_000, 0, 0, rates));
        assert_eq!(priced.hit_rate(), None, "no rate is not a rate of zero");
        assert!((priced.cost().unwrap() - 0.09).abs() < 1e-9);
    }

    fn record(model: &str, usage: Option<Usage>) -> RequestRecord {
        RequestRecord {
            stamp: "23:41:02".to_string(),
            upstream: model.to_string(),
            model: model.to_string(),
            tier: None,
            method: Method::POST,
            path: "/v1/chat/completions".to_string(),
            status: 200,
            dns: None,
            tcp: None,
            tls: None,
            body_len: 1024,
            wire_len: 1024,
            coding: Coding::None,
            upload: None,
            tcp_stats: None,
            ttfb: 0.5,
            received: 512,
            received_wire: 512,
            received_agent: 512,
            upstream_encoding: "identity".to_string(),
            agent_encoding: None,
            download: None,
            max_gap: None,
            stream_timing: None,
            complete: true,
            usage,
            flight: None,
        }
    }

    fn populated(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("portway-spend-test-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        let answers = [
            ("model-epsilon", 1000, Some(900), 100),
            ("model-epsilon", 2000, Some(1800), 200),
            ("model-alpha", 500, None, 50),
        ];
        for (model, prompt, cached, completion) in answers {
            sender
                .send(Event::Request(Arc::new(record(
                    model,
                    Some(Usage {
                        prompt,
                        cached,
                        completion,
                        reasoning: Some(completion / 2),
                        cache_write: None,
                        cache_write_5m: None,
                        cache_write_1h: None,
                        cache_write_30m: None,
                        cache_write_12h: None,
                    }),
                ))))
                .unwrap();
        }
        // An engine that was never asked for usage, and a stream cut before
        // its last chunk: neither can be added up.
        let mut silent = record("model-epsilon", None);
        sender
            .send(Event::Request(Arc::new(silent.clone())))
            .unwrap();
        silent.complete = false;
        sender.send(Event::Request(Arc::new(silent))).unwrap();
        store.shutdown();
        dir
    }

    /// A window starting at `since`: the recorder stamps rows with its own
    /// clock as they reach it, so a test only ever knows where they landed to
    /// within the second it wrote them.
    fn at(dir: &Path, since: f64) -> Table {
        load(&dir.join(store::DB_FILE), since, since + 3600.0).unwrap()
    }

    #[test]
    fn a_day_adds_up_per_model_and_keeps_the_silent_requests_apart() {
        let dir = populated("day");
        let table = at(&dir, crate::logfmt::epoch() - 1.0);
        assert_eq!(table.rows.len(), 2, "{:?}", table.rows);
        assert_eq!(table.total.requests, 3, "only answers that reported counts");
        assert_eq!(table.total.prompt, 3_500);
        assert_eq!(table.total.cached, 2_700);
        assert_eq!(table.total.completion, 350);
        assert_eq!(table.blind, 2);
        assert_eq!(table.cut, 1);
        assert_eq!(table.unpriced, 0);
        // The first request landed inside the window, and a day in progress
        // is titled from it; a longer window keeps the midnight it was asked
        // about.
        let first = table.first.expect("something was recorded");
        assert!(table.since <= first && first < table.until, "{first}");
        assert_eq!(table.starts(Range::Today), first);
        assert_eq!(table.starts(Range::Week), table.since);

        // Most expensive first: 2.7k cached tokens of model-alpha cost less
        // than the priced_model turns they outnumber.
        assert_eq!(table.rows[0].model, "model-epsilon");
        assert_eq!(table.rows[0].requests, 2);
        assert_eq!(table.rows[0].reasoning, 150);
        assert_eq!(table.rows[1].model, "model-alpha");
        assert_eq!(table.rows[1].unreported, 1);

        let priced_model = &table.rows[0];
        // 300 uncached at 1.7, 2700 cached at 0.17, 300 out at 8.5.
        assert!(
            (priced_model.cost().unwrap() - (0.000_51 + 0.000_459 + 0.002_55)).abs() < 1e-9,
            "{:?}",
            priced_model.charge
        );
        // 500 tokens with no cache detail at all: the whole prompt at input.
        let other_model = &table.rows[1];
        assert!(
            (other_model.cost().unwrap() - 0.000_060).abs() < 1e-9,
            "{:?}",
            other_model.charge
        );
        assert!(
            (table.cost().unwrap() - (priced_model.cost().unwrap() + other_model.cost().unwrap()))
                .abs()
                < 1e-9,
            "{:?}",
            table.total.charge
        );
    }

    /// A tier is a row of its own, priced at its own rates: the standard
    /// class at the model's, a tier the table names at that tier's, and one it
    /// does not name at none — never at the standard rates.
    #[test]
    fn each_tier_is_added_up_apart_and_priced_at_its_own_rates() {
        let dir = std::env::temp_dir().join("portway-spend-test-tiers");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        let usage = Usage {
            prompt: 1_000_000,
            cached: Some(0),
            completion: 0,
            reasoning: None,
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        };
        for tier in [None, Some("tier-a"), Some("tier-a"), Some("tier-b")] {
            let mut answer = record("model-alpha", Some(usage));
            answer.tier = tier.map(str::to_string);
            sender.send(Event::Request(Arc::new(answer))).unwrap();
        }
        store.shutdown();

        let mut prices = fixture_prices();
        let faster = Rates {
            input: 0.18,
            output: 0.6,
            cache_read: 0.036,
            long_context: None,
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        };
        prices
            .get_mut("model-alpha")
            .unwrap()
            .tiers
            .insert("tier-a".into(), faster);
        let db = dir.join(store::DB_FILE);
        let since = crate::logfmt::epoch() - 1.0;
        let table = super::load(&db, since, since + 3600.0, &prices).unwrap();

        let labels: Vec<String> = table.rows.iter().map(Row::label).collect();
        assert_eq!(
            labels,
            [
                "model-alpha · tier-a",
                "model-alpha",
                "model-alpha · tier-b"
            ],
            "most expensive first, the unpriced tier last"
        );
        assert_eq!(table.rows[0].requests, 2);
        assert!((table.rows[0].cost().unwrap() - 0.36).abs() < 1e-9);
        assert!((table.rows[1].cost().unwrap() - 0.09).abs() < 1e-9);
        assert_eq!(
            table.rows[2].cost(),
            None,
            "no fallback to the standard rates"
        );
        assert_eq!(table.unpriced, 1);
        assert_eq!(
            table.total.requests, 4,
            "its tokens are still in the totals"
        );
        assert!(
            notes(&table)
                .iter()
                .any(|note| note.starts_with("1 model(s) or tier(s) have no price here")),
            "{:?}",
            notes(&table)
        );

        // A file from before the column reads as having named no tier: one
        // row, at the standard rates. The column is still there underneath,
        // which is what proves the reader did not select it.
        rusqlite::Connection::open(&db)
            .unwrap()
            .pragma_update(None, "user_version", 4)
            .unwrap();
        let table = super::load(&db, since, since + 3600.0, &prices).unwrap();
        assert_eq!(table.rows.len(), 1, "{:?}", table.rows);
        assert_eq!(table.rows[0].tier, None);
        assert!((table.rows[0].cost().unwrap() - 0.36).abs() < 1e-9);
    }

    /// A request whose prompt passes its rates' long-context line is charged
    /// whole at the line's rates, in its own tier; the line itself is still
    /// short, and the rest of the row keeps the ordinary rates.
    #[test]
    fn an_answer_past_the_long_context_line_is_charged_whole_at_its_rates() {
        let dir = std::env::temp_dir().join("portway-spend-test-long");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        let answers = [
            (None, 900, 100, 10),
            (None, 1000, 0, 10),
            (None, 1500, 500, 20),
            (Some("tier-a"), 500, 0, 5),
            (Some("tier-a"), 2000, 0, 30),
        ];
        for (tier, prompt, cached, completion) in answers {
            let mut answer = record(
                "model-alpha",
                Some(Usage {
                    prompt,
                    cached: Some(cached),
                    completion,
                    reasoning: None,
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                }),
            );
            answer.tier = tier.map(str::to_string);
            sender.send(Event::Request(Arc::new(answer))).unwrap();
        }
        store.shutdown();

        let line = |input, output, cache_read| {
            Some(LongContext {
                above: 1000,
                input,
                output,
                cache_read,
                cache_write: None,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        };
        let mut prices = fixture_prices();
        let alpha = prices.get_mut("model-alpha").unwrap();
        (alpha.input, alpha.output, alpha.cache_read) = (1.0, 2.0, 0.1);
        alpha.long_context = line(2.0, 3.0, 0.2);
        alpha.tiers.insert(
            "tier-a".into(),
            Rates {
                input: 2.0,
                output: 4.0,
                cache_read: 0.2,
                long_context: line(4.0, 6.0, 0.4),
                cache_write: None,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            },
        );
        let since = crate::logfmt::epoch() - 1.0;
        let table = super::load(&dir.join(store::DB_FILE), since, since + 3600.0, &prices).unwrap();

        let row = |tier: Option<&str>| {
            table
                .rows
                .iter()
                .find(|row| row.tier.as_deref() == tier)
                .unwrap()
        };
        // Short: 1800 prefilled at 1.0, 100 cached at 0.1, 20 out at 2.0.
        // Long: 1000 prefilled at 2.0, 500 cached at 0.2, 20 out at 3.0.
        assert_eq!(row(None).long, 1, "exactly at the line is still short");
        assert!((row(None).cost().unwrap() - (1850.0 + 2160.0) / 1e6).abs() < 1e-12);
        // Short: 500 at 2.0 and 5 out at 4.0; long: 2000 at 4.0 and 30 at 6.0.
        assert_eq!(row(Some("tier-a")).long, 1);
        assert!((row(Some("tier-a")).cost().unwrap() - (1020.0 + 8180.0) / 1e6).abs() < 1e-12);
        assert_eq!(table.total.long, 2);
        assert!(
            notes(&table)
                .iter()
                .any(|note| note.starts_with("2 request(s) passed a long-context line")),
            "{:?}",
            notes(&table)
        );

        // Without the line, the same answers cost the ordinary rates.
        prices.get_mut("model-alpha").unwrap().long_context = None;
        let table = super::load(&dir.join(store::DB_FILE), since, since + 3600.0, &prices).unwrap();
        let standard = table.rows.iter().find(|row| row.tier.is_none()).unwrap();
        assert_eq!(standard.long, 0);
        assert!(
            (standard.cost().unwrap() - (2800.0 * 1.0 + 600.0 * 0.1 + 40.0 * 2.0) / 1e6).abs()
                < 1e-12
        );
    }

    /// Codex starts with a catalog fetch, hours before anyone asks a model
    /// for anything: it is counted, blind, but the day has not begun.
    #[test]
    fn a_catalog_fetch_is_counted_but_does_not_start_the_day() {
        let dir = std::env::temp_dir().join("portway-spend-test-catalog");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = store::spawn(&dir, 0).unwrap();
        let mut fetch = record("", None);
        fetch.upstream = "codex".to_string();
        fetch.method = Method::GET;
        fetch.path = "/codex/models".to_string();
        store
            .sender()
            .send(Event::Request(Arc::new(fetch)))
            .unwrap();
        store.shutdown();

        let table = at(&dir, crate::logfmt::epoch() - 1.0);
        assert_eq!(table.blind, 1, "it is traffic");
        assert_eq!(table.first, None, "but not the day's first request");
        assert_eq!(table.starts(Range::Today), table.since);
    }

    #[test]
    fn a_window_with_nothing_in_it_is_empty_rather_than_missing() {
        let dir = populated("empty");
        let yesterday = crate::logfmt::epoch() - 86_400.0;
        let table = at(&dir, yesterday);
        assert!(table.is_empty());
        assert_eq!(table.cost(), None, "no rows, no money");
        assert_eq!(table.blind, 0, "the blind count is the window's, too");
        assert_eq!(table.first, None, "nothing to start from");
        assert_eq!(
            table.starts(Range::Today),
            table.since,
            "so the title keeps midnight"
        );

        // A file that is not there at all reads as an error, so the screen can
        // say so instead of drawing an empty day.
        let missing = load(&dir.join("nothing.sqlite3"), 0.0, 1e12);
        assert!(missing.is_err(), "{missing:?}");
    }

    #[test]
    fn write_notes_speak_only_where_a_count_misleads() {
        let mut table = Table::default();
        let silent = Row {
            requests: 3,
            write_unreported: 3,
            ..row("model-alpha", 10, 0, 1)
        };
        let mixed = Row {
            requests: 2,
            write_unreported: 1,
            ..row("model-beta", 10, 0, 1)
        };
        let unknown = Row {
            requests: 2,
            write_unknown: 2,
            write_fallback: 1,
            ..row("model-gamma", 10, 0, 1)
        };
        for row in [silent, mixed, unknown] {
            table.absorb(&row);
            table.rows.push(row);
        }
        let writes: Vec<String> = notes(&table)
            .into_iter()
            .filter(|note| note.contains("cache writes"))
            .collect();
        assert_eq!(
            writes,
            [
                "model-beta: cache writes — 1 of 2 request(s) reported none, so theirs stay in the input estimate",
                "model-gamma: cache writes — 2 with an unknown lifetime, at the default write rate (or input); 1 at a fallback rate: no rate of their own",
            ]
        );
    }

    #[test]
    fn mixed_write_lifetimes_are_priced_once_and_keep_unknown_history() {
        let dir = std::env::temp_dir().join(format!("portway-write-spend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = store::spawn(&dir, 0).unwrap();
        let usage = Usage {
            prompt: 17812,
            cached: Some(17000),
            completion: 431,
            cache_write: Some(800),
            cache_write_5m: Some(500),
            cache_write_1h: Some(300),
            ..Usage::default()
        };
        let sender = store.sender();
        sender
            .send(Event::Request(Arc::new(record("model-alpha", Some(usage)))))
            .unwrap();
        store.shutdown();
        let config: crate::config::Config = toml::from_str(
            r#"
            [prices.model-alpha]
            input=4
            output=20
            cache_read=0.2
            cache_write=5
            cache_write_5m=5
            cache_write_1h=8
        "#,
        )
        .unwrap();
        let db = dir.join(store::DB_FILE);
        let table = super::load(&db, 0.0, f64::MAX, &config.prices).unwrap();
        let row = &table.rows[0];
        assert_eq!(
            (row.cache_write, row.cache_write_5m, row.cache_write_1h),
            (800, 500, 300)
        );
        assert_eq!(
            (row.write_unreported, row.write_unknown, row.write_fallback),
            (0, 0, 0)
        );
        assert!((row.cost().unwrap() - 0.016968).abs() < 1e-12);
        let charge = row.charge.unwrap();
        assert!((charge.input - 0.000048).abs() < 1e-12);
        assert!((charge.cache_write - 0.0049).abs() < 1e-12);
        // A legacy rate table falls back to input, and a single default rate
        // applies to missing per-lifetime rates without charging input again.
        let mut prices = config.prices.clone();
        let price = prices.get_mut("model-alpha").unwrap();
        price.cache_write_5m = None;
        price.cache_write_1h = None;
        price.cache_write = None;
        let legacy = super::load(&db, 0.0, f64::MAX, &prices).unwrap();
        assert_eq!(legacy.rows[0].write_fallback, 1);
        assert!((legacy.cost().unwrap() - 0.015268).abs() < 1e-12);
        // Simulate a v6 database: readers do not migrate it and old rows stay unknown.
        let connection = rusqlite::Connection::open(&db).unwrap();
        store::simulate_v9(&connection);
        for column in WRITE_COLUMNS.into_iter().chain([
            "stream_span_ms",
            "stream_max_gap_ms",
            "stream_chunks",
            "stream_token_start_ms",
            "stream_token_start_tokens",
            "stream_token_end_ms",
            "stream_token_end_tokens",
        ]) {
            connection
                .execute(&format!("ALTER TABLE requests DROP COLUMN {column}"), [])
                .unwrap();
        }
        connection.pragma_update(None, "user_version", 6).unwrap();
        let old = super::load(&db, 0.0, f64::MAX, &prices).unwrap();
        assert_eq!(old.rows[0].write_unreported, 1);
        assert!((old.cost().unwrap() - legacy.cost().unwrap()).abs() < 1e-12);
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            6
        );
        drop(connection);
        store::spawn(&dir, 0).unwrap().shutdown();
        let upgraded = super::load(&db, 0.0, f64::MAX, &prices).unwrap();
        assert_eq!(upgraded.rows[0].write_unreported, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lifetime_rates_follow_tiers_and_long_context_thresholds() {
        let dir =
            std::env::temp_dir().join(format!("portway-write-threshold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = store::spawn(&dir, 0).unwrap();
        for (prompt, tier, known) in [
            (100, None, true),
            (101, None, true),
            (101, Some("fast"), true),
            (101, Some("fast"), false),
        ] {
            let usage = Usage {
                prompt,
                completion: 2,
                cached: Some(20),
                cache_write: Some(30),
                cache_write_30m: known.then_some(10),
                cache_write_12h: known.then_some(20),
                ..Usage::default()
            };
            let mut request = record("model-alpha", Some(usage));
            request.tier = tier.map(str::to_string);
            store
                .sender()
                .send(Event::Request(Arc::new(request)))
                .unwrap();
        }
        store.shutdown();
        let config: crate::config::Config = toml::from_str(r#"
            [prices.model-alpha]
            input=1
            output=2
            cache_read=0.1
            cache_write=1.25
            cache_write_30m=1.25
            cache_write_12h=2.5
            long_context={above=100,input=2,output=3,cache_read=0.2,cache_write=2.5,cache_write_30m=2.5,cache_write_12h=5}
            [prices.model-alpha.tiers.fast]
            input=3
            output=4
            cache_read=0.3
            cache_write=4
            cache_write_30m=4
            cache_write_12h=8
        "#).unwrap();
        let table = super::load(&dir.join(store::DB_FILE), 0.0, f64::MAX, &config.prices).unwrap();
        let standard = table.rows.iter().find(|r| r.tier.is_none()).unwrap();
        assert_eq!(standard.long, 1);
        assert!((standard.cost().unwrap() - 0.0003555).abs() < 1e-12);
        let fast = table.rows.iter().find(|r| r.tier.is_some()).unwrap();
        assert_eq!(
            (fast.long, fast.write_unknown, fast.write_fallback),
            (0, 1, 0)
        );
        assert!((fast.cost().unwrap() - 0.000654).abs() < 1e-12);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn uncached_excludes_cache_writes_and_large_token_sums_do_not_overflow() {
        let row = Row {
            prompt: 1_000,
            cached: 200,
            cache_write: 300,
            ..Row::default()
        };
        assert_eq!(row.uncached(), 500);

        let dir =
            std::env::temp_dir().join(format!("portway-spend-overflow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = store::spawn(&dir, 0).unwrap();
        store.shutdown();
        let db = dir.join(store::DB_FILE);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let huge = i64::MAX / 2 + 1_000;
        for _ in 0..2 {
            conn.execute(
                "INSERT INTO requests (ts_unix, upstream, model, method, path, status, \
                 body_len, wire_len, coding, ttfb_ms, received, received_wire, received_agent, \
                 upstream_encoding, complete, prompt_tokens, cached_tokens, completion_tokens) \
                 VALUES (1000.0, 'model-alpha', 'model-alpha', 'POST', '/v1/messages', \
                 200, 10, 10, 'zstd', 1.0, 10, 10, 10, 'identity', 1, ?1, 0, 10)",
                [huge],
            )
            .unwrap();
        }
        drop(conn);

        let table = load(&db, 0.0, f64::MAX).unwrap();
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.total.model, "total");
        assert!(table.rows[0].prompt > huge as u64);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
