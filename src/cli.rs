//! The `snaglist` command.

use crate::ast::Suite;
use crate::exec;
use crate::inputs;
use crate::report::{self, FileReport, Report, SealState, count};
use crate::runner::{self, CheckResult, Options, Pool};
use crate::seal::{self, Seal};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Every check passed.
pub const EXIT_PASSED: i32 = 0;
/// At least one check failed.
pub const EXIT_FAILED: i32 = 1;
/// A mistake in a check file or on the command line. Nothing was judged.
pub const EXIT_MISTAKE: i32 = 2;
/// The checks do not match their seal. Nothing was run.
pub const EXIT_SEAL: i32 = 3;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The most programs `--jobs` may ask for. Ctrl-C can only reach as many
/// running programs as [`exec`] keeps track of, and this stays well below.
const MOST_JOBS: usize = 32;
/// The most programs run at once when `--jobs` is not given.
const USUAL_MOST_JOBS: usize = 8;

const USAGE: &str = "\
Snaglist checks a finished program from the outside.

  snaglist run [PATHS] [OPTIONS]    run the checks in these .snag files or folders
  snaglist seal [PATHS] [OPTIONS]   record the checks as they are, so a later change shows
  snaglist validate [PATHS]         look for mistakes in the checks without running anything

With no PATHS, the \"checks\" folder of the project is used.

Options:
  --root FOLDER        the project to test (default: the current folder)
  --lock FILE          where the seal is kept (default: snaglist.lock in the project)
  --seed NUMBER        run: reuse the inputs of an earlier run
  --json FILE          run: also write the results as JSON
  --only TEXT          run: only the checks with TEXT in their name; may be repeated
  --jobs NUMBER        run: how many programs to run at once (default: one per
                       processor, 8 at most; 1 runs everything in turn)
  --contain            run: stop the programs from writing outside their own
                       folders (Linux only)
  --require-seal       run: refuse to run checks that are not sealed
  --expect-seal PRINT  run: refuse to run unless the seal has this fingerprint

Exit codes: 0 every check passed, 1 a check failed, 2 a mistake in a check file
or on the command line, 3 the checks do not match their seal.
";

/// Runs the command and returns its exit code.
pub fn main(args: &[String], out: &mut dyn Write, err: &mut dyn Write, color: bool) -> i32 {
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => {
            let _ = write!(err, "{USAGE}");
            return EXIT_MISTAKE;
        }
    };
    let allowed: &[&str] = match command {
        "--help" | "-h" | "help" => {
            let _ = write!(out, "{USAGE}");
            return EXIT_PASSED;
        }
        "--version" | "-V" => {
            let _ = writeln!(out, "snaglist {VERSION}");
            return EXIT_PASSED;
        }
        "run" => &[
            "--root",
            "--lock",
            "--seed",
            "--json",
            "--only",
            "--jobs",
            "--contain",
            "--require-seal",
            "--expect-seal",
        ],
        "seal" => &["--root", "--lock"],
        "validate" => &["--root"],
        other => {
            let _ = writeln!(err, "\"{other}\" is not a snaglist command.\n\n{USAGE}");
            return EXIT_MISTAKE;
        }
    };
    let args = match Args::read(command, rest, allowed) {
        Ok(args) => args,
        Err(problem) => {
            let _ = writeln!(err, "{problem}");
            return EXIT_MISTAKE;
        }
    };
    let result = match command {
        "run" => run(&args, out, err, color),
        "seal" => seal_command(&args, out, err),
        _ => validate(&args, out, err),
    };
    result.unwrap_or_else(|code| code)
}

#[derive(Default)]
struct Args {
    paths: Vec<PathBuf>,
    root: Option<PathBuf>,
    lock: Option<PathBuf>,
    seed: Option<u64>,
    json: Option<PathBuf>,
    only: Vec<String>,
    jobs: Option<usize>,
    contain: bool,
    require_seal: bool,
    expect_seal: Option<String>,
}

