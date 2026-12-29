//! Conditional tags are evaluated once for a fixed trip snapshot.
use anyhow::{Context, Result, bail};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    #[default]
    General,
    Delivery,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(default, deny_unknown_fields)]
pub struct TripContext {
    pub purpose: Purpose,
    pub wet: Option<bool>,
    pub instant: Option<String>,
    pub timezone: Option<String>,
    pub strict: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    clock: Option<(Timestamp, TimeZone)>,
    pub purpose: Purpose,
    wet: Option<bool>,
}

impl TripContext {
    pub(crate) fn snapshot(&self) -> Result<Snapshot> {
        let clock = match (&self.instant, &self.timezone) {
            (None, None) => None,
            (Some(when), Some(zone)) => Some((
                when.parse::<Timestamp>()
                    .context("invalid RFC3339 instant")?,
                TimeZone::get(zone).context("unknown IANA timezone")?,
            )),
            _ => bail!("supply instant and timezone together"),
        };
        Ok(Snapshot {
            clock,
            wet: self.wet,
            purpose: self.purpose,
        })
    }
}

fn minutes(raw: &str) -> Option<u32> {
    let (h, m) = raw.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h = h.parse::<u32>().ok()?;
    let m = m.parse::<u32>().ok()?;
    (h < 24 && m < 60 || h == 24 && m == 0).then_some(h * 60 + m)
}

fn day(raw: &str) -> Option<u32> {
    ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .iter()
        .position(|&s| s == raw)
        .map(|d| d as u32)
}

fn weekday(raw: &str, today: u32) -> Option<bool> {
    let mut matched = false;
    for span in raw.split(',') {
        let (a, b) = span.split_once('-').unwrap_or((span, span));
        let (a, b) = (day(a)?, day(b)?);
        matched |= (today + 7 - a) % 7 <= (b + 7 - a) % 7;
    }
    Some(matched)
}

impl Snapshot {
    fn matches(&self, raw: &str, zone: Option<&str>) -> Option<bool> {
        let expr = raw.trim();
        let expr = if let Some(inner) = expr.strip_prefix('(') {
            inner.strip_suffix(')')?.trim()
        } else {
            expr
        };
        if expr == "wet" {
            return self.wet;
        }
        let (instant, fallback) = self.clock.as_ref()?;
        let local = match zone {
            Some(name) => TimeZone::get(name).ok()?.to_datetime(*instant),
            None => fallback.to_datetime(*instant),
        };
        let mut today = local.weekday().to_monday_zero_offset() as u32;
        let now = local.hour() as u32 * 60 + local.minute() as u32;
        let (days, times) = match expr.split_once(' ') {
            Some((d, t)) => (Some(d), Some(t.trim())),
            None if expr.contains(':') => (None, Some(expr)),
            None => (Some(expr), None),
        };
        let mut active = true;
        if let Some(times) = times {
            let (start, end) = times.split_once('-')?;
            let (start, end) = (minutes(start)?, minutes(end)?);
            if start == end || start == 1440 {
                return None;
            }
            if end < start && now < end {
                today = (today + 6) % 7;
            }
            active = if end < start {
                now >= start || now < end
            } else {
                (start..end).contains(&now)
            };
        }
        Some(
            active
                & match days {
                    Some(days) => weekday(days, today)?,
                    None => true,
                },
        )
    }

    /// The last matching clause wins. Unknown conditions cannot be treated as false.
    pub(crate) fn select<'a>(
        &self,
        raw: &'a str,
        zone: Option<&str>,
    ) -> Result<Option<&'a str>, ()> {
        let mut value = Ok(None);
        for part in raw.split(';') {
            let (v, expr) = part.split_once('@').ok_or(())?;
            match self.matches(expr, zone) {
                Some(true) if !v.trim().is_empty() => value = Ok(Some(v.trim())),
                Some(false) => (),
                _ => value = Err(()),
            }
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overnight_week_boundary_and_dst() {
        let matches = |time: &str, expr| {
            TripContext {
                instant: Some(time.to_owned()),
                timezone: Some("Europe/Helsinki".into()),
                ..TripContext::default()
            }
            .snapshot()
            .unwrap()
            .matches(expr, None)
        };
        assert_eq!(
            matches("2026-01-04T23:59:00Z", "Su 22:00-02:00"),
            Some(true)
        );
        assert_eq!(
            matches("2026-01-05T00:00:00Z", "Su 22:00-02:00"),
            Some(false)
        );
        for time in ["2026-10-25T00:15:00Z", "2026-10-25T01:15:00Z"] {
            assert_eq!(matches(time, "Fr-Mo 03:00-03:30"), Some(true));
        }
        assert_eq!(
            matches("2026-03-29T01:00:00Z", "Su 03:00-04:00"),
            Some(false)
        );
        assert_eq!(matches("2026-01-05T00:00:00Z", "PH"), None);
    }
}
