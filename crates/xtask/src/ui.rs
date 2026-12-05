// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    env,
    io::{self, IsTerminal},
};

/// Respect `NO_COLOR` and TTY detection per `docs/assertions/accessibility.md`.
pub fn use_color() -> bool {
    io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none()
}

pub fn print_info(msg: &str) {
    if use_color() {
        println!("\x1b[36m{msg}\x1b[0m");
    } else {
        println!("{msg}");
    }
}

pub fn print_ok(msg: &str) {
    if use_color() {
        println!("\x1b[1;32m{msg}\x1b[0m");
    } else {
        println!("{msg}");
    }
}

pub fn print_warn(msg: &str) {
    if use_color() {
        println!("\x1b[33m{msg}\x1b[0m");
    } else {
        println!("{msg}");
    }
}

pub fn print_err(msg: &str) {
    if io::stderr().is_terminal() && env::var_os("NO_COLOR").is_none() {
        eprintln!("\x1b[1;31m{msg}\x1b[0m");
    } else {
        eprintln!("{msg}");
    }
}

pub fn print_dim(msg: &str) {
    if use_color() {
        println!("\x1b[2m{msg}\x1b[0m");
    } else {
        println!("{msg}");
    }
}

/// Render a Unicode box-drawn table (width-aligned without ANSI escape corruption).
pub fn print_table(title: &str, headers: &[&str], rows: &[Vec<String>]) {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().enumerate().take(cols) {
            let len = cell.chars().count();
            if len > widths[idx] {
                widths[idx] = len;
            }
        }
    }

    let border = |left: &str, mid: &str, right: &str| -> String {
        let segs: Vec<String> = widths.iter().map(|w| "─".repeat(*w + 2)).collect();
        format!("{left}{}{right}", segs.join(mid))
    };

    println!("\n{title}");
    println!("{}", border("┌", "┬", "┐"));
    print!("│");
    for (idx, header) in headers.iter().enumerate() {
        print!(" {:<width$} │", header, width = widths[idx]);
    }
    println!();
    println!("{}", border("├", "┼", "┤"));
    for row in rows {
        print!("│");
        for (idx, width) in widths.iter().enumerate() {
            let cell = row.get(idx).map(String::as_str).unwrap_or("");
            print!(" {:<width$} │", cell, width = *width);
        }
        println!();
    }
    println!("{}", border("└", "┴", "┘"));
}