impl Args {
    fn read(command: &str, words: &[String], allowed: &[&str]) -> Result<Args, String> {
        let mut args = Args::default();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            if !word.starts_with("--") {
                args.paths.push(PathBuf::from(word));
                continue;
            }
            if !allowed.contains(&word.as_str()) {
                return Err(format!(
                    "{word} is not an option of \"snaglist {command}\". See snaglist --help."
                ));
            }
            if word == "--require-seal" {
                args.require_seal = true;
                continue;
            }
            if word == "--contain" {
                args.contain = true;
                continue;
            }
            let value = words
                .next()
                .ok_or_else(|| format!("{word} needs a value after it"))?;
            match word.as_str() {
                "--root" => args.root = Some(PathBuf::from(value)),
                "--lock" => args.lock = Some(PathBuf::from(value)),
                "--json" => args.json = Some(PathBuf::from(value)),
                "--expect-seal" => args.expect_seal = Some(value.clone()),
                "--only" => args.only.push(value.clone()),
                "--jobs" => {
                    let jobs = value
                        .parse()
                        .ok()
                        .filter(|jobs| (1..=MOST_JOBS).contains(jobs))
                        .ok_or_else(|| {
                            format!("--jobs needs a number from 1 to {MOST_JOBS}, not \"{value}\"")
                        })?;
                    args.jobs = Some(jobs);
                }
                "--seed" => {
                    let seed = value
                        .parse()
                        .map_err(|_| format!("--seed needs a whole number, not \"{value}\""))?;
                    args.seed = Some(seed);
                }
                _ => unreachable!("every allowed option is handled above"),
            }
        }
        Ok(args)
    }
}

struct LoadedFile {
    path: PathBuf,
    label: String,
    suite: Suite,
}

/// The check files of one command, read and free of mistakes.
struct Loaded {
    root: PathBuf,
    files: Vec<LoadedFile>,
    lock_path: PathBuf,
    lock_folder: PathBuf,
}

impl Loaded {
    fn checks(&self) -> usize {
        self.files.iter().map(|file| file.suite.checks.len()).sum()
    }

    /// The seal of the files as they are on disk now, including the extra
    /// files named in `seal` lines.
    fn current_seal(&self, err: &mut dyn Write) -> Result<Seal, i32> {
        let mut covered: Vec<PathBuf> = self.files.iter().map(|file| file.path.clone()).collect();
        for file in &self.files {
            for extra in &file.suite.sealed_files {
                let path = self.root.join(extra);
                if !path.is_file() {
                    let _ = writeln!(
                        err,
                        "{}: the sealed file \"{extra}\" does not exist in the project",
                        file.label
                    );
                    return Err(EXIT_MISTAKE);
                }
                covered.push(path);
            }
        }
        Seal::of(&covered, &self.lock_folder).map_err(|problem| {
            let _ = writeln!(err, "{problem}");
            EXIT_MISTAKE
        })
    }
}

fn load(args: &Args, err: &mut dyn Write) -> Result<Loaded, i32> {
    let mistake = |err: &mut dyn Write, problem: String| {
        let _ = writeln!(err, "{problem}");
        EXIT_MISTAKE
    };

    let root = args.root.clone().unwrap_or_else(|| PathBuf::from("."));
    let root = root.canonicalize().map_err(|_| {
        mistake(
            err,
            format!("the project folder {} does not exist", root.display()),
        )
    })?;

    let paths = if args.paths.is_empty() {
        let default = root.join("checks");
        if !default.is_dir() {
            let problem = format!(
                "No checks were named, and there is no \"checks\" folder in {}.\nName a .snag file or a folder of them.",
                root.display()
            );
            return Err(mistake(err, problem));
        }
        vec![default]
    } else {
        args.paths.clone()
    };

    let found = seal::collect(&paths).map_err(|problem| mistake(err, problem))?;
    if found.is_empty() {
        return Err(mistake(err, "there are no .snag files there".to_string()));
    }

    let mut files = Vec::new();
    let mut mistakes = 0;
    for path in found {
        let label = shown(&path, &root);
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(problem) => {
                let _ = writeln!(err, "{label}: could not be read: {problem}");
                mistakes += 1;
                continue;
            }
        };
        match crate::parse(&source) {
            Ok(suite) => files.push(LoadedFile { path, label, suite }),
            Err(problem) => {
                let _ = writeln!(
                    err,
                    "{label}:{}:{}: {}",
                    problem.line, problem.col, problem.message
                );
                mistakes += 1;
            }
        }
    }
    if mistakes > 0 {
        return Err(EXIT_MISTAKE);
    }

    let lock_path = args
        .lock
        .clone()
        .unwrap_or_else(|| root.join(seal::LOCK_NAME));
    let lock_folder = match lock_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok(Loaded {
        root,
        files,
        lock_path,
        lock_folder,
    })
}

