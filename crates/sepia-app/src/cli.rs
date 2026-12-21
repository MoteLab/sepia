use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct CliArgs {
    pub(crate) bench: bool,
    pub(crate) bench_mode: Option<String>,
    pub(crate) empty_window: bool,
    pub(crate) progress_file: Option<PathBuf>,
    pub(crate) epub_path: Option<PathBuf>,
}

pub(crate) fn parse_cli_args() -> CliArgs {
    parse_cli_args_from(std::env::args_os().skip(1))
}

fn parse_cli_args_from(args: impl IntoIterator<Item = OsString>) -> CliArgs {
    let mut cli = CliArgs::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--bench") => cli.bench = true,
            Some("--bench-mode") => {
                cli.bench = true;
                if let Some(mode) = iter.next() {
                    cli.bench_mode = Some(mode.to_string_lossy().into_owned());
                }
            }
            Some("--empty-window") => cli.empty_window = true,
            Some("--progress-file") => {
                if let Some(p) = iter.next() {
                    cli.progress_file = Some(PathBuf::from(p));
                }
            }
            Some(flag) if flag.starts_with('-') => {}
            _ if cli.epub_path.is_none() => {
                cli.epub_path = Some(PathBuf::from(arg));
            }
            _ => {}
        }
    }
    cli
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chinese_paths_and_flags() {
        let cli = parse_cli_args_from([
            OsString::from("--progress-file"),
            OsString::from("测试目录/阅读进度.json"),
            OsString::from("中文书架/红楼梦·第一卷.epub"),
        ]);
        assert_eq!(
            cli.progress_file,
            Some(PathBuf::from("测试目录/阅读进度.json"))
        );
        assert_eq!(
            cli.epub_path,
            Some(PathBuf::from("中文书架/红楼梦·第一卷.epub"))
        );
    }
}
