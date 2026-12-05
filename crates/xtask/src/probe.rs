// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    io::{BufRead, BufReader, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{error::XtaskError, runtime::VERIFY_ENDPOINTS};

/// Result of a single HTTP endpoint probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeResult {
    pub path: String,
    pub status: u16,
    pub ok: bool,
    pub detail: String,
}

/// Perform a bounded loopback HTTP/1.1 GET against `127.0.0.1:<port><path>`.
pub fn http_get_localhost(port: u16, path: &str, timeout: Duration) -> (u16, String) {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(err) => return (0, err.to_string()),
    };

    if let Err(err) = stream.set_read_timeout(Some(timeout)) {
        return (0, err.to_string());
    }
    if let Err(err) = stream.set_write_timeout(Some(timeout)) {
        return (0, err.to_string());
    }

    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if let Err(err) = stream.write_all(request.as_bytes()) {
        return (0, err.to_string());
    }

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    match reader.read_line(&mut status_line) {
        Ok(0) => (0, "empty HTTP response".to_owned()),
        Ok(_) => parse_http_status_line(&status_line),
        Err(err) => (0, err.to_string()),
    }
}

fn parse_http_status_line(line: &str) -> (u16, String) {
    let trimmed = line.trim();
    let mut parts = trimmed.splitn(3, ' ');
    let _version = parts.next();
    let Some(code_str) = parts.next() else {
        return (0, format!("malformed status line: {trimmed}"));
    };
    let reason = parts.next().unwrap_or_default().trim().to_owned();
    match code_str.parse::<u16>() {
        Ok(code) => {
            let detail = if code == 200 { String::new() } else { reason };
            (code, detail)
        }
        Err(_) => (0, format!("invalid HTTP status code '{code_str}'")),
    }
}

/// Poll `/healthz` and `/readyz` until both return HTTP 200, then verify all endpoints.
pub fn wait_for_ready_with<F, T, I>(
    base_url: &str,
    timeout: Duration,
    poll_interval: Duration,
    mut getter: F,
    mut on_tick: T,
    is_interrupted: I,
) -> Result<Vec<ProbeResult>, XtaskError>
where
    F: FnMut(&str) -> (u16, String),
    T: FnMut(u64, u64),
    I: Fn() -> bool,
{
    let start = Instant::now();
    let deadline = start + timeout;
    let timeout_secs = timeout.as_secs();

    loop {
        if is_interrupted() {
            return Err(XtaskError::Interrupted);
        }

        let (health_code, _health_err) = getter("/healthz");
        let (ready_code, ready_err) = getter("/readyz");
        if health_code == 200 && ready_code == 200 {
            break;
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(XtaskError::ProbeTimeout {
                base_url: base_url.to_owned(),
                timeout_secs,
                last_status: ready_code,
                last_detail: ready_err,
            });
        }

        on_tick(now.duration_since(start).as_secs(), timeout_secs);
        let remaining = deadline.saturating_duration_since(now);
        let sleep_for = poll_interval.min(remaining);
        if !sleep_for.is_zero() {
            thread::sleep(sleep_for);
        }
    }

    let mut results = Vec::with_capacity(VERIFY_ENDPOINTS.len());
    for path in VERIFY_ENDPOINTS {
        let (code, detail) = getter(path);
        results.push(ProbeResult {
            path: (*path).to_owned(),
            status: code,
            ok: code == 200,
            detail,
        });
    }
    Ok(results)
}