fn validate(args: &Args, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, i32> {
    let loaded = load(args, err)?;
    let _ = writeln!(
        out,
        "{}, {}: no mistakes found",
        count("file", loaded.files.len()),
        count("check", loaded.checks())
    );
    Ok(EXIT_PASSED)
}

fn seal_command(args: &Args, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, i32> {
    let loaded = load(args, err)?;
    let seal = loaded.current_seal(err)?;
    if let Err(problem) = std::fs::write(&loaded.lock_path, seal.to_json()) {
        let _ = writeln!(
            err,
            "could not write {}: {problem}",
            loaded.lock_path.display()
        );
        return Err(EXIT_MISTAKE);
    }
    let fingerprint = seal.fingerprint();
    let _ = writeln!(
        out,
        "Sealed {} in {}\nfingerprint {fingerprint}\n\n\
         A run now stops if any of these files has changed. Anyone who can edit the\n\
         checks can also seal them again, so keep the fingerprint somewhere the code's\n\
         author cannot change, such as your CI settings, and run with:\n\n  \
         snaglist run --expect-seal {fingerprint}",
        count("file", seal.entries.len()),
        shown(&loaded.lock_path, &loaded.root),
    );
    Ok(EXIT_PASSED)
}

/// Compares the checks with their seal. `Err` means the run must not start.
fn check_seal(args: &Args, loaded: &Loaded, err: &mut dyn Write) -> Result<SealState, i32> {
    let lock_label = shown(&loaded.lock_path, &loaded.root);
    if !loaded.lock_path.exists() {
        let demanded = match (&args.expect_seal, args.require_seal) {
            (Some(_), _) => "--expect-seal",
            (None, true) => "--require-seal",
            (None, false) => return Ok(SealState::None),
        };
        let _ = writeln!(
            err,
            "There is no seal at {lock_label}, and {demanded} was given. Nothing was run."
        );
        return Err(EXIT_SEAL);
    }

    let current = loaded.current_seal(err)?;
    let sealed = std::fs::read_to_string(&loaded.lock_path)
        .map_err(|problem| problem.to_string())
        .and_then(|text| Seal::from_json(&text))
        .map_err(|problem| {
            let _ = writeln!(err, "{lock_label}: {problem}. Nothing was run.");
            EXIT_SEAL
        })?;

    let problems = sealed.problems(&current, &loaded.lock_folder);
    if !problems.is_empty() {
        let _ = writeln!(err, "The checks do not match their seal ({lock_label}):");
        for problem in &problems {
            let _ = writeln!(err, "  {problem}");
        }
        let _ = writeln!(
            err,
            "Nothing was run. If the change is meant, run \"snaglist seal\" again and update any fingerprint you keep."
        );
        return Err(EXIT_SEAL);
    }

    let fingerprint = sealed.fingerprint();
    if let Some(expected) = &args.expect_seal
        && *expected != fingerprint
    {
        let _ = writeln!(
            err,
            "The seal's fingerprint is {fingerprint},\nbut --expect-seal asked for {expected}.\n\
             The checks were sealed again after that fingerprint was recorded. Nothing was run."
        );
        return Err(EXIT_SEAL);
    }
    Ok(SealState::Intact { fingerprint })
}

fn run(args: &Args, out: &mut dyn Write, err: &mut dyn Write, color: bool) -> Result<i32, i32> {
    let loaded = load(args, err)?;
    let seal = check_seal(args, &loaded, err)?;
    if args.contain
        && let Err(problem) = exec::contain_writes()
    {
        let _ = writeln!(err, "{problem}. Nothing was run.");
        return Err(EXIT_MISTAKE);
    }

    // The checks to run, in the order they are reported: the file each is
    // in, and the check.
    let wanted: Vec<String> = args.only.iter().map(|text| text.to_lowercase()).collect();
    let all = loaded.checks();
    let chosen: Vec<(usize, &crate::ast::Check)> = loaded
        .files
        .iter()
        .enumerate()
        .flat_map(|(file, loaded)| loaded.suite.checks.iter().map(move |check| (file, check)))
        .filter(|(_, check)| {
            let name = check.name.to_lowercase();
            wanted.is_empty() || wanted.iter().any(|text| name.contains(text))
        })
        .collect();
    if chosen.is_empty() && !wanted.is_empty() {
        let _ = writeln!(
            err,
            "--only matched none of the {}. Nothing was run.",
            count("check", all)
        );
        return Err(EXIT_MISTAKE);
    }

    let seed = args.seed.unwrap_or_else(inputs::fresh_seed);
    let options = Options {
        root: loaded.root.clone(),
        seed,
    };
    let jobs = args.jobs.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|processors| processors.get())
            .unwrap_or(1)
            .min(USUAL_MOST_JOBS)
    });

    let _ = writeln!(
        out,
        "snaglist {VERSION}\n{}\nseed: {seed}",
        report::seal_line(&seal)
    );
    if chosen.len() < all {
        let _ = writeln!(
            out,
            "only: {} of {} chosen",
            chosen.len(),
            count("check", all)
        );
    }
    if args.contain {
        let _ = writeln!(
            out,
            "contained: the programs cannot write outside their own folders"
        );
    }

    // Shows each result as soon as every check before it has been shown, so
    // the report reads the same however the work was shared out.
    let mut results: Vec<Option<CheckResult>> = chosen.iter().map(|_| None).collect();
    let mut shown_up_to = 0;
    let mut titled: Option<usize> = None;
    let mut show = |results: &[Option<CheckResult>], out: &mut dyn Write| {
        while let Some(Some(result)) = results.get(shown_up_to) {
            let file = chosen[shown_up_to].0;
            if titled != Some(file) {
                titled = Some(file);
                let file = &loaded.files[file];
                let title = match &file.suite.name {
                    Some(name) => format!("{} ({name})", file.label),
                    None => file.label.clone(),
                };
                let _ = writeln!(out, "\n{title}");
            }
            let _ = write!(out, "{}", report::check_lines(result, color));
            shown_up_to += 1;
        }
        let _ = out.flush();
    };

    // First, side by side, the checks that do not mind company.
    let shared: Vec<usize> = (0..chosen.len())
        .filter(|&index| jobs > 1 && !runner::runs_alone(chosen[index].1))
        .collect();
    if !shared.is_empty() {
        let pool = Pool::new(jobs);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..jobs.min(shared.len()) {
                let done = done.clone();
                let (pool, next, shared, chosen, options) =
                    (&pool, &next, &shared, &chosen, &options);
                scope.spawn(move || {
                    loop {
                        let turn = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(&index) = shared.get(turn) else {
                            break;
                        };
                        if exec::interrupted().is_some() {
                            break;
                        }
                        let result = runner::run_check_with(chosen[index].1, options, pool);
                        // What a check reports once it was interrupted is the
                        // interruption, not the program, so it is dropped.
                        if exec::interrupted().is_some() {
                            break;
                        }
                        let _ = done.send((index, result));
                    }
                });
            }
            drop(done);
            for (index, result) in finished {
                results[index] = Some(result);
                show(&results, out);
            }
        });
    }
    // Then, one at a time, the checks that need the machine to themselves.
    for index in 0..chosen.len() {
        if results[index].is_some() || exec::interrupted().is_some() {
            continue;
        }
        let result = runner::run_check(chosen[index].1, &options);
        if exec::interrupted().is_some() {
            break;
        }
        results[index] = Some(result);
        show(&results, out);
    }

    if let Some(signal) = exec::interrupted() {
        let _ = out.flush();
        let unfinished = results
            .iter()
            .position(|result| result.is_none())
            .map(|index| chosen[index].1.name.as_str())
            .unwrap_or_default();
        let _ = writeln!(
            err,
            "interrupted: stopped what was running; \"{unfinished}\" and the checks after it did not finish"
        );
        return Ok(128 + signal);
    }

    let mut report = Report {
        seed,
        root: path_text(&loaded.root),
        seal,
        left_out: all - chosen.len(),
        contained: args.contain,
        files: Vec::new(),
    };
    let mut results = results.into_iter().flatten();
    for (index, file) in loaded.files.iter().enumerate() {
        let checks: Vec<CheckResult> = chosen
            .iter()
            .filter(|(in_file, _)| *in_file == index)
            .filter_map(|_| results.next())
            .collect();
        if checks.is_empty() && !wanted.is_empty() {
            continue;
        }
        report.files.push(FileReport {
            path: file.label.clone(),
            suite: file.suite.name.clone(),
            checks,
        });
    }
    let _ = write!(out, "\n{}", report::summary_lines(&report));

    if let Some(path) = &args.json
        && let Err(problem) = std::fs::write(path, report::to_json(&report))
    {
        let _ = writeln!(err, "could not write {}: {problem}", path.display());
        return Err(EXIT_MISTAKE);
    }
    Ok(if report.passed() {
        EXIT_PASSED
    } else {
        EXIT_FAILED
    })
}

/// How a check file is named to the user: from the project when it is
/// inside it, otherwise from where the command was run.
fn shown(path: &Path, root: &Path) -> String {
    let here = std::env::current_dir().ok();
    seal::inside(path, root)
        .or_else(|| here.and_then(|here| seal::inside(path, &here)))
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
