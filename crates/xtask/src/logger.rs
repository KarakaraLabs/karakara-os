// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

pub const DEFAULT_LOG_NAME: &str = "containers.jsonl";

/// Append a structured JSON Lines (JSONL) event to `<logs_dir>/<log_name>`.
///
/// Logging errors are intentionally non-fatal so telemetry I/O never crashes core tooling.
pub fn log_event(event_type: &str, action: &str, details: Value, log_name: &str, logs_dir: &Path) {
    if fs::create_dir_all(logs_dir).is_err() {
        return;
    }

    let entry = json!({
        "timestamp": iso8601_utc_now(),
        "event_type": event_type,
        "action": action,
        "details": details,
    });

    let Ok(line) = serde_json::to_string(&entry) else {
        return;
    };

    let log_file = logs_dir.join(log_name);
    if let Ok(mut handle) = OpenOptions::new().create(true).append(true).open(log_file)
        && writeln!(handle, "{line}").is_err()
    {
        // Logging I/O errors are intentionally non-fatal.
    }
}

/// Format current wall-clock time as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SS.ffffffZ`).
pub fn iso8601_utc_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = duration.as_secs();
    let micros = duration.subsec_micros();

    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

/// Convert days since 1970-01-01 into proleptic Gregorian `(year, month, day)`
/// (Howard Hinnant's algorithm).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
