#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod benchmark;
mod cli;
#[cfg(test)]
#[path = "../../../fixtures/epub.rs"]
mod epub;
mod epub_bench;
#[cfg(test)]
mod frame_bench;
mod frame_log;
mod panic_log;
mod presentation;
mod regions;
mod scheduler;
mod search;
mod session;
mod worker;

fn main() -> Result<(), cpui::Error> {
    let cli = cli::parse_cli_args();
    if cli.bench {
        benchmark::run_benchmark(cli.epub_path.as_deref());
        return Ok(());
    }
    panic_log::install();
    app::run(cli)
}
