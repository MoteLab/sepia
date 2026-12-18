use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct CliArgs {
    pub(crate) bench: bool,
    pub(crate) empty_window: bool,
    pub(crate) progress_file: Option<PathBuf>,
    pub(crate) epub_path: Option<PathBuf>,
}

pub(crate) fn parse_cli_args() -> CliArgs {
    let mut cli = CliArgs::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bench" => cli.bench = true,
            "--empty-window" => cli.empty_window = true,
            "--progress-file" => {
                if let Some(p) = args.next() {
                    cli.progress_file = Some(PathBuf::from(p));
                }
            }
            other if !other.starts_with('-') && cli.epub_path.is_none() => {
                cli.epub_path = Some(PathBuf::from(other));
            }
            _ => {}
        }
    }
    cli
}
