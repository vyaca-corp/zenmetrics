//! What happened to each planned break, day by day, in `breaks-history.json`:
//!
//! ```json
//! {"2026-11-30": {"11:30": "skipped", "13:00": "taken", "17:00": "missed"}}
//! ```
//!
//! Written whenever the schedule's record for today changes, and read back on
//! start so a restart doesn't forget today's skips. Insights use it for "you
//! skipped the 11:30 break 4 of the last 6 times".

use chrono::{NaiveDate, NaiveTime};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::schedule::{todays_breaks, Event, Scheduler};
use crate::store::{write_atomic, Config};

/// "HH:MM" → "taken" | "skipped" | "missed" | "failed"
pub type DayOutcomes = BTreeMap<String, String>;
pub type All = BTreeMap<String, DayOutcomes>;

pub struct History {
    path: PathBuf,
    cache: Mutex<Option<All>>,
}

fn outcome(ev: Event) -> Option<&'static str> {
    match ev {
        Event::Started | Event::Done => Some("taken"),
        Event::Skipped => Some("skipped"),
        Event::Missed => Some("missed"),
        Event::Failed => Some("failed"),
        Event::Warned => None,
    }
}

fn event(outcome: &str) -> Option<Event> {
    match outcome {
        "taken" => Some(Event::Done),
        "skipped" => Some(Event::Skipped),
        "missed" => Some(Event::Missed),
        "failed" => Some(Event::Failed),
        _ => None,
    }
}

pub fn key(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

impl History {
    pub fn new(dir: PathBuf) -> Self {
        History { path: dir.join("breaks-history.json"), cache: Mutex::new(None) }
    }

    pub fn all(&self) -> All {
        let mut c = self.cache.lock().unwrap();
        c.get_or_insert_with(|| {
            fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
        })
        .clone()
    }

    pub fn day(&self, day: NaiveDate) -> DayOutcomes {
        self.all().remove(&key(day)).unwrap_or_default()
    }

    /// Store `day`'s outcomes; writes only when something changed.
    pub fn set_day(&self, day: NaiveDate, outcomes: DayOutcomes) -> std::io::Result<()> {
        let mut all = self.all();
        let k = key(day);
        if all.get(&k).map(|o| o == &outcomes).unwrap_or(outcomes.is_empty()) {
            return Ok(());
        }
        if outcomes.is_empty() {
            all.remove(&k);
        } else {
            all.insert(k, outcomes);
        }
        write_atomic(&self.path, serde_json::to_string(&all)?.as_bytes())?;
        *self.cache.lock().unwrap() = Some(all);
        Ok(())
    }
}

/// Today's planned breaks and what happened to them, from the scheduler.
pub fn snapshot(sched: &Scheduler, cfg: &Config, day: NaiveDate) -> DayOutcomes {
    todays_breaks(cfg, day)
        .into_iter()
        .filter_map(|(s, _)| {
            let o = outcome(*sched.events.get(&(s.date(), s.time()))?)?;
            Some((s.format("%H:%M").to_string(), o.to_string()))
        })
        .collect()
}

/// Put a stored day back into the scheduler (after a restart). Doesn't touch a
/// break that is running right now.
pub fn restore_into(sched: &mut Scheduler, day: NaiveDate, outcomes: &DayOutcomes) {
    for (hm, o) in outcomes {
        let (Ok(t), Some(ev)) = (NaiveTime::parse_from_str(hm, "%H:%M"), event(o)) else { continue };
        let k = (day, t);
        if sched.events.get(&k) != Some(&Event::Started) {
            sched.events.insert(k, ev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Break;

    #[test]
    fn records_and_restores_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let h = History::new(dir.path().to_path_buf());
        let cfg = Config {
            breaks: vec![Break { start: "11:30".into(), end: "11:40".into() }, Break { start: "13:00".into(), end: "13:40".into() }],
            days: vec![0, 1, 2, 3, 4, 5, 6],
            ..Default::default()
        };
        let day = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let mut s = Scheduler::new(true);
        let nine = day.and_hms_opt(9, 0, 0).unwrap();
        s.skip_next(&cfg, nine);
        let snap = snapshot(&s, &cfg, day);
        assert_eq!(snap.get("11:30").map(String::as_str), Some("skipped"));
        assert_eq!(snap.len(), 1);
        h.set_day(day, snap).unwrap();

        // a fresh app (restart) reads it back: the 11:30 break stays skipped
        let h2 = History::new(dir.path().to_path_buf());
        let mut s2 = Scheduler::new(true);
        restore_into(&mut s2, day, &h2.day(day));
        assert_eq!(s2.next_break(&cfg, nine).unwrap().0.format("%H:%M").to_string(), "13:00");
        // undo is recorded too (the entry goes away)
        s2.unskip_today(&cfg, nine);
        h2.set_day(day, snapshot(&s2, &cfg, day)).unwrap();
        assert!(History::new(dir.path().to_path_buf()).day(day).is_empty());
    }
}
