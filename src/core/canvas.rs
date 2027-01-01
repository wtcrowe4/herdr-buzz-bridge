//! Live board on the channel canvas: this host's section, spliced into a
//! canvas that other hosts and humans share, plus when to rewrite it.
//!
//! The canvas is one markdown document per channel. Each daemon owns only the
//! block between its own begin/end markers and leaves the rest untouched.

use std::time::{Duration, Instant};

use std::collections::HashMap;

use super::board::render_board_with;
use super::model::PaneSnapshot;

/// Marker-safe form of a machine label: `[A-Za-z0-9._-]`, anything else `_`.
fn marker_id(machine: &str) -> String {
    machine
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn begin_marker(machine: &str) -> String {
    format!("<!-- herdr-buzz:begin {} -->", marker_id(machine))
}

pub fn end_marker(machine: &str) -> String {
    format!("<!-- herdr-buzz:end {} -->", marker_id(machine))
}

/// `body` wrapped in this machine's markers. Blank lines keep the markers out
/// of the table so every markdown renderer ends the table before them.
pub fn section(machine: &str, body: &str) -> String {
    format!(
        "{}\n\n{}\n\n{}",
        begin_marker(machine),
        body.trim(),
        end_marker(machine)
    )
}

/// Byte range of the first line equal to `marker` at or after `from`.
fn find_line(text: &str, marker: &str, from: usize) -> Option<(usize, usize)> {
    let mut pos = from;
    for line in text[from..].split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        if line.trim() == marker {
            return Some((start, pos));
        }
    }
    None
}

/// Section id of the cheat sheet (kept at the top of the canvas).
pub const CHEATSHEET_ID: &str = "cheat-sheet";

/// Where a missing section goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Top,
    Bottom,
}

/// Replace this machine's section in `canvas` with `body`, or append it.
/// Everything outside the section is kept byte-for-byte.
#[cfg(test)]
pub fn splice(canvas: &str, machine: &str, body: &str) -> String {
    splice_at(canvas, machine, body, Place::Bottom)
}

/// Like [`splice`]; a missing section is inserted at `place`. An existing one
/// is replaced where it is (someone may have moved it on purpose).
pub fn splice_at(canvas: &str, machine: &str, body: &str, place: Place) -> String {
    let new = section(machine, body);
    let begin = begin_marker(machine);
    let end = end_marker(machine);
    if let Some((b_start, b_end)) = find_line(canvas, &begin, 0) {
        if let Some((_, e_end)) = find_line(canvas, &end, b_end) {
            // Keep the end marker's own line break, if it had one.
            let tail = &canvas[e_end..];
            let nl = if canvas[..e_end].ends_with('\n') {
                "\n"
            } else {
                ""
            };
            return format!("{}{new}{nl}{tail}", &canvas[..b_start]);
        }
        // A begin marker without its end (someone edited it by hand): drop the
        // stray marker line, keep their text, and append a fresh section.
        let rest = format!("{}{}", &canvas[..b_start], &canvas[b_end..]);
        return insert(&rest, &new, place);
    }
    insert(canvas, &new, place)
}

fn insert(canvas: &str, section: &str, place: Place) -> String {
    match place {
        Place::Bottom => append(canvas, section),
        Place::Top => {
            let rest = canvas.trim_start();
            if rest.is_empty() {
                format!("{section}\n")
            } else {
                format!("{section}\n\n{rest}")
            }
        }
    }
}

fn append(canvas: &str, section: &str) -> String {
    let head = canvas.trim_end();
    if head.is_empty() {
        format!("{section}\n")
    } else {
        format!("{head}\n\n{section}\n")
    }
}

