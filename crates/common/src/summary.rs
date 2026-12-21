//! The weekly remote access summary, shared by the service (which sends it) and the tray
//! app (which shows a preview on the Remote access page).

use chrono::{DateTime, Duration, Utc};

use crate::model::{format_duration, RemoteOutage, Resolution};

pub struct WeeklySummary {
    /// "Remote access last week: 99.8% reachable"
    pub title: String,
    /// "3 drops, 22 min in total. 2 fixed by retrying, 1 came back by itself. Your public IP changed twice."
    pub body: String,
}

fn times(n: usize) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The public IP address changed between the start and the end of a drop.
pub fn ip_changed(o: &RemoteOutage) -> bool {
    !o.public_ip_before.is_empty() && !o.public_ip_after.is_empty() && o.public_ip_before != o.public_ip_after
}

/// Summary of the 7 days before `now`.
pub fn weekly_summary(outages: &[RemoteOutage], now: DateTime<Utc>) -> WeeklySummary {
    let from = now - Duration::days(7);
    let mut down_secs: i64 = 0;
    let mut drops = 0usize;
    let (mut retry, mut toggle, mut itself, mut ongoing, mut other) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut ip_changes = 0usize;
    let mut internet = 0usize;
    for o in outages {
        let end = o.end.unwrap_or(now).min(now);
        if end <= from || o.start >= now {
            continue;
        }
        down_secs += (end - o.start.max(from)).num_seconds().max(0);
        if o.start < from {
            continue; // Started the week before: its time counts, but not as one of this week's drops.
        }
        drops += 1;
        match o.resolution {
            Resolution::FixedByRetry => retry += 1,
            Resolution::FixedByRemoteAccessRestart => toggle += 1,
            Resolution::CameBackByItself => itself += 1,
            Resolution::Ongoing => ongoing += 1,
            _ => other += 1,
        }
        if ip_changed(o) {
            ip_changes += 1;
        }
        if o.internet_down {
            internet += 1;
        }
    }
    let week = 7.0 * 24.0 * 3600.0;
    let percent = (100.0 - down_secs as f64 / week * 100.0).clamp(0.0, 100.0);
    let percent_text = if percent >= 99.95 && down_secs > 0 {
        "99.9".to_string()
    } else if percent >= 99.95 {
        "100".to_string()
    } else {
        format!("{percent:.1}")
    };
    let title = format!("Remote access last week: {percent_text}% reachable");

    if drops == 0 && down_secs == 0 {
        return WeeklySummary { title, body: "No drops all week.".into() };
    }
    let mut parts = vec![format!(
        "{}, {} in total.",
        plural(drops, "drop", "drops"),
        format_duration(down_secs)
    )];
    let mut how = Vec::new();
    if retry > 0 {
        how.push(format!("{retry} fixed by retrying"));
    }
    if toggle > 0 {
        how.push(format!("{toggle} fixed by turning remote access off and on"));
    }
    if itself > 0 {
        how.push(format!("{itself} came back by itself"));
    }
    if other > 0 {
        how.push(format!("{other} ended when Plex stopped or remote access was turned off"));
    }
    if ongoing > 0 {
        how.push(format!("{ongoing} still down"));
    }
    if !how.is_empty() {
        let mut text = how.join(", ");
        if let Some(first) = text.get(0..1) {
            text = first.to_uppercase() + &text[1..];
        }
        parts.push(format!("{text}."));
    }
    if internet > 0 {
        parts.push(if internet == 1 {
            "Your internet connection itself was down during one of them.".to_string()
        } else {
            format!("Your internet connection itself was down during {internet} of them.")
        });
    }
    if ip_changes > 0 {
        parts.push(format!("Your public IP changed {}.", times(ip_changes)));
    }
    WeeklySummary { title, body: parts.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drop(start_mins_ago: i64, mins: i64, res: Resolution, ip: (&str, &str)) -> RemoteOutage {
        let now = Utc::now();
        RemoteOutage {
            start: now - Duration::minutes(start_mins_ago),
            end: Some(now - Duration::minutes(start_mins_ago - mins)),
            resolution: res,
            cause: String::new(),
            public_ip_before: ip.0.into(),
            public_ip_after: ip.1.into(),
            internet_down: false,
            fixes: Vec::new(),
        }
    }

    #[test]
    fn quiet_week() {
        let s = weekly_summary(&[], Utc::now());
        assert_eq!(s.title, "Remote access last week: 100% reachable");
        assert_eq!(s.body, "No drops all week.");
    }

    #[test]
    fn counts_and_ip_changes() {
        let list = vec![
            drop(600, 10, Resolution::FixedByRetry, ("1.1.1.1", "2.2.2.2")),
            drop(300, 12, Resolution::CameBackByItself, ("", "")),
            drop(60 * 24 * 9, 30, Resolution::FixedByRetry, ("", "")), // last week: ignored
        ];
        let s = weekly_summary(&list, Utc::now());
        assert!(s.title.starts_with("Remote access last week: 99.8"), "{}", s.title);
        assert_eq!(
            s.body,
            "2 drops, 22 min in total. 1 fixed by retrying, 1 came back by itself. Your public IP changed once."
        );
    }
}
