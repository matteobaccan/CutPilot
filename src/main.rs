// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::process;

use colored::Colorize;

fn main() {
    if let Err(err) = cutpilot::cli::run_cli() {
        eprintln!("{} {err:#}", "Errore:".red().bold());
        process::exit(1);
    }
}
