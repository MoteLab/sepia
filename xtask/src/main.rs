mod check_deps;
mod samples;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    std::env::set_current_dir(root)?;
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some("check-deps"), None) => check_deps::check(),
        (Some(command @ ("samples" | "bench")), None) => {
            let paths = samples::generate(Path::new("target/samples"))?;
            if command == "samples" {
                for path in paths {
                    println!("{}", path.display());
                }
            } else {
                benchmark(&paths)?;
            }
            Ok(())
        }
        _ => Err("usage: cargo xtask <check-deps|samples|bench>".into()),
    }
}

// Run a fresh process for each book so peak RSS is scoped to that sample.
fn benchmark(paths: &[PathBuf]) -> Result<(), Box<dyn Error>> {
    let rustc = Command::new("rustc").arg("-V").output()?;
    if !rustc.status.success() {
        return Err(format!("rustc -V failed ({})", rustc.status).into());
    }
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines().find_map(|line| {
                let (field, value) = line.split_once(':')?;
                (field.trim() == "model name").then(|| value.trim().to_owned())
            })
        })
        .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok())
        .unwrap_or_else(|| "unknown".to_string());
    let mut report = format!(
        "{}-{} | {} | {} threads | {} | release, default features\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cpu,
        std::thread::available_parallelism()?,
        String::from_utf8(rustc.stdout)?.trim(),
    );
    print!("{report}");
    for path in paths {
        let output = Command::new("cargo")
            .args([
                "run",
                "--locked",
                "--release",
                "--quiet",
                "-p",
                "sepia-app",
                "--example",
                "epub_bench",
                "--",
            ])
            .arg(path)
            .stderr(Stdio::inherit())
            .output()?;
        if !output.status.success() {
            return Err(format!("benchmark failed for {}", path.display()).into());
        }
        let result = String::from_utf8(output.stdout)?;
        print!("{result}");
        report.push_str(&result);
    }
    std::fs::write("target/epub-bench.txt", report)?;
    Ok(())
}