/// `YYYY-MM-DD HH:MM UTC` for Unix seconds (no timezone database needed).
pub fn utc_stamp(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// Days since 1970-01-01 -> (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The block body for a running daemon: the board table plus a freshness line.
pub fn live_body(board: &str, unix_now: u64) -> String {
    format!("{}\n\n_updated {}_", board.trim_end(), utc_stamp(unix_now))
}

/// The block body after a clean shutdown, so a stale table is never read as live.
pub fn offline_body(machine: &str, unix_now: u64) -> String {
    format!(
        "### Agents on {}\n\n_herdr-buzz stopped at {}; board not updating._",
        machine.trim(),
        utc_stamp(unix_now)
    )
}

/// The current board table for `machine`. Same rendering as `herdr-buzz board`,
/// plus hook details (pane id -> text) when enabled.
pub fn board_table(
    machine: &str,
    panes: &[PaneSnapshot],
    details: &HashMap<String, String>,
) -> String {
    render_board_with(machine, panes, details)
}

/// Decides when the canvas section is worth a new revision: when the table
/// changed (at most once per `min_interval`), or every `refresh` regardless so
/// the "updated" stamp stays truthful.
#[derive(Debug)]
pub struct BoardSchedule {
    min_interval: Duration,
    refresh: Duration,
    last: Option<(String, Instant)>,
}

impl BoardSchedule {
    pub fn new(min_interval: Duration, refresh: Duration) -> Self {
        Self {
            min_interval,
            refresh,
            last: None,
        }
    }

    /// Should `table` be written now? Records it as written if so.
    pub fn take(&mut self, table: &str, now: Instant) -> bool {
        let due = match &self.last {
            None => true,
            Some((prev, at)) => {
                let since = now.saturating_duration_since(*at);
                (prev != table && since >= self.min_interval) || since >= self.refresh
            }
        };
        if due {
            self.last = Some((table.to_string(), now));
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_sanitize_machine() {
        assert_eq!(
            begin_marker("my box -->"),
            "<!-- herdr-buzz:begin my_box_--_ -->"
        );
        assert_eq!(end_marker("desk.1"), "<!-- herdr-buzz:end desk.1 -->");
    }

    #[test]
    fn splice_into_empty_canvas() {
        assert_eq!(
            splice("", "box", "TABLE"),
            "<!-- herdr-buzz:begin box -->\n\nTABLE\n\n<!-- herdr-buzz:end box -->\n"
        );
    }

    #[test]
    fn splice_appends_after_human_content() {
        let out = splice("# Team notes\n\nhello\n\n\n", "box", "T");
        assert_eq!(
            out,
            "# Team notes\n\nhello\n\n<!-- herdr-buzz:begin box -->\n\nT\n\n<!-- herdr-buzz:end box -->\n"
        );
    }

    #[test]
    fn splice_replaces_only_own_section() {
        let canvas = format!(
            "# Notes\n\n{}\n\nmiddle text\n\n{}\nfooter",
            section("laptop", "LAPTOP v1"),
            section("box", "BOX v1"),
        );
        let out = splice(&canvas, "box", "BOX v2");
        assert_eq!(
            out,
            format!(
                "# Notes\n\n{}\n\nmiddle text\n\n{}\nfooter",
                section("laptop", "LAPTOP v1"),
                section("box", "BOX v2"),
            )
        );
        // Laptop's block untouched; splicing it changes only its block.
        let out2 = splice(&out, "laptop", "LAPTOP v2");
        assert!(out2.contains("LAPTOP v2") && out2.contains("BOX v2"));
        assert!(!out2.contains("LAPTOP v1"));
        assert!(out2.starts_with("# Notes\n\n") && out2.ends_with("footer"));
    }

    #[test]
    fn splice_is_idempotent() {
        let once = splice("intro\n", "box", "T");
        assert_eq!(splice(&once, "box", "T"), once);
    }

    #[test]
    fn splice_recovers_from_missing_end_marker() {
        let canvas = "intro\n<!-- herdr-buzz:begin box -->\nleftover\n";
        let out = splice(canvas, "box", "T");
        assert_eq!(out.matches("herdr-buzz:begin box").count(), 1);
        assert!(out.starts_with("intro\nleftover"));
        assert!(out.ends_with("<!-- herdr-buzz:end box -->\n"));
    }

    #[test]
    fn other_machine_markers_do_not_match() {
        let canvas = section("box2", "X");
        let out = splice(&canvas, "box", "Y");
        assert!(out.contains("X") && out.contains("Y"));
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_stamp(951_782_400), "2000-02-29 00:00 UTC");
        // 2026-12-18 17:04:59 UTC
        assert_eq!(utc_stamp(1_797_613_499), "2026-12-18 17:04 UTC");
    }

    #[test]
    fn bodies() {
        assert_eq!(
            live_body("### T\n\n| a |\n", 0),
            "### T\n\n| a |\n\n_updated 1970-01-01 00:00 UTC_"
        );
        assert!(offline_body("box", 0).contains("stopped at 1970-01-01 00:00 UTC"));
    }

    #[test]
    fn schedule_writes_on_change_with_floor_and_refresh() {
        let s = Duration::from_secs;
        let mut sch = BoardSchedule::new(s(15), s(600));
        let t0 = Instant::now();
        assert!(sch.take("A", t0), "first board is always written");
        assert!(!sch.take("A", t0 + s(5)), "unchanged");
        assert!(
            !sch.take("B", t0 + s(10)),
            "changed but inside min interval"
        );
        assert!(sch.take("B", t0 + s(15)), "changed, interval passed");
        assert!(!sch.take("B", t0 + s(300)), "unchanged, before refresh");
        assert!(sch.take("B", t0 + s(615)), "refresh");
    }

    #[test]
    fn cheat_sheet_goes_on_top_and_stays_put() {
        let board = splice("# Notes\n", "rig", "TABLE");
        let with = splice_at(&board, CHEATSHEET_ID, "SHEET", Place::Top);
        assert!(with.starts_with("<!-- herdr-buzz:begin cheat-sheet -->\n\nSHEET\n\n<!-- herdr-buzz:end cheat-sheet -->\n\n# Notes"), "{with}");
        // Board updates leave the sheet alone; sheet updates leave the board alone.
        let b2 = splice(&with, "rig", "TABLE2");
        assert!(b2.contains("SHEET") && b2.contains("TABLE2") && !b2.contains("TABLE\n"));
        let s2 = splice_at(&b2, CHEATSHEET_ID, "SHEET2", Place::Top);
        assert_eq!(s2, b2.replace("SHEET", "SHEET2"));
        assert_eq!(
            splice_at("", CHEATSHEET_ID, "S", Place::Top),
            section(CHEATSHEET_ID, "S") + "\n"
        );
    }
}
