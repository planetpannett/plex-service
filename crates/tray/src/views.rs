//! Turning the service's status into what the windows show.

use chrono::{DateTime, Local, Utc};
use pms_common::{
    format_bytes, format_duration, OptimiseInfo, PlexOutage, PlexState, RemoteOutage, RemoteState, Resolution,
    StatusInfo,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::{AuxStatusRow, BackupRow, HealthBar, HealthTile, HistoryRow, Segment};

pub fn plex_state_index(s: Option<&StatusInfo>) -> i32 {
    match s.map(|s| s.plex) {
        Some(PlexState::Running) => 0,
        Some(PlexState::Updating) => 1,
        Some(PlexState::Stopped) => 2,
        Some(PlexState::Starting) => 3,
        Some(PlexState::Stopping) => 4,
        None => 5,
    }
}

pub fn status_text(s: Option<&StatusInfo>, error: &str) -> String {
    let Some(s) = s else {
        return if error.is_empty() { "Can't reach the service".into() } else { error.to_string() };
    };
    if !s.plex_installed && s.plex == PlexState::Stopped {
        return "Plex Media Server isn't installed".into();
    }
    match s.plex {
        PlexState::Running => match s.running_since {
            Some(t) => format!("Running · up {}", format_duration((Utc::now() - t).num_seconds())),
            None => "Running".into(),
        },
        PlexState::Stopped => match &s.last_down {
            Some(o) if o.end.is_none() => format!("Stopped · {}", o.reason.to_lowercase()),
            _ => "Stopped".into(),
        },
        other => other.describe().to_string(),
    }
}

pub fn tooltip(s: Option<&StatusInfo>) -> String {
    let text = match s {
        None => "service not reachable".to_string(),
        Some(s) => {
            let mut t = s.plex.describe().to_lowercase();
            if s.remote.state.is_down() {
                t.push_str(" · remote access down");
            }
            t
        }
    };
    let tip = format!("Plex Media Server: {text}");
    // Windows limits tray tooltips to 127 characters.
    tip.chars().take(120).collect()
}

/// 0 good, 1 working on it, 2 bad, 3 neutral
pub fn remote_tone(state: RemoteState) -> i32 {
    match state {
        RemoteState::Reachable => 0,
        RemoteState::Waiting | RemoteState::Unknown => 1,
        RemoteState::NotReachable | RemoteState::InternetDown => 2,
        _ => 3,
    }
}

/// Red segments for drops within the last `hours`, as fractions of the bar.
pub fn segments(history: &[RemoteOutage], hours: i64) -> (Vec<Segment>, f64, usize) {
    let now = Utc::now();
    let from = now - chrono::Duration::hours(hours);
    let total = (now - from).num_seconds() as f64;
    let mut out = Vec::new();
    let mut down = 0f64;
    let mut count = 0;
    for o in history {
        let end = o.end.unwrap_or(now);
        if end < from {
            continue;
        }
        let start = o.start.max(from);
        let secs = (end - start).num_seconds().max(0) as f64;
        down += secs;
        count += 1;
        out.push(Segment {
            start: ((start - from).num_seconds() as f64 / total) as f32,
            width: (secs / total) as f32,
        });
    }
    let up_pct = if total > 0.0 { (1.0 - down / total) * 100.0 } else { 100.0 };
    (out, up_pct, count)
}

pub fn remote_summary(s: &StatusInfo, history: &[RemoteOutage]) -> String {
    let r = &s.remote;
    if r.state.is_down() {
        let since = r.since.map(|t| format_duration((Utc::now() - t).num_seconds())).unwrap_or_default();
        let mut text = if since.is_empty() { "Down".to_string() } else { format!("Down for {since}") };
        if !r.next_action.is_empty() {
            match r.next_action_at {
                Some(at) if at > Utc::now() => text.push_str(&format!(
                    " · next: {} at {}",
                    r.next_action.to_lowercase(),
                    at.with_timezone(&Local).format("%H:%M")
                )),
                Some(_) => text.push_str(&format!(" · next: {}", r.next_action.to_lowercase())),
                None => text.push_str(&format!(" · {}", r.next_action.to_lowercase())),
            }
        }
        if !r.message.is_empty() {
            text.push_str(&format!(" · Plex says: {}", r.message));
        }
        return text;
    }
    let (count, down_secs, last) = drops_in(history, 24);
    match count {
        0 => "No drops in the last 24 hours".to_string(),
        1 => format!(
            "1 drop in the last 24 hours · down {} · {}",
            format_duration(down_secs),
            last.map(|o| o.resolution.describe()).unwrap_or("")
        ),
        n => format!("{n} drops in the last 24 hours · down {} in total", format_duration(down_secs)),
    }
}

/// Drops within the last `hours`: how many, total seconds down, and the latest one.
fn drops_in(history: &[RemoteOutage], hours: i64) -> (usize, i64, Option<&RemoteOutage>) {
    let now = Utc::now();
    let from = now - chrono::Duration::hours(hours);
    let recent: Vec<&RemoteOutage> = history.iter().filter(|o| o.end.unwrap_or(now) >= from).collect();
    let secs = recent
        .iter()
        .map(|o| (o.end.unwrap_or(now) - o.start.max(from)).num_seconds().max(0))
        .sum();
    (recent.len(), secs, recent.last().copied())
}

/// One short line for the flyout's remote access card.
pub fn flyout_remote_summary(s: &StatusInfo, history: &[RemoteOutage]) -> String {
    let r = &s.remote;
    if r.state.is_down() {
        let since = r.since.map(|t| format_duration((Utc::now() - t).num_seconds())).unwrap_or_default();
        let mut text = if since.is_empty() { "Down".to_string() } else { format!("Down for {since}") };
        if let Some(at) = r.next_action_at.filter(|at| *at > Utc::now()) {
            text.push_str(&format!(" · next fix at {}", at.with_timezone(&Local).format("%H:%M")));
        } else if r.state == RemoteState::InternetDown {
            text.push_str(" · internet is down");
        }
        return text;
    }
    let (count, down_secs, _) = drops_in(history, 24);
    match count {
        0 => "No drops in the last 24 hours".to_string(),
        1 => format!("1 drop in 24 h · down {}", format_duration(down_secs)),
        n => format!("{n} drops in 24 h · down {} in total", format_duration(down_secs)),
    }
}

pub fn aux_rows(s: Option<&StatusInfo>) -> ModelRc<AuxStatusRow> {
    let rows: Vec<AuxStatusRow> = s
        .map(|s| {
            s.aux
                .iter()
                .map(|a| AuxStatusRow { name: a.name.clone().into(), running: a.running, url: a.url.clone().into() })
                .collect()
        })
        .unwrap_or_default();
    ModelRc::new(VecModel::from(rows))
}

pub fn segments_model(v: Vec<Segment>) -> ModelRc<Segment> {
    ModelRc::new(VecModel::from(v))
}

fn local(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%a %d %b %H:%M").to_string()
}

pub fn plex_outage_rows(list: &[PlexOutage]) -> ModelRc<HistoryRow> {
    let rows: Vec<HistoryRow> = list
        .iter()
        .rev()
        .take(30)
        .map(|o| {
            let secs = (o.end.unwrap_or_else(Utc::now) - o.start).num_seconds();
            let text = if o.detail.is_empty() { o.reason.clone() } else { format!("{} · {}", o.reason, o.detail) };
            HistoryRow {
                when: local(o.start).into(),
                text: text.into(),
                result: if o.end.is_none() {
                    "still down".into()
                } else {
                    format!("down {}", format_duration(secs)).into()
                },
                tone: if o.end.is_none() { 2 } else if o.intentional { 3 } else { 2 },
            }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

pub struct OptimiseView {
    pub size: SharedString,
    pub free: SharedString,
    pub free_note: SharedString,
    pub free_high: bool,
    pub last_deep: SharedString,
    pub photo: SharedString,
    pub transcode: SharedString,
    pub task: SharedString,
    pub sqlite: bool,
    pub runs: ModelRc<HistoryRow>,
    pub backups: ModelRc<BackupRow>,
}

pub fn optimise_view(info: &OptimiseInfo) -> OptimiseView {
    let (free, note, high) = match info.free_percent {
        Some(p) if p >= 20.0 => (format!("{p:.0}%"), "High: a deep clean would help".to_string(), true),
        Some(p) if p >= 8.0 => (format!("{p:.0}%"), "A deep clean would help a little".to_string(), false),
        Some(p) => (format!("{p:.0}%"), "Low: nothing to gain yet".to_string(), false),
        None => ("–".to_string(), String::new(), false),
    };
    let runs: Vec<HistoryRow> = info
        .history
        .iter()
        .map(|r| HistoryRow {
            when: local(r.started).into(),
            text: format!("{} · {}", r.trigger, r.summary).into(),
            result: if r.ok {
                if r.freed_bytes > 0 { format!("freed {}", format_bytes(r.freed_bytes)).into() } else { "OK".into() }
            } else {
                "problems".into()
            },
            tone: if r.ok { 0 } else { 2 },
        })
        .collect();
    let backups: Vec<BackupRow> = info
        .backups
        .iter()
        .map(|b| BackupRow {
            name: b.name.clone().into(),
            text: format!(
                "Backup {} · {}",
                b.created.map(local).unwrap_or_else(|| b.name.clone()),
                format_bytes(b.size)
            )
            .into(),
        })
        .collect();
    OptimiseView {
        size: if info.blobs_size > 0 {
            format!("{} (+{} blobs)", format_bytes(info.db_size), format_bytes(info.blobs_size)).into()
        } else {
            format_bytes(info.db_size).into()
        },
        free: free.into(),
        free_note: note.into(),
        free_high: high,
        last_deep: info.last_deep_clean.map(local).unwrap_or_else(|| "Never".into()).into(),
        photo: format_bytes(info.photo_cache_size).into(),
        transcode: format_bytes(info.transcode_size).into(),
        task: info.task.clone().unwrap_or_default().into(),
        sqlite: info.sqlite_found,
        runs: ModelRc::new(VecModel::from(runs)),
        backups: ModelRc::new(VecModel::from(backups)),
    }
}

// ---------------------------------------------------------------- remote access history

/// One drop, or several close together shown as one.
#[derive(Clone, Debug)]
pub struct DropGroup {
    pub start: DateTime<Utc>,
    /// None while still down.
    pub end: Option<DateTime<Utc>>,
    pub members: Vec<RemoteOutage>,
    pub down_secs: i64,
}

impl DropGroup {
    pub fn ongoing(&self) -> bool {
        self.end.is_none()
    }

    pub fn last(&self) -> &RemoteOutage {
        self.members.last().expect("a group always has a drop")
    }

    /// The public IP address changed during (or between) these drops.
    pub fn ip_changed(&self) -> bool {
        self.members.iter().any(|o| {
            !o.public_ip_before.is_empty() && !o.public_ip_after.is_empty() && o.public_ip_before != o.public_ip_after
        })
    }

    pub fn internet_down(&self) -> bool {
        self.members.iter().any(|o| o.internet_down || o.cause == "Internet down")
    }

    pub fn cause(&self) -> String {
        if self.internet_down() {
            return "Internet down".into();
        }
        let mut causes: Vec<&str> = self.members.iter().map(|o| o.cause.as_str()).filter(|c| !c.is_empty()).collect();
        causes.dedup();
        causes.first().map(|c| c.to_string()).unwrap_or_else(|| "No reason given".into())
    }

    pub fn fixed_automatically(&self) -> bool {
        matches!(self.last().resolution, Resolution::FixedByRetry | Resolution::FixedByRemoteAccessRestart)
    }
}

/// Group drops less than `merge_minutes` apart (0 = never). Oldest first.
pub fn group_drops(history: &[RemoteOutage], merge_minutes: i64) -> Vec<DropGroup> {
    let now = Utc::now();
    let mut sorted: Vec<&RemoteOutage> = history.iter().collect();
    sorted.sort_by_key(|o| o.start);
    let mut groups: Vec<DropGroup> = Vec::new();
    for o in sorted {
        let secs = (o.end.unwrap_or(now) - o.start).num_seconds().max(0);
        if let Some(g) = groups.last_mut() {
            let gap = g.end.map(|e| (o.start - e).num_minutes()).unwrap_or(0);
            if merge_minutes > 0 && g.end.is_some() && gap <= merge_minutes {
                g.end = o.end;
                g.down_secs += secs;
                g.members.push(o.clone());
                continue;
            }
        }
        groups.push(DropGroup { start: o.start, end: o.end, members: vec![o.clone()], down_secs: secs });
    }
    groups
}

pub fn drop_row(g: &DropGroup, key: i32) -> crate::DropRow {
    let mut text = if g.members.len() > 1 {
        format!("{} drops · down {} in total", g.members.len(), format_duration(g.down_secs))
    } else if g.ongoing() {
        format!("Down for {}", format_duration(g.down_secs))
    } else {
        format!("Down {}", format_duration(g.down_secs))
    };
    text.push_str(&format!(" · {}", g.cause()));
    if g.ip_changed() {
        let before = g.members.iter().map(|o| o.public_ip_before.as_str()).find(|ip| !ip.is_empty()).unwrap_or("");
        let after = g.members.iter().rev().map(|o| o.public_ip_after.as_str()).find(|ip| !ip.is_empty()).unwrap_or("");
        text.push_str(&format!(" · IP {before} → {after}"));
    }
    let (tag, tag_tone) = if g.internet_down() {
        ("Internet down", 2)
    } else if g.ip_changed() {
        ("Public IP changed", 1)
    } else {
        ("Plex", 3)
    };
    crate::DropRow {
        tag: tag.into(),
        tag_tone,
        when: local(g.start).into(),
        text: text.into(),
        result: if g.ongoing() { "still down".into() } else { g.last().resolution.describe().into() },
        tone: if g.ongoing() {
            2
        } else if g.fixed_automatically() {
            0
        } else {
            3
        },
        key,
    }
}

fn hm(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%H:%M:%S").to_string()
}

/// Everything known about a drop, for the details panel.
pub fn drop_details(g: &DropGroup) -> (String, String) {
    let title = if g.members.len() > 1 {
        format!("{} drops close together", g.members.len())
    } else if g.ongoing() {
        "Remote access is down".to_string()
    } else {
        "Remote access drop".to_string()
    };
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Started {}", g.start.with_timezone(&Local).format("%a %d %b %Y, %H:%M:%S")));
    match g.end {
        Some(e) => lines.push(format!("Ended {} · down {}", hm(e), format_duration(g.down_secs))),
        None => lines.push(format!("Still down · {} so far", format_duration(g.down_secs))),
    }
    lines.push(String::new());
    lines.push(format!("Plex said: {}", g.cause()));
    lines.push(if g.internet_down() {
        "Internet: this PC couldn't reach plex.tv during the drop, so the internet connection itself was down.".into()
    } else {
        "Internet: working (plex.tv could be reached).".into()
    });
    let first = &g.members[0];
    let last = g.last();
    match (first.public_ip_before.as_str(), last.public_ip_after.as_str()) {
        (b, a) if !b.is_empty() && !a.is_empty() && b != a => lines.push(format!(
            "Public IP: changed from {b} to {a}. Your internet provider gave your router a new address, which makes remote access drop until Plex notices."
        )),
        (b, _) if !b.is_empty() => lines.push(format!("Public IP: {b} (unchanged)")),
        (_, a) if !a.is_empty() => lines.push(format!("Public IP afterwards: {a}")),
        _ => lines.push("Public IP: not known".into()),
    }
    let fixes: Vec<&pms_common::FixAttempt> = g.members.iter().flat_map(|o| o.fixes.iter()).collect();
    lines.push(String::new());
    if fixes.is_empty() {
        lines.push("Fixes tried: none".into());
    } else {
        lines.push("Fixes tried:".into());
        for f in fixes {
            lines.push(format!("  {} {} — {}", hm(f.at), f.action, f.result));
        }
    }
    if !g.ongoing() {
        lines.push(String::new());
        lines.push(format!("How it ended: {}", last.resolution.describe()));
    }
    if g.members.len() > 1 {
        lines.push(String::new());
        lines.push("The drops:".into());
        for o in &g.members {
            let secs = (o.end.unwrap_or_else(Utc::now) - o.start).num_seconds();
            lines.push(format!("  {} · {}", hm(o.start), format_duration(secs)));
        }
    }
    (title, lines.join("\n"))
}

pub struct RemoteSummary {
    pub stats: Vec<crate::StatTile>,
    pub days: Vec<crate::DayBar>,
    /// Text for each day's bar when clicked.
    pub day_texts: Vec<String>,
    pub range: String,
    pub advice: String,
}

pub fn remote_summary_view(groups: &[DropGroup], history: &[RemoteOutage], status: Option<&StatusInfo>) -> RemoteSummary {
    let now = Utc::now();
    let week = now - chrono::Duration::days(7);
    let month = now - chrono::Duration::days(31);
    let in_week: Vec<&DropGroup> = groups.iter().filter(|g| g.end.unwrap_or(now) >= week).collect();
    let in_month: Vec<&DropGroup> = groups.iter().filter(|g| g.end.unwrap_or(now) >= month).collect();
    let week_down: i64 = in_week.iter().map(|g| g.down_secs).sum();
    let longest = in_month.iter().map(|g| g.down_secs).max().unwrap_or(0);
    let ended: Vec<&&DropGroup> = in_month.iter().filter(|g| !g.ongoing()).collect();
    let fixed = ended.iter().filter(|g| g.fixed_automatically()).count();

    let stats = vec![
        crate::StatTile { label: "Drops this week".into(), value: in_week.len().to_string().into() },
        crate::StatTile {
            label: "Down this week".into(),
            value: if week_down == 0 { "none".into() } else { format_duration(week_down).into() },
        },
        crate::StatTile {
            label: "Longest (31 days)".into(),
            value: if longest == 0 { "–".into() } else { format_duration(longest).into() },
        },
        crate::StatTile {
            label: "Fixed by the service".into(),
            value: if ended.is_empty() { "–".into() } else { format!("{fixed} of {}", ended.len()).into() },
        },
    ];

    // Seconds down on each of the last 31 local days.
    let today = Local::now().date_naive();
    let mut per_day = vec![(0i64, 0usize); 31];
    let mut day_names = Vec::with_capacity(31);
    for (i, slot) in per_day.iter_mut().enumerate() {
        let date = today - chrono::Duration::days(30 - i as i64);
        day_names.push(date.format("%a %d %b").to_string());
        let Some(start) = date.and_hms_opt(0, 0, 0).and_then(|d| d.and_local_timezone(Local).earliest()) else {
            continue;
        };
        let start = start.with_timezone(&Utc);
        let end = start + chrono::Duration::days(1);
        for o in history {
            let (s, e) = (o.start.max(start), o.end.unwrap_or(now).min(end));
            if e > s {
                slot.0 += (e - s).num_seconds();
                if o.start >= start && o.start < end {
                    slot.1 += 1;
                }
            }
        }
    }
    let max = per_day.iter().map(|d| d.0).max().unwrap_or(0).max(60) as f64;
    let days = per_day
        .iter()
        .map(|(secs, _)| crate::DayBar { height: ((*secs as f64).sqrt() / max.sqrt()) as f32, down: *secs > 0 })
        .collect();
    let day_texts = per_day
        .iter()
        .zip(day_names.iter())
        .map(|((secs, count), name)| match (secs, count) {
            (0, _) => format!("{name}: no drops"),
            (s, 0) => format!("{name}: down {} (a drop that started the day before)", format_duration(*s)),
            (s, 1) => format!("{name}: 1 drop, down {}", format_duration(*s)),
            (s, n) => format!("{name}: {n} drops, down {} in total", format_duration(*s)),
        })
        .collect();
    let range = format!(
        "{} – {}",
        (today - chrono::Duration::days(30)).format("%d %b"),
        today.format("%d %b")
    );

    // Advice from the pattern of drops.
    let mut advice: Vec<String> = Vec::new();
    let manual = status.map(|s| s.remote.manual_port).unwrap_or(true);
    let has_port_info = status.map(|s| !s.remote.port_mapping.is_empty()).unwrap_or(false);
    let not_internet = in_week.iter().filter(|g| !g.internet_down() && !g.ip_changed()).count();
    if has_port_info && !manual && not_internet >= 3 {
        advice.push(format!(
            "Remote access dropped {not_internet} times this week with automatic router set-up (UPnP). A manual port forward usually stops this: \
             in Plex go to Settings → Remote Access, tick \u{201c}Manually specify public port\u{201d} and enter 32400. Then on your router add a \
             port forward for TCP port 32400 to this PC (on an Asus router: WAN → Virtual Server / Port Forwarding), and give this PC a fixed \
             address (LAN → DHCP Server → manual assignment)."
        ));
    }
    let ip_changes = in_month.iter().filter(|g| g.ip_changed()).count();
    if ip_changes >= 2 {
        advice.push(format!(
            "{ip_changes} drops in the last 31 days happened when your internet provider changed your public IP address. Nothing on this PC can \
             stop that; Plex recovers once it notices the new address, and the service's retry speeds that up."
        ));
    }
    let internet = in_month.iter().filter(|g| g.internet_down()).count();
    if internet >= 3 {
        advice.push(format!(
            "{internet} drops in the last 31 days were the internet connection itself going down, not Plex. Your router's log or your provider would know more."
        ));
    }

    RemoteSummary { stats, days, day_texts, range, advice: advice.join("\n\n") }
}

/// The drops as a CSV file, one line per drop (not merged).
pub fn drops_csv(history: &[RemoteOutage]) -> String {
    fn field(s: &str) -> String {
        if s.contains([',', '"', '\n']) {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_string()
        }
    }
    let mut out = String::from(
        "Start,End,Minutes down,Cause,How it ended,Internet down,Public IP before,Public IP after,Fixes tried\r\n",
    );
    let now = Utc::now();
    let mut sorted: Vec<&RemoteOutage> = history.iter().collect();
    sorted.sort_by_key(|o| o.start);
    for o in sorted {
        let fixes: Vec<String> = o.fixes.iter().map(|f| format!("{} {} ({})", hm(f.at), f.action, f.result)).collect();
        let row = [
            o.start.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string(),
            o.end.map(|e| e.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default(),
            format!("{:.1}", (o.end.unwrap_or(now) - o.start).num_seconds() as f64 / 60.0),
            o.cause.clone(),
            o.resolution.describe().to_string(),
            if o.internet_down { "yes".into() } else { "no".into() },
            o.public_ip_before.clone(),
            o.public_ip_after.clone(),
            fixes.join("; "),
        ];
        out.push_str(&row.iter().map(|f| field(f)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

/// Under Recent drops: say when most drops are the internet provider's or router's doing.
pub fn drops_note(groups: &[DropGroup]) -> String {
    let recent: Vec<&DropGroup> = groups.iter().rev().take(10).collect();
    let outside = recent.iter().filter(|g| g.ip_changed() || g.internet_down()).count();
    if recent.len() < 2 || outside == 0 || outside * 2 < recent.len() {
        return String::new();
    }
    format!(
        "{outside} of the last {} drops happened when your public IP changed or your internet connection was down: \
         that's your internet provider or router, not Plex.",
        recent.len()
    )
}

/// Optimise › Database health: tiles, the chart of the last 8 deep cleans, and a note.
pub struct HealthView {
    pub tiles: Vec<HealthTile>,
    pub bars: Vec<HealthBar>,
    pub line: String,
    pub note: String,
}

pub fn health_view(info: &OptimiseInfo) -> HealthView {
    // History is newest first; the chart reads left to right, oldest first.
    let mut cleans: Vec<&pms_common::OptimiseRun> =
        info.history.iter().filter(|r| r.deep_clean && r.ok && r.db_size_after.is_some()).take(8).collect();
    cleans.reverse();
    let date = |t: DateTime<Utc>| t.with_timezone(&Local).format("%d %b").to_string();

    let mut tiles = Vec::new();
    let (size_note, size_tone) = match cleans.first() {
        Some(first) if cleans.len() > 1 => {
            let then = first.db_size_after.unwrap_or(0);
            if info.db_size < then {
                (format!("−{} since {}", format_bytes(then - info.db_size), date(first.started)), 0)
            } else {
                (format!("+{} since {}", format_bytes(info.db_size - then), date(first.started)), 3)
            }
        }
        _ => ("Library database".to_string(), 3),
    };
    tiles.push(HealthTile {
        label: "Database now".into(),
        value: format_bytes(info.db_size).into(),
        note: size_note.into(),
        tone: size_tone,
    });

    let latest_deep = info.history.iter().find(|r| r.deep_clean);
    let (clean_value, clean_note, clean_tone) = match (cleans.last(), cleans.first()) {
        (Some(last), Some(first)) => {
            let now_secs = last.plex_stopped_secs.unwrap_or(0) as i64;
            let then_secs = first.plex_stopped_secs.unwrap_or(0) as i64;
            if cleans.len() > 1 && then_secs > 0 {
                (
                    format_duration(now_secs),
                    format!("was {} on {}", format_duration(then_secs), date(first.started)),
                    if now_secs <= then_secs { 0 } else { 3 },
                )
            } else {
                (format_duration(now_secs), format!("on {}", date(last.started)), 3)
            }
        }
        _ => (
            info.last_deep_clean.map(|t| date(t)).unwrap_or_else(|| "Never".into()),
            "Plex stopped while it runs".to_string(),
            3,
        ),
    };
    tiles.push(HealthTile {
        label: "Last deep clean".into(),
        value: clean_value.into(),
        note: clean_note.into(),
        tone: clean_tone,
    });

    let (check_value, check_note, check_tone) = match latest_deep.and_then(|r| r.integrity_ok) {
        Some(true) => {
            let in_a_row = info
                .history
                .iter()
                .filter(|r| r.deep_clean)
                .take_while(|r| r.integrity_ok == Some(true))
                .count();
            (
                "OK".to_string(),
                if in_a_row == 1 { "Passed at the last deep clean".to_string() } else { format!("{in_a_row} checks in a row") },
                0,
            )
        }
        Some(false) => ("Problem".to_string(), "Damage found: see Recent runs".to_string(), 1),
        None => ("–".to_string(), "Checked at every deep clean".to_string(), 3),
    };
    tiles.push(HealthTile {
        label: "Integrity check".into(),
        value: check_value.into(),
        note: check_note.into(),
        tone: check_tone,
    });

    let max_size = cleans.iter().filter_map(|r| r.db_size_after).max().unwrap_or(1).max(1) as f32 * 1.1;
    let max_secs = cleans.iter().filter_map(|r| r.plex_stopped_secs).max().unwrap_or(0).max(60) as f32 * 1.15;
    let n = cleans.len().max(1) as f32;
    let mut line = String::new();
    let bars: Vec<HealthBar> = cleans
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let size = r.db_size_after.unwrap_or(0) as f32 / max_size;
            let time = r.plex_stopped_secs.unwrap_or(0) as f32 / max_secs;
            let x = (i as f32 + 0.5) / n * 1000.0;
            let y = 100.0 - time * 100.0;
            line.push_str(&format!("{}{x:.1} {y:.1} ", if i == 0 { "M " } else { "L " }));
            HealthBar { size, time, label: date(r.started).into() }
        })
        .collect();
    let note = if bars.is_empty() {
        "The chart fills in from the next deep clean: each one records the database size and how long Plex was stopped."
            .to_string()
    } else {
        "Bars: database size after each deep clean. Line: how long Plex was stopped. A database that grows between \
         cleans is normal; one that takes longer to clean every time is worth a look."
            .to_string()
    };
    HealthView { tiles, bars, line: line.trim().to_string(), note }
}
