//! Which services run on which day.

use super::feed::Feed;
use crate::error::TransitError;
use std::collections::{BTreeMap, BTreeSet};

const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

struct Rule {
    service: String,
    weekdays: [bool; 7],
    first_day: i32,
    last_day: i32,
}

#[derive(Default)]
struct Exceptions {
    added: BTreeSet<String>,
    removed: BTreeSet<String>,
}

pub struct Calendar {
    rules: Vec<Rule>,
    exceptions: BTreeMap<i32, Exceptions>,
}

/// Days since 1 January 1970 of a date like `20260131`.
/// <https://howardhinnant.github.io/date_algorithms.html#days_from_civil>
fn parse_date(date: &str) -> Option<i32> {
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = date[..4].parse().ok()?;
    let month: i32 = date[4..6].parse().ok()?;
    let day: i32 = date[6..].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = year - i32::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// 0 for Monday to 6 for Sunday.
fn weekday(day: i32) -> usize {
    (day + 3).rem_euclid(7) as usize
}

impl Calendar {
    pub fn read(feed: &mut Feed) -> Result<Self, TransitError> {
        let mut rules = Vec::new();
        feed.read_optional("calendar.txt", &["service_id"], |row| {
            let Some(service) = row.get("service_id") else {
                return;
            };
            rules.push(Rule {
                service: service.to_string(),
                weekdays: WEEKDAYS.map(|name| row.get(name) == Some("1")),
                first_day: row.get("start_date").and_then(parse_date).unwrap_or(0),
                last_day: row
                    .get("end_date")
                    .and_then(parse_date)
                    .unwrap_or(i32::MAX / 2),
            });
        })?;
        let mut exceptions: BTreeMap<i32, Exceptions> = BTreeMap::new();
        let columns = ["service_id", "date", "exception_type"];
        feed.read_optional("calendar_dates.txt", &columns, |row| {
            let day = row.get("date").and_then(parse_date);
            let (Some(service), Some(day)) = (row.get("service_id"), day) else {
                return;
            };
            let on_day = exceptions.entry(day).or_default();
            match row.get("exception_type") {
                Some("1") => on_day.added.insert(service.to_string()),
                Some("2") => on_day.removed.insert(service.to_string()),
                _ => false,
            };
        })?;
        Ok(Self { rules, exceptions })
    }

    fn services_on(&self, day: i32) -> BTreeSet<&str> {
        let mut services: BTreeSet<&str> = self
            .rules
            .iter()
            .filter(|r| (r.first_day..=r.last_day).contains(&day) && r.weekdays[weekday(day)])
            .map(|r| r.service.as_str())
            .collect();
        if let Some(on_day) = self.exceptions.get(&day) {
            services.retain(|s| !on_day.removed.contains(*s));
            services.extend(on_day.added.iter().map(String::as_str));
        }
        services
    }

    /// Services of the busiest working day, or of the busiest day if the feed has no trips on
    /// working days. `trips` counts the trips of each service in the city, so that operators from
    /// elsewhere do not matter.
    pub fn typical_day(
        &self,
        trips: &BTreeMap<String, u32>,
    ) -> Result<BTreeSet<String>, TransitError> {
        if self.rules.is_empty() && self.exceptions.is_empty() {
            // Without a calendar, take the service with most trips.
            let busiest = trips.iter().max_by_key(|(_, &count)| count);
            return Ok(busiest
                .map(|(service, _)| service.clone())
                .into_iter()
                .collect());
        }
        // Two weeks from the start and one in the middle of each service show every weekday.
        let mut days: BTreeSet<i32> = self.exceptions.keys().copied().collect();
        for rule in self.rules.iter().filter(|r| trips.contains_key(&r.service)) {
            let middle = rule.first_day + (rule.last_day - rule.first_day) / 2;
            days.extend(rule.first_day..=rule.last_day.min(rule.first_day.saturating_add(13)));
            days.extend(middle..=rule.last_day.min(middle.saturating_add(6)));
        }
        let mut best: Option<((bool, u32), i32)> = None;
        for day in days {
            let services = self.services_on(day);
            let count: u32 = services.iter().filter_map(|s| trips.get(*s)).sum();
            let rank = (weekday(day) < 5, count);
            if count > 0 && best.is_none_or(|(best, _)| rank > best) {
                best = Some((rank, day));
            }
        }
        let (_, day) = best.ok_or_else(|| {
            TransitError::Gtfs("the calendar has no day with service in the city".into())
        })?;
        Ok(self
            .services_on(day)
            .into_iter()
            .map(str::to_string)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_weekdays() {
        assert_eq!(parse_date("19700101"), Some(0));
        assert_eq!(parse_date("20000301"), Some(11_017));
        // 5 January 2026 was a Monday.
        assert_eq!(parse_date("20260105").map(weekday), Some(0));
        for bad in ["2026-1-5", "20261301", "", "2026010"] {
            assert_eq!(parse_date(bad), None);
        }
    }
}
