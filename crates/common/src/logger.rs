//! Daily log files, e.g. "PlexService20261109.log", in the same format as 1.x:
//! `[08:15:02 INF] Plex Media Server Started.`

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use log::{Level, LevelFilter, Log, Metadata, Record};

struct FileLogger {
    dir: PathBuf,
    prefix: String,
    keep_days: i64,
    state: Mutex<Option<(String, File)>>,
    echo: bool,
}

impl FileLogger {
    fn file_for_today(&self, guard: &mut Option<(String, File)>) -> Option<()> {
        let day = Local::now().format("%Y%m%d").to_string();
        if guard.as_ref().map(|(d, _)| d != &day).unwrap_or(true) {
            let _ = std::fs::create_dir_all(&self.dir);
            let path = self.dir.join(format!("{}{}.log", self.prefix, day));
            let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
            *guard = Some((day, file));
            self.prune();
        }
        Some(())
    }

    fn prune(&self) {
        let cutoff = Local::now() - chrono::Duration::days(self.keep_days);
        let cutoff = cutoff.format("%Y%m%d").to_string();
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(date) = name.strip_prefix(&self.prefix).and_then(|r| r.strip_suffix(".log")) {
                if date.len() == 8 && date.chars().all(|c| c.is_ascii_digit()) && date < cutoff.as_str() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Keep other crates' chatter out of the log.
        metadata.level() <= Level::Warn
            || metadata.target().starts_with("plex")
            || metadata.target().starts_with("pms")
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            Level::Error => "ERR",
            Level::Warn => "WRN",
            Level::Info => "INF",
            Level::Debug => "DBG",
            Level::Trace => "VRB",
        };
        let line = format!("[{} {}] {}\r\n", Local::now().format("%H:%M:%S"), level, record.args());
        if self.echo {
            print!("{line}");
        }
        let Ok(mut guard) = self.state.lock() else { return };
        if self.file_for_today(&mut guard).is_some() {
            if let Some((_, file)) = guard.as_mut() {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some((_, f)) = guard.as_mut() {
                let _ = f.flush();
            }
        }
    }
}

/// Start logging to `<dir>\<prefix>yyyyMMdd.log`. `echo` also prints (for --console).
pub fn init(dir: &Path, prefix: &str, keep_days: i64, echo: bool) {
    let logger = FileLogger {
        dir: dir.to_path_buf(),
        prefix: prefix.to_string(),
        keep_days,
        state: Mutex::new(None),
        echo,
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
}

/// The newest log file with this prefix.
pub fn latest_log(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with(prefix) && n.ends_with(".log")
                })
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    files.pop()
}

/// The last `lines` lines of the newest log (and the one before, if today's is short).
pub fn tail(dir: &Path, prefix: &str, lines: usize) -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| {
                            let n = n.to_string_lossy();
                            n.starts_with(prefix) && n.ends_with(".log")
                        })
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut collected: Vec<String> = Vec::new();
    while let Some(path) = files.pop() {
        let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let mut these: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        if !collected.is_empty() {
            these.push(String::new());
        }
        let header = format!("── {} ──", path.file_name().unwrap_or_default().to_string_lossy());
        these.insert(0, header);
        these.extend(collected);
        collected = these;
        if collected.len() >= lines {
            break;
        }
    }
    let skip = collected.len().saturating_sub(lines);
    collected[skip..].join("\r\n")
}
