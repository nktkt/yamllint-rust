use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;

use yamllint::{find_project_config_filepath, run_lint, Config, Format, Level, Problem};

const APP_NAME: &str = "yamllint";
const APP_VERSION: &str = "1.38.0";

#[derive(Debug)]
struct Args {
    files: Vec<String>,
    stdin: bool,
    config_file: Option<String>,
    config_data: Option<String>,
    list_files: bool,
    format: Format,
    strict: bool,
    no_warnings: bool,
}

fn usage() {
    eprintln!(
        "usage: yamllint [-h] [-] [-c CONFIG_FILE | -d CONFIG_DATA] [--list-files] \
         [-f {{parsable,standard,colored,github,auto}}] [-s] [--no-warnings] [-v] [FILE_OR_DIR ...]"
    );
}

fn parse_args() -> Result<Args, i32> {
    let mut args = Args {
        files: Vec::new(),
        stdin: false,
        config_file: None,
        config_data: None,
        list_files: false,
        format: Format::Auto,
        strict: false,
        no_warnings: false,
    };

    let mut iter = env::args().skip(1).peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                usage();
                return Err(0);
            }
            "-" => args.stdin = true,
            "-c" | "--config-file" => {
                let Some(value) = iter.next() else {
                    eprintln!("{APP_NAME}: {arg} requires a value");
                    return Err(2);
                };
                if args.config_data.is_some() {
                    eprintln!(
                        "{APP_NAME}: -c/--config-file and -d/--config-data are mutually exclusive"
                    );
                    return Err(2);
                }
                args.config_file = Some(value);
            }
            "-d" | "--config-data" => {
                let Some(mut value) = iter.next() else {
                    eprintln!("{APP_NAME}: {arg} requires a value");
                    return Err(2);
                };
                if args.config_file.is_some() {
                    eprintln!(
                        "{APP_NAME}: -c/--config-file and -d/--config-data are mutually exclusive"
                    );
                    return Err(2);
                }
                if !value.is_empty() && !value.contains(':') {
                    value = format!("extends: {value}");
                }
                args.config_data = Some(value);
            }
            "--list-files" => args.list_files = true,
            "-f" | "--format" => {
                let Some(value) = iter.next() else {
                    eprintln!("{APP_NAME}: {arg} requires a value");
                    return Err(2);
                };
                args.format = match value.as_str() {
                    "parsable" => Format::Parsable,
                    "standard" => Format::Standard,
                    "colored" => Format::Colored,
                    "github" => Format::Github,
                    "auto" => Format::Auto,
                    _ => {
                        eprintln!("{APP_NAME}: invalid format: {value}");
                        return Err(2);
                    }
                };
            }
            "-s" | "--strict" => args.strict = true,
            "--no-warnings" => args.no_warnings = true,
            "-v" | "--version" => {
                println!("{APP_NAME} {APP_VERSION}");
                return Err(0);
            }
            _ if arg.starts_with("-f") && arg.len() > 2 => {
                args.format = match &arg[2..] {
                    "parsable" => Format::Parsable,
                    "standard" => Format::Standard,
                    "colored" => Format::Colored,
                    "github" => Format::Github,
                    "auto" => Format::Auto,
                    value => {
                        eprintln!("{APP_NAME}: invalid format: {value}");
                        return Err(2);
                    }
                };
            }
            _ if arg.starts_with('-') => {
                eprintln!("{APP_NAME}: unknown option: {arg}");
                return Err(2);
            }
            _ => args.files.push(arg),
        }
    }

    if args.files.is_empty() && !args.stdin {
        usage();
        return Err(2);
    }

    Ok(args)
}

fn load_config(args: &Args) -> Result<Config, String> {
    if let Some(data) = &args.config_data {
        return Config::from_source(data, None);
    }
    if let Some(file) = &args.config_file {
        return Config::from_file(Path::new(file));
    }
    if let Some(path) = find_project_config_filepath(Path::new(".")) {
        return Config::from_file(&path);
    }

    let user_global = if let Ok(path) = env::var("YAMLLINT_CONFIG_FILE") {
        PathBuf::from(path)
    } else if let Ok(path) = env::var("XDG_CONFIG_HOME") {
        Path::new(&path).join("yamllint").join("config")
    } else if let Ok(home) = env::var("HOME") {
        Path::new(&home)
            .join(".config")
            .join("yamllint")
            .join("config")
    } else {
        PathBuf::new()
    };

    if !user_global.as_os_str().is_empty() && user_global.is_file() {
        Config::from_file(&user_global)
    } else {
        Config::default_config()
    }
}

fn find_files_recursively(items: &[String], conf: &Config) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for item in items {
        let path = Path::new(item);
        if path.is_dir() {
            for entry in walkdir::WalkDir::new(path)
                .into_iter()
                .filter_map(Result::ok)
            {
                if entry.file_type().is_file() {
                    let filepath = entry.path();
                    if conf.is_yaml_file(filepath) && !conf.is_file_ignored(filepath) {
                        files.push(filepath.to_path_buf());
                    }
                }
            }
        } else {
            files.push(path.to_path_buf());
        }
    }
    files
}

fn show_problems(problems: &[Problem], file: &str, format: Format, no_warnings: bool) -> u8 {
    let mut max_level = 0;
    let mut first = true;
    let format = format.resolve();

    for problem in problems {
        max_level = max_level.max(problem.level.score());
        if no_warnings && problem.level != Level::Error {
            continue;
        }

        match format {
            Format::Parsable => println!("{}", problem.format_parsable(file)),
            Format::Github => {
                if first {
                    println!("::group::{file}");
                    first = false;
                }
                println!("{}", problem.format_github(file));
            }
            Format::Colored => {
                if first {
                    println!("\x1b[4m{file}\x1b[0m");
                    first = false;
                }
                println!("{}", problem.format_standard_color());
            }
            Format::Standard | Format::Auto => {
                if first {
                    println!("{file}");
                    first = false;
                }
                println!("{}", problem.format_standard());
            }
        }
    }

    if !first && format == Format::Github {
        println!("::endgroup::");
    }
    if !first && format != Format::Parsable {
        println!();
    }

    max_level
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(code) => process::exit(code),
    };

    let conf = match load_config(&args) {
        Ok(conf) => conf,
        Err(err) => {
            eprintln!("{err}");
            process::exit(255);
        }
    };

    if args.list_files {
        for file in find_files_recursively(&args.files, &conf) {
            if !conf.is_file_ignored(&file) {
                println!("{}", file.display());
            }
        }
        process::exit(0);
    }

    let mut max_level = 0;
    for file in find_files_recursively(&args.files, &conf) {
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("{err}");
                process::exit(255);
            }
        };
        let display_path = file.to_string_lossy().trim_start_matches("./").to_string();
        let problems = run_lint(&bytes, &conf, Some(&display_path));
        max_level = max_level.max(show_problems(
            &problems,
            &file.to_string_lossy(),
            args.format,
            args.no_warnings,
        ));
    }

    if args.stdin {
        let mut bytes = Vec::new();
        if let Err(err) = io::stdin().read_to_end(&mut bytes) {
            eprintln!("{err}");
            process::exit(255);
        }
        let problems = run_lint(&bytes, &conf, Some(""));
        max_level = max_level.max(show_problems(
            &problems,
            "stdin",
            args.format,
            args.no_warnings,
        ));
    }

    let code = match max_level {
        2 => 1,
        1 if args.strict => 2,
        _ => 0,
    };
    process::exit(code);
}
