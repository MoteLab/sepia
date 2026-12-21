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
        (Some(command @ ("samples" | "bench" | "perf")), None) => {
            let paths = samples::generate(Path::new("target/samples"))?;
            if command == "samples" {
                for path in paths {
                    println!("{}", path.display());
                }
            } else if command == "bench" {
                benchmark(&paths)?;
            } else {
                perf_suite()?;
            }
            Ok(())
        }
        _ => Err("usage: cargo xtask <check-deps|samples|bench|perf>".into()),
    }
}

fn percentile(sorted: &[u64], p: usize) -> u64 {
    sorted[(sorted.len() * p).div_ceil(100).saturating_sub(1)]
}

fn extract_metric(line: &str, key: &str) -> Option<u64> {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|tok| tok.strip_prefix(&prefix)?.parse().ok())
}

fn dir_size(path: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            total += dir_size(&entry.path())?;
        } else {
            total += meta.len();
        }
    }
    Ok(total)
}

fn perf_suite() -> Result<(), Box<dyn Error>> {
    let status = Command::new("cargo")
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "sepia-app",
            "--bin",
            "sepia",
        ])
        .status()?;
    if !status.success() {
        return Err("failed to build release sepia binary".into());
    }
    let bin_name = if cfg!(windows) { "sepia.exe" } else { "sepia" };
    let exe = Path::new("target/release").join(bin_name);
    let mixed = Path::new("target/samples/mixed.epub");

    let mut shelf_wall = Vec::new();
    let mut shelf_rss = Vec::new();
    for i in 0..33 {
        let t0 = std::time::Instant::now();
        let out = Command::new(&exe)
            .args(["--bench-mode", "shelf"])
            .output()?;
        let wall_us = t0.elapsed().as_micros() as u64;
        if !out.status.success() {
            return Err(format!(
                "bench shelf failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        let stdout = String::from_utf8(out.stdout)?;
        if i >= 3 {
            shelf_wall.push(wall_us);
            if let Some(rss) = extract_metric(&stdout, "rss_kib") {
                shelf_rss.push(rss);
            }
        }
    }
    shelf_wall.sort_unstable();
    shelf_rss.sort_unstable();
    println!(
        "cold_start_shelf_ms n={} p50={:.2} p95={:.2} (target <= 300 ms) | shelf_rss_mib p50={:.1} p95={:.1} (target <= 60 MiB)",
        shelf_wall.len(),
        percentile(&shelf_wall, 50) as f64 / 1000.0,
        percentile(&shelf_wall, 95) as f64 / 1000.0,
        percentile(&shelf_rss, 50) as f64 / 1024.0,
        percentile(&shelf_rss, 95) as f64 / 1024.0,
    );

    let mut open_wall = Vec::new();
    for i in 0..33 {
        let t0 = std::time::Instant::now();
        let out = Command::new(&exe)
            .args(["--bench-mode", "open"])
            .arg(mixed)
            .output()?;
        let wall_us = t0.elapsed().as_micros() as u64;
        if !out.status.success() {
            return Err(format!(
                "bench open failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        if i >= 3 {
            open_wall.push(wall_us);
        }
    }
    open_wall.sort_unstable();
    println!(
        "open_first_screen_ms n={} p50={:.2} p95={:.2} (target <= 500 ms)",
        open_wall.len(),
        percentile(&open_wall, 50) as f64 / 1000.0,
        percentile(&open_wall, 95) as f64 / 1000.0,
    );

    for mode in ["rss-1080p", "rss-4k", "idle"] {
        let out = Command::new(&exe)
            .args(["--bench-mode", mode])
            .arg(mixed)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "bench {mode} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        print!("{}", String::from_utf8(out.stdout)?);
    }

    let bin_bytes = std::fs::metadata(&exe)?.len();
    let fonts_bytes = dir_size(Path::new("assets/fonts"))?;
    println!(
        "binary_mb={:.2} (target <= 25 MB) | fonts_mb={:.2} | raw_bundle_mb={:.2}",
        bin_bytes as f64 / (1000.0 * 1000.0),
        fonts_bytes as f64 / (1000.0 * 1000.0),
        (bin_bytes + fonts_bytes) as f64 / (1000.0 * 1000.0),
    );
    Ok(())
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
