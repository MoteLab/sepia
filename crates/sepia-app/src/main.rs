#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod benchmark;
mod cli;
#[cfg(test)]
#[path = "../tests/support/epub.rs"]
mod epub;
mod epub_bench;
#[cfg(test)]
mod frame_bench;
mod frame_log;
mod panic_log;
mod paths;
mod presentation;
mod regions;
mod scheduler;
mod search;
mod session;
mod worker;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = cli::parse_cli_args();
    if cli.bench {
        #[cfg(all(windows, not(debug_assertions)))]
        {
            use std::os::windows::io::AsRawHandle;

            // Keep inherited pipes and files. AsRawHandle maps INVALID_HANDLE_VALUE to null.
            if std::io::stdout().as_raw_handle().is_null() {
                winsafe::AttachConsole(winsafe::PidParent::Parent).map_err(|error| {
                    format!("cannot attach parent console for --bench: {error}")
                })?;
            }
        }
        benchmark::run_benchmark(cli.bench_mode.as_deref(), cli.epub_path.as_deref());
    } else {
        panic_log::install();
        app::run(cli)?;
    }
    Ok(())
}
