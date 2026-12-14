use std::process;

use colored::Colorize;

fn main() {
    if let Err(err) = autovideo::cli::run_cli() {
        eprintln!("{} {err:#}", "Errore:".red().bold());
        process::exit(1);
    }
}
