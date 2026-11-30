//! Insights without AI: a weekly summary, suggestions from simple rules, and
//! answers to a fixed set of questions — all calculated here from the timeline
//! (`activity`), the break history (`history`) and the schedule. Nothing leaves
//! the computer.

use chrono::{Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Timelike};
use serde::Serialize;

use crate::activity::{self, ActivityLog, DaySummary, Segment, MIN_BREAK};
use crate::history::{self, All as History};
use crate::store::{fmt12, fmt_range, Config};

/// A gap longer than this (away, asleep, app closed) ends a stretch of work.
const PAUSE: f64 = 5.0 * 60.0;
/// A day counts as worked from one hour.
const WORKED_DAY: f64 = 3600.0;
/// "Long stretch" for suggestions.
const LONG_STRETCH: f64 = 3.0 * 3600.0;

// ---------------------------------------------------------------- output

#[derive(Debug, Clone, Serialize)]
pub struct Fact {
    pub label: String,
    pub value: String,
    pub note: String,
    /// A day to open when the fact is clicked.
    pub day: Option<NaiveDate>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub title: String,
    pub facts: Vec<Fact>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TipAction {
    /// "add" | "remove" | "edit"
    pub kind: &'static str,
    pub label: String,
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Tip {
    pub id: String,
    pub text: String,
    pub detail: String,
    pub actions: Vec<TipAction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Insights {
    pub summary: Summary,
    pub tips: Vec<Tip>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Question {
    pub id: &'static str,
    /// Short, for the chip.
    pub label: &'static str,
    /// The full question, shown above its answer.
    pub text: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Answer {
    pub headline: String,
    pub lines: Vec<String>,
    pub day: Option<NaiveDate>,
}

pub const QUESTIONS: &[Question] = &[
    Question { id: "week", label: "This week vs last", text: "How does this week compare to last?" },
    Question { id: "breaks", label: "Breaks taken?", text: "Am I taking my planned breaks?" },
    Question { id: "stretch", label: "Longest stretch", text: "What's my longest stretch without a break?" },
    Question { id: "weekday", label: "Longest day", text: "Which day of the week do I work longest?" },
    Question { id: "hours", label: "Usual hours", text: "When do I usually start and finish?" },
    Question { id: "month", label: "This month", text: "How much have I worked this month?" },
];

// ---------------------------------------------------------------- helpers

pub fn fmt_hm(secs: f64) -> String {
    let m = (secs.max(0.0) / 60.0).round() as i64;
    if m >= 60 { format!("{}h {:02}m", m / 60, m % 60) } else { format!("{m}m") }
}

fn fmt_day(d: NaiveDate) -> String {
    d.format("%a %-d %b").to_string()
}

fn time_of(ts: f64) -> NaiveTime {
    Local.timestamp_opt(ts as i64, 0).earliest().map(|d| d.time()).unwrap_or_default()
}

fn secs_of_day(t: NaiveTime) -> f64 {
    t.num_seconds_from_midnight() as f64
}

fn from_secs_of_day(s: f64) -> NaiveTime {
    NaiveTime::from_num_seconds_from_midnight_opt((s.round() as u32).min(86_399), 0).unwrap_or_default()
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// Rounded to the nearest quarter hour.
fn quarter(t: NaiveTime) -> NaiveTime {
    let q = ((secs_of_day(t) / 900.0).round() * 900.0).min(86_400.0 - 900.0);
    from_secs_of_day(q)
}

fn hm(t: NaiveTime) -> String {
    t.format("%H:%M").to_string()
}

fn more_less(diff: f64) -> String {
    if diff.abs() < 60.0 {
        "about the same as".into()
    } else if diff > 0.0 {
        format!("{} more than", fmt_hm(diff))
    } else {
        format!("{} less than", fmt_hm(-diff))
    }
}

/// The longest run of work without a break of a minute or more (or a pause of
/// more than five minutes), as (start, end) Unix times.
pub fn longest_stretch(segs: &[Segment]) -> Option<(f64, f64)> {
    let mut segs: Vec<&Segment> = segs.iter().collect();
    segs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best: Option<(f64, f64)> = None;
    let mut cur: Option<(f64, f64)> = None;
    let flush = |cur: Option<(f64, f64)>, best: &mut Option<(f64, f64)>| {
        if let Some((a, b)) = cur {
            if best.is_none_or(|(x, y)| b - a > y - x) {
                *best = Some((a, b));
            }
        }
    };
    for s in segs {
        if s.is_active() {
            cur = match cur {
                Some((a, b)) if s.0 - b <= PAUSE => Some((a, b.max(s.1))),
                other => {
                    flush(other, &mut best);
                    Some((s.0, s.1))
                }
            };
        } else if s.len() >= MIN_BREAK {
            flush(cur.take(), &mut best);
        }
    }
    flush(cur, &mut best);
    best.filter(|(a, b)| b > a)
}

/// Planned-break outcomes in `days`: (taken, skipped, missed, failed) and, per break
/// time, (times scheduled with a record, times skipped or missed).
struct BreakCounts {
    taken: usize,
    skipped: usize,
    missed: usize,
    failed: usize,
    per_time: std::collections::BTreeMap<String, (usize, usize)>,
}

fn break_counts(hist: &History, days: impl Iterator<Item = NaiveDate>) -> BreakCounts {
    let mut c = BreakCounts { taken: 0, skipped: 0, missed: 0, failed: 0, per_time: Default::default() };
    for d in days {
        let Some(day) = hist.get(&history::key(d)) else { continue };
        for (t, o) in day {
            let e = c.per_time.entry(t.clone()).or_default();
            e.0 += 1;
            match o.as_str() {
                "taken" => c.taken += 1,
                "skipped" => {
                    c.skipped += 1;
                    e.1 += 1
                }
                "missed" => {
                    c.missed += 1;
                    e.1 += 1
                }
                "failed" => c.failed += 1,
                _ => {}
            }
        }
    }
    c
}

fn label_hm(hm_str: &str) -> String {
    NaiveTime::parse_from_str(hm_str, "%H:%M").map(fmt12).unwrap_or_else(|_| hm_str.to_string())
}

fn days_back(today: NaiveDate, n: i64) -> impl Iterator<Item = NaiveDate> {
    (0..n).map(move |i| today - Duration::days(i))
}

struct Day {
    s: DaySummary,
    stretch: Option<(f64, f64)>,
}

fn load_days(log: &ActivityLog, days: impl Iterator<Item = NaiveDate>) -> Vec<Day> {
    days.map(|d| Day { s: activity::day_summary(log, d), stretch: longest_stretch(&log.load(d)) }).collect()
}

fn worked(days: &[Day]) -> impl Iterator<Item = &Day> {
    days.iter().filter(|d| d.s.worked >= WORKED_DAY)
}

// ---------------------------------------------------------------- the weekly summary

pub fn summary(log: &ActivityLog, hist: &History, today: NaiveDate) -> Summary {
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let this_week = load_days(log, (0..=(today - monday).num_days()).map(|i| monday + Duration::days(i)));
    // until there's something this week, look back at last week
    let (title, _start, days) = if worked(&this_week).next().is_some() {
        ("This week", monday, this_week)
    } else {
        let lm = monday - Duration::days(7);
        ("Last week", lm, load_days(log, (0..7).map(|i| lm + Duration::days(i))))
    };
    let mut facts = Vec::new();

    // longest stretch without a break
    let longest = days
        .iter()
        .filter_map(|d| d.stretch.map(|s| (d.s.day, s)))
        .max_by(|a, b| (a.1 .1 - a.1 .0).total_cmp(&(b.1 .1 - b.1 .0)));
    facts.push(match longest {
        Some((d, (a, b))) => Fact {
            label: "Longest without a break".into(),
            value: fmt_hm(b - a),
            note: format!("{}, {}", d.format("%a"), fmt_range(time_of(a), time_of(b))),
            day: Some(d),
        },
        None => Fact { label: "Longest without a break".into(), value: "—".into(), note: "No work recorded".into(), day: None },
    });

    // planned breaks
    let c = break_counts(hist, days.iter().map(|d| d.s.day));
    let planned = c.taken + c.skipped + c.missed + c.failed;
    facts.push(if planned == 0 {
        Fact { label: "Planned breaks".into(), value: "—".into(), note: "Counted from v0.3 on".into(), day: None }
    } else {
        let mut parts = Vec::new();
        if c.skipped > 0 {
            parts.push(format!("{} skipped", c.skipped));
        }
        if c.missed > 0 {
            parts.push(format!("{} missed", c.missed));
        }
        if let Some((t, _)) = c.per_time.iter().filter(|(_, (_, s))| *s >= 2).max_by_key(|(_, (_, s))| *s) {
            parts.push(format!("mostly {}", label_hm(t)));
        }
        Fact {
            label: "Planned breaks".into(),
            value: format!("{} of {} taken", c.taken, planned),
            note: if parts.is_empty() { "All taken".into() } else { parts.join(" · ") },
            day: None,
        }
    });

    // usual hours
    let w: Vec<&Day> = worked(&days).collect();
    let first = median(w.iter().filter_map(|d| d.s.first).map(|t| secs_of_day(time_of(t))).collect());
    let last = median(w.iter().filter_map(|d| d.s.last).map(|t| secs_of_day(time_of(t))).collect());
    facts.push(match (first, last) {
        (Some(f), Some(l)) => Fact {
            label: "Usual hours".into(),
            value: fmt_range(from_secs_of_day(f), from_secs_of_day(l)),
            note: format!("Typical, from {} day{}", w.len(), if w.len() == 1 { "" } else { "s" }),
            day: None,
        },
        _ => Fact { label: "Usual hours".into(), value: "—".into(), note: "No full day yet".into(), day: None },
    });

    Summary { title: title.into(), facts }
}

// ---------------------------------------------------------------- suggestions

pub fn tips(log: &ActivityLog, hist: &History, cfg: &Config, today: NaiveDate) -> Vec<Tip> {
    let mut out = Vec::new();
    let recent = load_days(log, days_back(today, 14));

    // 1. a planned break that keeps getting skipped
    let c = break_counts(hist, days_back(today, 14));
    for b in &cfg.breaks {
        let Some(&(n, skipped)) = c.per_time.get(&b.start) else { continue };
        if n >= 4 && skipped >= 3 && skipped * 2 >= n {
            out.push(Tip {
                id: format!("skipped-{}", b.start),
                text: format!("You skipped the {} break {skipped} of the last {n} times", label_hm(&b.start)),
                detail: "Move it to a time that suits your day, or remove it.".into(),
                actions: vec![
                    TipAction { kind: "edit", label: "Change time".into(), start: b.start.clone(), end: b.end.clone() },
                    TipAction { kind: "remove", label: "Remove".into(), start: b.start.clone(), end: b.end.clone() },
                ],
            });
        }
    }

    // 2. long stretches without a break, at about the same time of day
    let long: Vec<(f64, f64)> = recent
        .iter()
        .take(10)
        .filter_map(|d| d.stretch)
        .filter(|(a, b)| b - a >= LONG_STRETCH)
        .collect();
    if long.len() >= 3 {
        let mid = median(long.iter().map(|(a, b)| secs_of_day(time_of((a + b) / 2.0))).collect()).unwrap();
        let start = quarter(from_secs_of_day(mid));
        let end = start + Duration::minutes(10);
        let near = cfg.break_times().iter().any(|(s, e)| {
            let (s, e) = (secs_of_day(*s), secs_of_day(*e));
            secs_of_day(start) < e + 2700.0 && s - 2700.0 < secs_of_day(end)
        });
        if !near && end > start {
            out.push(Tip {
                id: format!("stretch-{}", hm(start)),
                text: format!(
                    "On {} of your last 10 days you worked 3+ hours without a break",
                    long.len()
                ),
                detail: format!("Usually around {}. A short break there would split it up.", fmt12(start)),
                actions: vec![TipAction {
                    kind: "add",
                    label: format!("Add a 10-min break at {}", fmt12(start)),
                    start: hm(start),
                    end: hm(end),
                }],
            });
        }
    }

    // 3. working, but nothing planned
    if cfg.breaks.is_empty() && worked(&recent).count() >= 2 {
        out.push(Tip {
            id: "no-breaks".into(),
            text: "You have no breaks planned".into(),
            detail: "Add one and ZenMetrics will take it for you.".into(),
            actions: vec![TipAction { kind: "edit", label: "Add a break".into(), start: String::new(), end: String::new() }],
        });
    }
    out
}

pub fn insights(log: &ActivityLog, hist: &History, cfg: &Config, today: NaiveDate) -> Insights {
    let dismissed = |id: &str| {
        cfg.dismissed_tips
            .get(id)
            .and_then(|until| NaiveDate::parse_from_str(until, "%Y-%m-%d").ok())
            .is_some_and(|until| until >= today)
    };
    Insights {
        summary: summary(log, hist, today),
        tips: tips(log, hist, cfg, today).into_iter().filter(|t| !dismissed(&t.id)).take(2).collect(),
    }
}

// ---------------------------------------------------------------- questions

const NOT_ENOUGH: &str = "Not enough history yet — ask again after a few more days of work.";

pub fn answer(id: &str, log: &ActivityLog, hist: &History, today: NaiveDate) -> Option<Answer> {
    let a = |headline: String, lines: Vec<String>, day: Option<NaiveDate>| Some(Answer { headline, lines, day });
    match id {
        "week" => {
            let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
            let n = (today - monday).num_days() + 1;
            let this: Vec<DaySummary> = (0..n).map(|i| activity::day_summary(log, monday + Duration::days(i))).collect();
            let last: Vec<DaySummary> =
                (0..n).map(|i| activity::day_summary(log, monday - Duration::days(7) + Duration::days(i))).collect();
            let (t, l): (f64, f64) = (this.iter().map(|d| d.worked).sum(), last.iter().map(|d| d.worked).sum());
            if t + l < 60.0 && activity::period_summary(log, activity::Period::Week, monday - Duration::days(7)).worked < 60.0 {
                return a(NOT_ENOUGH.into(), vec![], None);
            }
            let through = today.format("%a");
            let headline = if l < 60.0 {
                format!("{} so far this week.", fmt_hm(t))
            } else {
                format!("{} so far — {} last week by {through} ({}).", fmt_hm(t), more_less(t - l), fmt_hm(l))
            };
            let mut lines: Vec<String> = this
                .iter()
                .zip(&last)
                .filter(|(x, y)| x.worked + y.worked >= 60.0)
                .map(|(x, y)| {
                    let today_note = if x.day == today { " (today, so far)" } else { "" };
                    format!("{}: {} vs {}{today_note}", x.day.format("%a"), fmt_hm(x.worked), fmt_hm(y.worked))
                })
                .collect();
            // and the whole of last week, against the week before
            let week = |start: NaiveDate| activity::period_summary(log, activity::Period::Week, start).worked;
            let (lw, wb) = (week(monday - Duration::days(7)), week(monday - Duration::days(14)));
            if lw >= 60.0 {
                lines.push(if wb >= 60.0 {
                    format!("All of last week: {} ({} the week before, {}).", fmt_hm(lw), more_less(lw - wb), fmt_hm(wb))
                } else {
                    format!("All of last week: {}.", fmt_hm(lw))
                });
            }
            a(headline, lines, None)
        }
        "breaks" => {
            let c = break_counts(hist, days_back(today, 30));
            let planned = c.taken + c.skipped + c.missed + c.failed;
            if planned == 0 {
                return a(
                    "No planned breaks recorded yet.".into(),
                    vec!["ZenMetrics keeps track of each planned break from version 0.3 on.".into()],
                    None,
                );
            }
            let pct = (c.taken as f64 / planned as f64 * 100.0).round();
            let verdict = if pct >= 80.0 { "Mostly, yes" } else if pct >= 50.0 { "About half the time" } else { "Mostly not" };
            let mut lines: Vec<String> = c
                .per_time
                .iter()
                .map(|(t, (n, s))| format!("{}: {} of {} taken", label_hm(t), n - s, n))
                .collect();
            if c.skipped + c.missed > 0 {
                lines.push(format!("{} skipped and {} missed in the last 30 days.", c.skipped, c.missed));
            }
            a(format!("{verdict} — {} of {planned} taken ({pct}%).", c.taken), lines, None)
        }
        "stretch" => {
            let days = load_days(log, days_back(today, 30));
            let all: Vec<(NaiveDate, f64, f64)> = days.iter().filter_map(|d| d.stretch.map(|(x, y)| (d.s.day, x, y))).collect();
            // the longest; on a tie, the most recent (`all` runs from today backwards)
            let best = all.iter().fold(None::<&(NaiveDate, f64, f64)>, |m, p| match m {
                Some(q) if q.2 - q.1 >= p.2 - p.1 => Some(q),
                _ => Some(p),
            });
            let Some(&(d, x, y)) = best else {
                return a(NOT_ENOUGH.into(), vec![], None);
            };
            let typical = median(worked(&days).filter_map(|d| d.stretch.map(|(x, y)| y - x)).collect());
            let mut lines = vec![];
            if let Some(m) = typical {
                lines.push(format!("On a typical day your longest stretch is {}.", fmt_hm(m)));
            }
            let over = all.iter().filter(|(_, x, y)| y - x >= LONG_STRETCH).count();
            if over > 0 {
                lines.push(format!("{over} day{} in the last 30 had a stretch of 3 hours or more.", if over == 1 { "" } else { "s" }));
            }
            a(format!("{} on {} ({}).", fmt_hm(y - x), fmt_day(d), fmt_range(time_of(x), time_of(y))), lines, Some(d))
        }
        "weekday" => {
            let days = load_days(log, days_back(today, 56));
            let mut by: [Vec<f64>; 7] = Default::default();
            for d in worked(&days) {
                by[d.s.day.weekday().num_days_from_monday() as usize].push(d.s.worked);
            }
            if by.iter().map(Vec::len).sum::<usize>() < 3 {
                return a(NOT_ENOUGH.into(), vec![], None);
            }
            let names = ["Mondays", "Tuesdays", "Wednesdays", "Thursdays", "Fridays", "Saturdays", "Sundays"];
            let mut avg: Vec<(usize, f64, usize)> = by
                .iter()
                .enumerate()
                .filter(|(_, v)| !v.is_empty())
                .map(|(i, v)| (i, v.iter().sum::<f64>() / v.len() as f64, v.len()))
                .collect();
            avg.sort_by(|p, q| q.1.total_cmp(&p.1));
            let (best, best_avg, _) = avg[0];
            let lines = avg.iter().map(|(i, m, n)| format!("{}: {} on average ({n} day{})", names[*i], fmt_hm(*m), if *n == 1 { "" } else { "s" })).collect();
            a(format!("{} — {} on average, over the last 8 weeks.", names[best], fmt_hm(best_avg)), lines, None)
        }
        "hours" => {
            let days = load_days(log, days_back(today, 30));
            let w: Vec<&Day> = worked(&days).collect();
            let firsts: Vec<(NaiveDate, f64)> = w.iter().filter_map(|d| d.s.first.map(|t| (d.s.day, secs_of_day(time_of(t))))).collect();
            let lasts: Vec<(NaiveDate, f64)> = w.iter().filter_map(|d| d.s.last.map(|t| (d.s.day, secs_of_day(time_of(t))))).collect();
            let (Some(f), Some(l)) = (median(firsts.iter().map(|x| x.1).collect()), median(lasts.iter().map(|x| x.1).collect())) else {
                return a(NOT_ENOUGH.into(), vec![], None);
            };
            let early = firsts.iter().min_by(|p, q| p.1.total_cmp(&q.1)).unwrap();
            let late = lasts.iter().max_by(|p, q| p.1.total_cmp(&q.1)).unwrap();
            a(
                format!("Usually {}.", fmt_range(from_secs_of_day(f), from_secs_of_day(l))),
                vec![
                    format!("Earliest start: {} on {}", fmt12(from_secs_of_day(early.1)), fmt_day(early.0)),
                    format!("Latest finish: {} on {}", fmt12(from_secs_of_day(late.1)), fmt_day(late.0)),
                    format!("From {} worked day{} in the last 30.", w.len(), if w.len() == 1 { "" } else { "s" }),
                ],
                None,
            )
        }
        "month" => {
            let first = today.with_day(1).unwrap();
            let n = (today - first).num_days() + 1;
            let this = activity::period_summary(log, activity::Period::Month, today);
            let total: f64 = this.days.iter().take(n as usize).map(|d| d.worked).sum();
            let wd = this.days.iter().take(n as usize).filter(|d| d.worked >= WORKED_DAY).count();
            if total < 60.0 {
                return a(NOT_ENOUGH.into(), vec![], None);
            }
            let prev_first = (first - Duration::days(1)).with_day(1).unwrap();
            let prev = activity::period_summary(log, activity::Period::Month, prev_first);
            let prev_same: f64 = prev.days.iter().take(n as usize).map(|d| d.worked).sum();
            let mut lines = vec![];
            if wd > 0 {
                lines.push(format!("{} a day on the {wd} day{} you worked.", fmt_hm(total / wd as f64), if wd == 1 { "" } else { "s" }));
            }
            if prev_same >= 60.0 {
                lines.push(format!(
                    "{} the first {n} days of {} ({}).",
                    capitalize(&more_less(total - prev_same)),
                    prev_first.format("%B"),
                    fmt_hm(prev_same)
                ));
            }
            a(format!("{} in {} so far.", fmt_hm(total), today.format("%B")), lines, None)
        }
        _ => None,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Break;
    use std::fs;

    fn at(d: NaiveDate, h: u32, m: u32) -> f64 {
        Local.from_local_datetime(&d.and_hms_opt(h, m, 0).unwrap()).unwrap().timestamp() as f64
    }

    /// 9:00–17:00 with a 10-min break at `brk` (or none), written as the app would.
    fn workday(dir: &std::path::Path, d: NaiveDate, brk: Option<(u32, u32)>) {
        let segs = match brk {
            Some((h, m)) => vec![
                Segment(at(d, 9, 0), at(d, h, m), "active".into()),
                Segment(at(d, h, m), at(d, h, m) + 600.0, "break".into()),
                Segment(at(d, h, m) + 600.0, at(d, 17, 0), "active".into()),
            ],
            None => vec![Segment(at(d, 9, 0), at(d, 17, 0), "active".into())],
        };
        fs::write(dir.join(format!("activity-{}.json", d.format("%Y-%m-%d"))), serde_json::to_string(&segs).unwrap()).unwrap();
    }

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn longest_stretch_ignores_short_blips_and_splits_on_breaks_and_pauses() {
        let d = day(2026, 11, 25);
        let segs = vec![
            Segment(at(d, 9, 0), at(d, 10, 0), "active".into()),
            Segment(at(d, 10, 0), at(d, 10, 0) + 30.0, "break".into()), // a 30 s blip doesn't count
            Segment(at(d, 10, 2), at(d, 12, 0), "active".into()),        // 2 min gap: same stretch
            Segment(at(d, 12, 0), at(d, 12, 30), "break".into()),
            Segment(at(d, 12, 30), at(d, 13, 0), "active".into()),
            Segment(at(d, 13, 20), at(d, 14, 0), "active".into()), // 20 min gap: new stretch
        ];
        assert_eq!(longest_stretch(&segs), Some((at(d, 9, 0), at(d, 12, 0))));
        assert_eq!(longest_stretch(&[]), None);
    }

    #[test]
    fn summary_suggestions_and_answers() {
        let dir = tempfile::tempdir().unwrap();
        let log = ActivityLog::new(dir.path().to_path_buf());
        let today = day(2026, 11, 27); // Friday
        // last week: Mon–Fri with a lunch break; this week: no breaks Mon–Thu, today a short morning
        for i in 0..5 {
            workday(dir.path(), day(2026, 11, 16) + Duration::days(i), Some((13, 0)));
        }
        for i in 0..4 {
            workday(dir.path(), day(2026, 11, 23) + Duration::days(i), None);
        }
        // the 11:30 break: skipped 4 times out of 5
        let mut hist = History::new();
        for (i, o) in ["skipped", "skipped", "taken", "skipped", "skipped"].iter().enumerate() {
            hist.insert(history::key(day(2026, 11, 20) + Duration::days(i as i64 * 1)), [("11:30".to_string(), o.to_string())].into());
        }
        let cfg = Config {
            breaks: vec![Break { start: "11:30".into(), end: "11:40".into() }],
            days: vec![0, 1, 2, 3, 4],
            ..Default::default()
        };

        let s = summary(&log, &hist, today);
        assert_eq!(s.title, "This week");
        assert_eq!(s.facts[0].value, "8h 00m");
        assert_eq!(s.facts[0].day, Some(day(2026, 11, 26)));
        assert_eq!(s.facts[1].value, "0 of 2 taken"); // the 23rd and 24th are this week
        assert_eq!(s.facts[1].note, "2 skipped · mostly 11:30 AM");
        assert_eq!(s.facts[2].value, "9:00 AM – 5:00 PM");

        let t = insights(&log, &hist, &cfg, today).tips;
        let ids: Vec<&str> = t.iter().map(|t| t.id.as_str()).collect();
        assert!(ids.contains(&"skipped-11:30"), "{ids:?}");
        let stretch = t.iter().find(|t| t.id.starts_with("stretch-")).expect("long stretches tip");
        assert_eq!(stretch.actions[0].start, "13:00"); // middle of 9–17
        assert_eq!(stretch.actions[0].end, "13:10");

        // a dismissed tip stays away until its date
        let mut cfg2 = cfg.clone();
        cfg2.dismissed_tips.insert("skipped-11:30".into(), "2026-12-11".into());
        assert!(insights(&log, &hist, &cfg2, today).tips.iter().all(|t| t.id != "skipped-11:30"));

        let w = answer("week", &log, &hist, today).unwrap();
        assert!(w.headline.starts_with("32h 00m so far"), "{}", w.headline);
        assert_eq!(w.lines.last().unwrap(), "All of last week: 39h 10m."); // nothing the week before that
        let b = answer("breaks", &log, &hist, today).unwrap();
        assert!(b.headline.starts_with("Mostly not — 1 of 5 taken"), "{}", b.headline);
        let st = answer("stretch", &log, &hist, today).unwrap();
        assert_eq!(st.headline, "8h 00m on Thu 26 Nov (9:00 AM – 5:00 PM).");
        assert_eq!(st.day, Some(day(2026, 11, 26)));
        assert!(answer("weekday", &log, &hist, today).unwrap().headline.contains("on average"));
        assert_eq!(answer("hours", &log, &hist, today).unwrap().headline, "Usually 9:00 AM – 5:00 PM.");
        // 5 × 7h 50m + 4 × 8h
        assert_eq!(answer("month", &log, &hist, today).unwrap().headline, "71h 10m in November so far.");
        assert!(answer("nope", &log, &hist, today).is_none());
    }

    /// Prints the summary, suggestions and every answer for a real data folder:
    /// `TLB_INSIGHTS_DIR=~/.local/share/zenmetrics cargo test real_data -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_data() {
        let dir = std::path::PathBuf::from(std::env::var("TLB_INSIGHTS_DIR").expect("TLB_INSIGHTS_DIR"));
        let log = ActivityLog::new(dir.clone());
        let hist = history::History::new(dir).all();
        let cfg = Config::default();
        let today = Local::now().date_naive();
        let ins = insights(&log, &hist, &cfg, today);
        println!("== {}", ins.summary.title);
        for f in &ins.summary.facts {
            println!("   {}: {} — {}", f.label, f.value, f.note);
        }
        for t in &ins.tips {
            println!("tip: {} / {}", t.text, t.detail);
        }
        for q in QUESTIONS {
            let a = answer(q.id, &log, &hist, today).unwrap();
            println!("\n? {}\n  {}", q.text, a.headline);
            for l in a.lines {
                println!("    {l}");
            }
        }
    }

    #[test]
    fn empty_history_gives_friendly_answers() {
        let dir = tempfile::tempdir().unwrap();
        let log = ActivityLog::new(dir.path().to_path_buf());
        let today = day(2026, 11, 30);
        for q in QUESTIONS {
            let a = answer(q.id, &log, &History::new(), today).unwrap();
            assert!(!a.headline.is_empty());
        }
        let s = summary(&log, &History::new(), today);
        assert_eq!(s.title, "Last week");
        assert_eq!(s.facts.len(), 3);
    }
}
