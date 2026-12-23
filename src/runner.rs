//! Runs one check against a program or a service and decides whether it holds.

use crate::ast::*;
use crate::exec::{self, Exit, Launch, Outcome};
use crate::http;
use crate::inputs::{self, Rng};
use crate::service::{self, Service, Start};
pub use crate::text::{bytes_text, quote, time_text};
use crate::text::{signal_name, without_final_line_breaks};
use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// How many generated inputs a check runs when it has no `cases` line.
pub const DEFAULT_CASES: u32 = 20;
/// How long one run may take when the check has no `timeout` line.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// How long a service may take to accept its first connection when its
/// serve line does not say.
pub const DEFAULT_READY_MS: u64 = 20_000;

pub struct Options {
    /// The project folder. Relative program paths and `{root}` point here.
    pub root: PathBuf,
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CheckResult {
    pub name: String,
    pub line: usize,
    pub passed: bool,
    /// How many times the program was started.
    pub runs: usize,
    pub failures: Vec<Failure>,
    pub notes: Vec<String>,
    pub time_ms: Option<TimeStats>,
    pub peak_memory_bytes: Option<u64>,
}

/// One line of a check that did not hold, with the first input that broke it.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    /// The line in the `.snag` file.
    pub line: usize,
    pub message: String,
    pub inputs: Vec<(String, String)>,
    /// How many runs broke this line. `None` for a budget, which is judged
    /// over all the runs together.
    pub count: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeStats {
    pub median: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// Summarises run times given in milliseconds. `None` when there are none.
///
/// Percentiles use the nearest-rank method: p95 of 100 runs is the 95th
/// fastest, a time that really occurred.
pub fn time_stats(times_ms: &[f64]) -> Option<TimeStats> {
    if times_ms.is_empty() {
        return None;
    }
    let mut sorted = times_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let at = |fraction: f64| {
        let rank = (fraction * sorted.len() as f64).ceil() as usize;
        sorted[rank.clamp(1, sorted.len()) - 1]
    };
    Some(TimeStats {
        median: at(0.5),
        p95: at(0.95),
        p99: at(0.99),
        max: sorted[sorted.len() - 1],
    })
}

/// How many programs may run at the same moment. Whoever wants to start one
/// takes a turn first and gives it back when the program has ended.
pub struct Pool {
    jobs: usize,
    free: Mutex<usize>,
    freed: Condvar,
}

/// A turn taken from a [`Pool`]. Dropping it gives the turn back.
pub struct Turn<'a>(&'a Pool);

impl Pool {
    pub fn new(jobs: usize) -> Pool {
        let jobs = jobs.max(1);
        Pool {
            jobs,
            free: Mutex::new(jobs),
            freed: Condvar::new(),
        }
    }

    pub fn jobs(&self) -> usize {
        self.jobs
    }

    /// Waits until fewer than `jobs` turns are out, then takes one.
    pub fn take(&self) -> Turn<'_> {
        let mut free = self
            .free
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while *free == 0 {
            free = self
                .freed
                .wait(free)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        *free -= 1;
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self
            .0
            .free
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) += 1;
        self.0.freed.notify_one();
    }
}

/// True if the check must have the machine to itself. A budget is judged on
/// what was measured, and other work spoils the measuring: it stretches
/// times, and on Linux the memory this process holds for another program's
/// output would be counted against this one. A check that runs in the
/// project folder waits too, because two programs there at once could trip
/// over each other.
pub fn runs_alone(check: &Check) -> bool {
    check.in_project || !check.budgets.is_empty()
}

/// Runs one check, one program at a time.
pub fn run_check(check: &Check, options: &Options) -> CheckResult {
    run_check_with(check, options, &Pool::new(1))
}

/// Runs one check, starting programs only as the pool allows. With a pool
/// of more than one, the inputs of a program check run side by side, unless
/// the check [`runs_alone`]. The result does not depend on the pool: the
/// same seed gives the same inputs, reported in the same order.
pub fn run_check_with(check: &Check, options: &Options, pool: &Pool) -> CheckResult {
    let mut rng = Rng::new(inputs::seed_for(options.seed, &check.name));
    let secrets = check
        .secrets
        .iter()
        .map(|name| {
            (
                name.clone(),
                format!("snag-canary-{:016x}{:016x}", rng.next_u64(), rng.next_u64()),
            )
        })
        .collect();
    let mut session = Session::new(check, &options.root, secrets);

    let cases = case_count(check);
    let repeat = check.repeat as usize;
    let givens: Vec<Vec<(String, String)>> = (0..cases)
        .map(|case| {
            check
                .givens
                .iter()
                .map(|g| (g.name.clone(), inputs::generate(&g.kind, case, &mut rng)))
                .collect()
        })
        .collect();
    let mut runs = 0;
    match &check.request {
        None => {
            runs = session.run_commands(&givens, repeat, pool);
            session.judge_budgets(runs);
        }
        // The requests of one check go to one copy of the service, one after
        // another, so the whole check takes a single turn.
        Some(request) => {
            let _turn = pool.take();
            match session.start_service() {
                Err(problem) => session.tally.push((
                    "service".to_string(),
                    Failure {
                        line: session.serve_line(),
                        message: problem,
                        inputs: Vec::new(),
                        count: None,
                    },
                )),
                Ok(()) => {
                    'cases: for given in &givens {
                        let mut memory = CaseMemory::default();
                        for _ in 0..repeat {
                            // Asked to stop: what is running has been killed already.
                            if exec::interrupted().is_some() {
                                break 'cases;
                            }
                            session.run = runs;
                            runs += 1;
                            for (key, line, message) in
                                session.one_request(request, given, &mut memory)
                            {
                                session.record(key, line, message, given, session.run);
                            }
                            session.last_given = given.clone();
                            if session.stop {
                                break 'cases;
                            }
                        }
                    }
                    session.close_service();
                    session.judge_budgets(runs);
                }
            }
        }
    }

    // An input is unsteady when some of its repeats passed and some did not.
    let mut unsteady: Vec<usize> = Vec::new();
    for case in 0..cases {
        let first = case * repeat;
        let done = runs.min(first + repeat).saturating_sub(first);
        let failed = session.failed_runs.range(first..first + repeat).count();
        if failed > 0 && failed < done {
            unsteady.push(done - failed);
        }
    }

    let mut notes = Vec::new();
    if let Some(passes) = unsteady.first() {
        let example = format!("passed {passes} of {} runs", check.repeat);
        notes.push(if check.givens.is_empty() {
            format!("unstable: the same input {example}")
        } else {
            format!(
                "unstable: {} of the inputs passed on some runs and failed on others (one {example})",
                unsteady.len()
            )
        });
    }
    if session.output_was_cut {
        notes.push(format!(
            "output longer than {} was cut",
            bytes_text(exec::OUTPUT_LIMIT as u64)
        ));
    }

    let failures: Vec<Failure> = std::mem::take(&mut session.tally)
        .into_iter()
        .map(|(_, failure)| failure)
        .collect();
    CheckResult {
        name: check.name.clone(),
        line: check.line,
        passed: failures.is_empty(),
        runs,
        failures,
        notes,
        time_ms: time_stats(&session.times_ms),
        peak_memory_bytes: session.peak_memory_bytes,
    }
}

/// How many different inputs a check runs. Hostile text always runs its
/// whole pack.
fn case_count(check: &Check) -> usize {
    if check.givens.is_empty() {
        return 1;
    }
    let asked = check.cases.map(|n| n as usize);
    if check
        .givens
        .iter()
        .any(|g| g.kind == GivenKind::HostileText)
    {
        inputs::hostile_texts().len().max(asked.unwrap_or(0))
    } else {
        asked.unwrap_or(DEFAULT_CASES as usize)
    }
}

/// What must be remembered between repeats of one input.
#[derive(Default)]
struct CaseMemory {
    /// What each reference command printed, by expectation index.
    references: HashMap<usize, Result<String, String>>,
    /// The first output seen, for `is stable`, by expectation index.
    first_outputs: HashMap<usize, Vec<u8>>,
}

struct Session<'a> {
    check: &'a Check,
    root: &'a Path,
    secrets: Vec<(String, String)>,
    /// The same secrets, in every form they are looked for.
    canaries: Vec<Canary>,
    regexes: HashMap<usize, regex::Regex>,
    times_ms: Vec<f64>,
    peak_memory_bytes: Option<u64>,
    /// The longest run so far, with the input that caused it.
    slowest: Option<(f64, Vec<(String, String)>)>,
    /// The run that held the most memory so far, with its input.
    hungriest: Option<(u64, Vec<(String, String)>)>,
    output_was_cut: bool,
    /// Failures so far, each under a key that identifies its cause.
    tally: Vec<(String, Failure)>,
    /// The runs, counted from 0, in which something was broken.
    failed_runs: BTreeSet<usize>,
    /// The run in progress, and the input of the one before it.
    run: usize,
    last_given: Vec<(String, String)>,
    /// For a request check: the running service and the folder it works in.
    service: Option<Service>,
    service_work: Option<WorkFolder>,
    /// True once the running copy of the service has answered a request.
    answered: bool,
    /// Set when going on makes no sense, because the service will not start.
    stop: bool,
}

/// What was going on when a copy of the service ended.
enum When {
    /// It had just answered a request, and no other was in flight.
    AfterAnswering,
    /// A request had been sent and not yet answered.
    WhileHandling,
    /// It had answered nothing, and no request was in flight.
    WithNothingAsked,
}

/// A broken line from one run: a key for its cause, the line, the message.
type Broken = (String, usize, String);

/// What one run of a program showed.
struct RunReport {
    /// How long it took, the most memory it held, and whether its output
    /// was cut. `None` when the program never started.
    measured: Option<(Duration, u64, bool)>,
    broken: Vec<Broken>,
}

/// A planted secret, in every form it is looked for. A program that prints
/// its key in base64 or in hex has given it away just the same.
struct Canary {
    name: String,
    /// What to look for, and how to describe finding it.
    forms: Vec<(&'static str, Vec<u8>)>,
}

impl Canary {
    fn new(name: &str, value: &str) -> Canary {
        let bytes = value.as_bytes();
        let mut forms: Vec<(&'static str, Vec<u8>)> = vec![("", bytes.to_vec())];
        let mut add = |label: &'static str, needle: Vec<u8>| {
            if !needle.is_empty() && !forms.iter().any(|(_, existing)| *existing == needle) {
                forms.push((label, needle));
            }
        };
        for alphabet in [BASE64, BASE64_URL] {
            for needle in base64_needles(bytes, alphabet) {
                add(", base64-encoded", needle);
            }
        }
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        add(", hex-encoded", hex.to_uppercase().into_bytes());
        add(", hex-encoded", hex.into_bytes());
        add(", reversed", bytes.iter().rev().copied().collect());
        Canary {
            name: name.to_string(),
            forms,
        }
    }

    /// How the secret appears in these bytes: `""` for as it is, a few
    /// words for an encoded form, `None` for not at all.
    fn found_in(&self, bytes: &[u8]) -> Option<&'static str> {
        self.forms
            .iter()
            .find(|(_, needle)| memchr::memmem::find(bytes, needle).is_some())
            .map(|(form, _)| *form)
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// What base64 makes of the secret wherever it falls in a longer text.
/// Base64 turns three bytes into four characters, so the secret can start
/// at three different places in that rhythm, and each gives other
/// characters. The characters at either end that also depend on the bytes
/// around the secret are left out.
fn base64_needles(secret: &[u8], alphabet: &[u8; 64]) -> Vec<Vec<u8>> {
    (0..3)
        .map(|before| {
            let mut bytes = vec![0u8; before];
            bytes.extend_from_slice(secret);
            let mut encoded = Vec::new();
            for group in bytes.chunks(3) {
                let mut word = [0u8; 3];
                word[..group.len()].copy_from_slice(group);
                let bits = u32::from(word[0]) << 16 | u32::from(word[1]) << 8 | u32::from(word[2]);
                // A group of one byte fills two characters, of two bytes three.
                for place in 0..=group.len() {
                    encoded.push(alphabet[(bits >> (18 - 6 * place)) as usize & 63]);
                }
            }
            // The first characters hold bits of what came before the secret,
            // and the last holds bits of what comes after, unless the secret
            // ends exactly on a group.
            let from = [0, 2, 3][before];
            let to = encoded.len() - usize::from(bytes.len() % 3 != 0);
            encoded.get(from..to).unwrap_or_default().to_vec()
        })
        .collect()
}

/// What one run produced: a finished program, or an answer from the service.
enum Seen<'a> {
    Program { outcome: &'a Outcome, cwd: &'a Path },
    Answer(&'a http::Response),
}

impl Session<'_> {
    fn new<'a>(check: &'a Check, root: &'a Path, secrets: Vec<(String, String)>) -> Session<'a> {
        let regexes = check
            .expects
            .iter()
            .enumerate()
            .filter_map(|(index, expect)| {
                let ExpectKind::Text { matcher, .. } = &expect.kind else {
                    return None;
                };
                let source = match matcher {
                    Matcher::Matches(source) => source,
                    Matcher::JsonAt { then, .. } => match then.as_ref() {
                        Matcher::Matches(source) => source,
                        _ => return None,
                    },
                    _ => return None,
                };
                Some((
                    index,
                    regex::Regex::new(source).expect("the parser checked that this compiles"),
                ))
            })
            .collect();

        Session {
            check,
            root,
            canaries: secrets
                .iter()
                .map(|(name, value)| Canary::new(name, value))
                .collect(),
            secrets,
            regexes,
            times_ms: Vec::new(),
            peak_memory_bytes: None,
            slowest: None,
            hungriest: None,
            output_was_cut: false,
            tally: Vec::new(),
            failed_runs: BTreeSet::new(),
            run: 0,
            last_given: Vec::new(),
            service: None,
            service_work: None,
            answered: false,
            stop: false,
        }
    }

    fn record(
        &mut self,
        key: String,
        line: usize,
        message: String,
        given: &[(String, String)],
        run: usize,
    ) {
        self.failed_runs.insert(run);
        match self.tally.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, failure)) => failure.count = failure.count.map(|count| count + 1),
            None => self.tally.push((
                key,
                Failure {
                    line,
                    message,
                    inputs: given.to_vec(),
                    count: Some(1),
                },
            )),
        }
    }

    /// Runs a program check: every input, `repeat` times each, and returns
    /// how many runs were made. One input does not depend on another, so
    /// when the pool allows more than one program at a time the inputs run
    /// side by side. What they found is taken in afterwards, in order.
    fn run_commands(
        &mut self,
        givens: &[Vec<(String, String)>],
        repeat: usize,
        pool: &Pool,
    ) -> usize {
        let workers = if runs_alone(self.check) {
            1
        } else {
            pool.jobs().min(givens.len())
        };
        let finished: Vec<Vec<RunReport>> = if workers <= 1 {
            let mut finished = Vec::new();
            for given in givens {
                let reports = self.run_case(given, repeat, pool);
                let cut_short = reports.len() < repeat;
                finished.push(reports);
                if cut_short {
                    break;
                }
            }
            finished
        } else {
            let session = &*self;
            let next = AtomicUsize::new(0);
            let slots: Vec<Mutex<Option<Vec<RunReport>>>> =
                givens.iter().map(|_| Mutex::new(None)).collect();
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        loop {
                            let case = next.fetch_add(1, Ordering::SeqCst);
                            if case >= givens.len() || exec::interrupted().is_some() {
                                break;
                            }
                            let reports = session.run_case(&givens[case], repeat, pool);
                            *slots[case]
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner()) = Some(reports);
                        }
                    });
                }
            });
            slots
                .into_iter()
                .map_while(|slot| {
                    slot.into_inner()
                        .unwrap_or_else(|poison| poison.into_inner())
                })
                .collect()
        };

        let mut runs = 0;
        for (given, reports) in givens.iter().zip(finished) {
            let cut_short = reports.len() < repeat;
            for report in reports {
                self.run = runs;
                runs += 1;
                self.absorb(report, given);
            }
            // Asked to stop part-way: nothing after this input counts.
            if cut_short {
                break;
            }
        }
        runs
    }

    /// Runs one input `repeat` times, or fewer if asked to stop.
    fn run_case(&self, given: &[(String, String)], repeat: usize, pool: &Pool) -> Vec<RunReport> {
        let mut memory = CaseMemory::default();
        let mut reports = Vec::with_capacity(repeat);
        for _ in 0..repeat {
            let _turn = pool.take();
            // Asked to stop: what is running has been killed already.
            if exec::interrupted().is_some() {
                break;
            }
            reports.push(self.command_once(given, &mut memory));
        }
        reports
    }

    /// Takes in what one run of a program showed.
    fn absorb(&mut self, report: RunReport, given: &[(String, String)]) {
        if let Some((wall, peak, cut)) = report.measured {
            self.took(wall, given);
            self.peak_memory_bytes = Some(self.peak_memory_bytes.unwrap_or(0).max(peak));
            if self.hungriest.as_ref().is_none_or(|(most, _)| peak > *most) {
                self.hungriest = Some((peak, given.to_vec()));
            }
            self.output_was_cut |= cut;
        }
        let run = self.run;
        for (key, line, message) in report.broken {
            self.record(key, line, message, given, run);
        }
    }

    /// Starts the program once and says what it measured and every line of
    /// the check that was broken. It changes nothing in the session, so
    /// several inputs can be run at the same time.
    fn command_once(&self, given: &[(String, String)], memory: &mut CaseMemory) -> RunReport {
        let check = self.check;
        let unmeasured = |key: &str, message: String| RunReport {
            measured: None,
            broken: vec![(key.to_string(), check.line, message)],
        };
        let work = match WorkFolder::create() {
            Ok(work) => work,
            Err(problem) => {
                return unmeasured("work", format!("could not make a work folder: {problem}"));
            }
        };
        let values = self.values(given, work.path());
        let launch = self.launch_for(&check.run, &values, work.path());
        let cwd = launch.cwd.clone();
        let timeout = launch.timeout;

        let outcome = match exec::launch(&launch) {
            Ok(outcome) => outcome,
            Err(problem) => return unmeasured("start", problem),
        };
        let measured = Some((outcome.wall, outcome.peak_memory_bytes, outcome.truncated));

        if outcome.exit == Exit::TimedOut {
            let message = format!(
                "timed out after {}",
                time_text(timeout.as_secs_f64() * 1000.0)
            );
            return RunReport {
                measured,
                broken: vec![("timeout".to_string(), check.line, message)],
            };
        }

        let mut broken = Vec::new();
        for canary in &self.canaries {
            let name = &canary.name;
            for (stream, bytes) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
                if let Some(form) = canary.found_in(bytes) {
                    broken.push((
                        format!("secret {name} {stream}"),
                        check.line,
                        format!("the secret {name} appeared in {stream}{form}"),
                    ));
                }
            }
        }
        let seen = Seen::Program {
            outcome: &outcome,
            cwd: &cwd,
        };
        for (index, expect) in check.expects.iter().enumerate() {
            if let Some(message) = self.judge(index, expect, &seen, &values, memory) {
                broken.push((format!("expect {index}"), expect.line, message));
            }
        }
        RunReport { measured, broken }
    }

    /// Notes how long a run took, and which input the longest one had.
    fn took(&mut self, wall: Duration, given: &[(String, String)]) {
        let took_ms = wall.as_secs_f64() * 1000.0;
        self.times_ms.push(took_ms);
        if self
            .slowest
            .as_ref()
            .is_none_or(|(slowest, _)| took_ms > *slowest)
        {
            self.slowest = Some((took_ms, given.to_vec()));
        }
    }

    // ------------------------------------------------------------ requests

    /// Sends the request once and returns every line of the check it broke.
    fn one_request(
        &mut self,
        request: &Request,
        given: &[(String, String)],
        memory: &mut CaseMemory,
    ) -> Vec<Broken> {
        let check = self.check;
        // A service that has died since its last answer is charged to the
        // request it had just answered.
        if let Some(exit) = self.service.as_mut().and_then(|service| service.exited()) {
            self.died_between_requests(request, exit, self.run.saturating_sub(1));
            self.retire_service();
        }
        // What to say about a copy of the service that was found dead in the
        // middle of this run, until it is known which request killed it.
        let mut found_dead: Option<(String, String)> = None;
        let (values, response) = loop {
            if self.service.is_none()
                && let Err(problem) = self.start_service()
            {
                self.stop = true;
                return vec![("service".to_string(), self.serve_line(), problem)];
            }
            let (addr, work) = match (&self.service, &self.service_work) {
                (Some(service), Some(work)) => (service.addr(), work.path().to_path_buf()),
                _ => unreachable!("the service was started just above"),
            };
            let values = self.values(given, &work);
            let timeout = Duration::from_millis(check.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));

            let failure = match http::send(&self.wire(request, &values, addr, timeout)) {
                Ok(response) => break (values, response),
                Err(failure) => failure,
            };
            // A service that crashed takes a moment to be seen as gone.
            let patience = match failure {
                http::Failure::TimedOut => Duration::ZERO,
                _ => Duration::from_millis(300),
            };
            let died = self
                .service
                .as_mut()
                .and_then(|service| service.exited_within(patience));
            match died {
                // It had answered before, so it may have died after that
                // answer and not because of this request. A fresh copy,
                // sent this request alone, settles which.
                Some(exit) if self.answered && found_dead.is_none() => {
                    found_dead = Some((
                        self.death(When::AfterAnswering, exit),
                        self.death(When::WhileHandling, exit),
                    ));
                    self.retire_service();
                }
                Some(exit) => {
                    let message = match found_dead {
                        Some((_, while_handling)) => while_handling,
                        None => self.death(When::WhileHandling, exit),
                    };
                    self.retire_service();
                    return vec![("died during".to_string(), self.crash_line(request), message)];
                }
                None => {
                    if let Some((after_answering, _)) = found_dead {
                        self.blame_the_request_before(request, after_answering);
                    }
                    return vec![match failure {
                        http::Failure::TimedOut => (
                            "timeout".to_string(),
                            request.line,
                            format!(
                                "timed out after {}",
                                time_text(timeout.as_secs_f64() * 1000.0)
                            ),
                        ),
                        other => ("no answer".to_string(), request.line, other.to_string()),
                    }];
                }
            }
        };
        // The fresh copy answered, so the copy before it died of what it had
        // been sent earlier.
        if let Some((after_answering, _)) = found_dead {
            self.blame_the_request_before(request, after_answering);
        }
        self.answered = true;
        self.took(response.wall, given);
        self.output_was_cut |= response.truncated;

        let mut broken = Vec::new();
        for canary in &self.canaries {
            let name = &canary.name;
            for (place, bytes) in [
                ("the headers", &response.head),
                ("the body", &response.body),
            ] {
                if let Some(form) = canary.found_in(bytes) {
                    broken.push((
                        format!("secret {name} {place}"),
                        check.line,
                        format!("the secret {name} appeared in {place}{form}"),
                    ));
                }
            }
        }
        let seen = Seen::Answer(&response);
        for (index, expect) in check.expects.iter().enumerate() {
            if let Some(message) = self.judge(index, expect, &seen, &values, memory) {
                broken.push((format!("expect {index}"), expect.line, message));
            }
        }
        if let Some(exit) = self.service.as_mut().and_then(|service| service.exited()) {
            let message = self.death(When::AfterAnswering, exit);
            broken.push(("died after".to_string(), self.crash_line(request), message));
            self.retire_service();
        }
        broken
    }

    /// Records that the service died after answering the run before this one.
    fn blame_the_request_before(&mut self, request: &Request, message: String) {
        let before = self.last_given.clone();
        self.record(
            "died after".to_string(),
            self.crash_line(request),
            message,
            &before,
            self.run.saturating_sub(1),
        );
    }

    /// The line a dead service is reported on: the one that expects no
    /// crash, if the check has one, otherwise the request.
    fn crash_line(&self, request: &Request) -> usize {
        self.check
            .expects
            .iter()
            .find(|expect| expect.kind == ExpectKind::NoCrash)
            .map(|expect| expect.line)
            .unwrap_or(request.line)
    }

    fn serve_line(&self) -> usize {
        self.check
            .service
            .as_ref()
            .map(|serve| serve.line)
            .unwrap_or(self.check.line)
    }

    fn death(&self, when: When, exit: Exit) -> String {
        let last_words = match self.service.as_ref().map(|service| service.last_words()) {
            Some(words) if !words.is_empty() => format!("; its last output: {}", quote(&words)),
            _ => String::new(),
        };
        // A copy that never answered anything may have failed while starting,
        // whatever request happened to be waiting, so the message says so.
        let (when, also) = match when {
            When::AfterAnswering => ("after answering this request", ""),
            When::WhileHandling if self.answered => ("while handling this request", ""),
            When::WhileHandling => (
                "while handling this request",
                ", before it had ever answered one",
            ),
            When::WithNothingAsked => ("before it had answered anything", ""),
        };
        format!(
            "the service stopped {when} ({}){also}{last_words}",
            exec::describe(exit)
        )
    }

    /// Records a copy of the service that ended with no request in flight.
    /// If it had answered one, that request is the last thing that happened
    /// to it, in the run given. If it had not, no request is to blame.
    fn died_between_requests(&mut self, request: &Request, exit: Exit, last_answer_in_run: usize) {
        if self.answered {
            let message = self.death(When::AfterAnswering, exit);
            let last = self.last_given.clone();
            self.record(
                "died after".to_string(),
                self.crash_line(request),
                message,
                &last,
                last_answer_in_run,
            );
        } else {
            let message = self.death(When::WithNothingAsked, exit);
            self.record(
                "died idle".to_string(),
                self.serve_line(),
                message,
                &[],
                self.run,
            );
        }
    }

    /// Starts a fresh copy of the service on a port of its own.
    fn start_service(&mut self) -> Result<(), String> {
        let check = self.check;
        let serve = check
            .service
            .as_ref()
            .expect("the parser gives a request check its service");
        if self.service_work.is_none() {
            self.service_work = Some(
                WorkFolder::create()
                    .map_err(|problem| format!("could not make a work folder: {problem}"))?,
            );
        }
        let work = self
            .service_work
            .as_ref()
            .expect("made just above")
            .path()
            .to_path_buf();

        let port = service::free_port()?;
        let mut values = self.values(&[], &work);
        values.insert("port".to_string(), port.to_string());
        let mut launch = self.launch_for(&serve.command, &values, &work);
        // Many frameworks read the port from here; a check may still set it.
        if !launch.env.iter().any(|(name, _)| name == "PORT") {
            launch.env.push(("PORT".to_string(), port.to_string()));
        }
        let service = Service::start(&Start {
            program: launch.program,
            args: launch.args,
            env: launch.env,
            cwd: launch.cwd,
            port,
            ready_within: Duration::from_millis(serve.ready_within_ms.unwrap_or(DEFAULT_READY_MS)),
        })
        .map_err(|problem| format!("the service did not start: {problem}"))?;
        self.service = Some(service);
        self.answered = false;
        Ok(())
    }

    /// Stops the service and keeps what it showed: its memory, and whether
    /// it printed a secret.
    fn retire_service(&mut self) {
        let Some(service) = self.service.take() else {
            return;
        };
        let stopped = service.stop();
        self.peak_memory_bytes = Some(
            self.peak_memory_bytes
                .unwrap_or(0)
                .max(stopped.peak_memory_bytes),
        );
        for canary in &self.canaries {
            let name = &canary.name;
            let key = format!("secret {name} printed");
            let printed = [&stopped.stdout, &stopped.stderr]
                .iter()
                .find_map(|stream| canary.found_in(stream));
            if let Some(form) = printed
                && !self.tally.iter().any(|(existing, _)| *existing == key)
            {
                self.tally.push((
                    key,
                    Failure {
                        line: self.check.line,
                        message: format!(
                            "the secret {name} appeared in what the service printed{form}"
                        ),
                        inputs: Vec::new(),
                        count: None,
                    },
                ));
            }
        }
    }

    /// Ends a request check: one last look at whether the service died,
    /// then stops it.
    fn close_service(&mut self) {
        let Some(request) = &self.check.request else {
            return;
        };
        let grace = if self.answered {
            Duration::from_millis(20)
        } else {
            Duration::ZERO
        };
        let died = self
            .service
            .as_mut()
            .and_then(|service| service.exited_within(grace));
        if let Some(exit) = died {
            self.died_between_requests(request, exit, self.run);
        }
        self.retire_service();
    }

    /// Builds what goes on the wire. A generated value is encoded for the
    /// place it lands in, so it stays one value whatever it holds.
    fn wire(
        &self,
        request: &Request,
        values: &HashMap<String, String>,
        addr: std::net::SocketAddr,
        timeout: Duration,
    ) -> http::Request {
        let value = |name: &String| values.get(name).map(String::as_str).unwrap_or_default();
        let target: String = request
            .path
            .0
            .iter()
            .map(|part| match part {
                Part::Lit(text) => text.clone(),
                Part::Var(name) => http::encode(value(name)),
            })
            .collect();
        let mut headers: Vec<(String, String)> = request
            .headers
            .iter()
            .map(|(name, text)| (name.clone(), http::header_value(&render(text, values))))
            .collect();

        let (body, kind) = match &request.body {
            None => (None, ""),
            Some(Body::Text(text)) => (
                Some(render(text, values).into_bytes()),
                "text/plain; charset=utf-8",
            ),
            Some(Body::Json(fields)) => {
                let members: Vec<String> = fields
                    .iter()
                    .map(|(name, field)| {
                        let shown = match field {
                            Field::Text(text) => json_string(&render(text, values)),
                            Field::Number(written) => json_number(written),
                            Field::Bool(flag) => flag.to_string(),
                            Field::Null => "null".to_string(),
                            Field::Given(given) => self.given_as_json(given, values).to_string(),
                        };
                        format!("{}: {shown}", json_string(name))
                    })
                    .collect();
                (
                    Some(format!("{{{}}}", members.join(", ")).into_bytes()),
                    "application/json",
                )
            }
        };
        let has_kind = headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        if body.is_some() && !has_kind {
            headers.push(("Content-Type".to_string(), kind.to_string()));
        }

        http::Request {
            addr,
            method: request.method.clone(),
            target,
            headers,
            body,
            timeout,
        }
    }

    /// A placeholder outside quotes: a number if it was generated as a whole
    /// number, text otherwise.
    fn given_as_json(&self, name: &str, values: &HashMap<String, String>) -> serde_json::Value {
        let text = values.get(name).cloned().unwrap_or_default();
        let is_whole_number = self
            .check
            .givens
            .iter()
            .any(|given| given.name == name && matches!(given.kind, GivenKind::Int { .. }));
        match text.parse::<i64>() {
            Ok(number) if is_whole_number => serde_json::Value::from(number),
            _ => serde_json::Value::from(text),
        }
    }

    fn json_value(&self, value: &JsonLit, values: &HashMap<String, String>) -> serde_json::Value {
        match value {
            JsonLit::Str(text) => serde_json::Value::from(render(text, values)),
            JsonLit::Num(number) => serde_json::Value::from(*number),
            JsonLit::Bool(flag) => serde_json::Value::from(*flag),
            JsonLit::Null => serde_json::Value::Null,
            JsonLit::Given(name) => self.given_as_json(name, values),
        }
    }

    // ------------------------------------------------------------- shared

    /// The value of every placeholder for one run.
    fn values(&self, given: &[(String, String)], work: &Path) -> HashMap<String, String> {
        let mut values: HashMap<String, String> = given.iter().cloned().collect();
        values.extend(self.secrets.iter().cloned());
        values.insert("root".to_string(), self.root.to_string_lossy().into_owned());
        values.insert("work".to_string(), work.to_string_lossy().into_owned());
        values
    }

    fn launch_for(
        &self,
        command: &[Template],
        values: &HashMap<String, String>,
        work: &Path,
    ) -> Launch {
        let check = self.check;
        let mut words = command.iter().map(|word| render(word, values));
        let program = words.next().expect("the parser rejects an empty command");
        // `./app` means the app in the project, wherever the run happens.
        let program = if program.contains('/') && Path::new(&program).is_relative() {
            self.root.join(&program).to_string_lossy().into_owned()
        } else {
            program
        };

        let work_text = work.to_string_lossy().into_owned();
        let mut env: Vec<(String, String)> = Vec::new();
        let mut set = |name: &str, value: String| {
            env.retain(|(existing, _)| existing != name);
            env.push((name.to_string(), value));
        };
        if let Ok(path) = std::env::var("PATH") {
            set("PATH", path);
        }
        set("HOME", work_text.clone());
        set("TMPDIR", work_text);
        for name in &check.pass_env {
            if let Ok(value) = std::env::var(name) {
                set(name, value);
            }
        }
        for (name, canary) in &self.secrets {
            set(name, canary.clone());
        }
        for (name, value) in &check.env {
            set(name, render(value, values));
        }

        Launch {
            program,
            args: words.collect(),
            stdin: check
                .stdin
                .as_ref()
                .map(|t| render(t, values).into_bytes())
                .unwrap_or_default(),
            env,
            cwd: if check.in_project {
                self.root.to_path_buf()
            } else {
                work.to_path_buf()
            },
            timeout: Duration::from_millis(check.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)),
        }
    }

    /// Returns why the expectation is broken, or `None` when it holds.
    fn judge(
        &self,
        index: usize,
        expect: &Expect,
        seen: &Seen,
        values: &HashMap<String, String>,
        memory: &mut CaseMemory,
    ) -> Option<String> {
        let (subject, matcher) = match (&expect.kind, seen) {
            (ExpectKind::Exit(code), Seen::Program { outcome, .. }) => {
                let holds = outcome.exit == Exit::Code(*code);
                if holds != expect.negated {
                    return None;
                }
                return Some(match outcome.exit {
                    Exit::Code(actual) if expect.negated => {
                        format!("exit code was {actual}, which it must not be")
                    }
                    Exit::Code(actual) => {
                        let hint = match text_of(&outcome.stderr) {
                            stderr if stderr.trim().is_empty() => String::new(),
                            stderr => format!("; stderr: {}", quote(&stderr)),
                        };
                        format!("exit code was {actual}, expected {code}{hint}")
                    }
                    Exit::Signal(signal) => {
                        format!(
                            "killed by signal {signal}{}, expected exit code {code}",
                            signal_name(signal)
                        )
                    }
                    Exit::TimedOut => "timed out".to_string(),
                });
            }
            (ExpectKind::NoCrash, Seen::Program { outcome, .. }) => {
                return match outcome.exit {
                    Exit::Signal(signal) => Some(format!(
                        "crashed: killed by signal {signal}{}",
                        signal_name(signal)
                    )),
                    _ => None,
                };
            }
            // A service that died is reported on this line by `one_request`.
            (ExpectKind::NoCrash, Seen::Answer(_)) => return None,
            (ExpectKind::Status(wanted), Seen::Answer(response)) => {
                let (holds, wanted) = match *wanted {
                    StatusIs::Code(code) => (response.status == code, code.to_string()),
                    StatusIs::Class(class) => {
                        (response.status / 100 == class, format!("{class}xx"))
                    }
                };
                if holds != expect.negated {
                    return None;
                }
                let hint = match text_of(&response.body) {
                    body if body.trim().is_empty() => String::new(),
                    body => format!("; body: {}", quote(&body)),
                };
                return Some(if expect.negated {
                    format!("status was {}, which it must not be{hint}", response.status)
                } else {
                    format!("status was {}, expected {wanted}{hint}", response.status)
                });
            }
            (ExpectKind::Text { subject, matcher }, _) => (subject, matcher),
            // The parser keeps the lines for a program and for a request apart.
            _ => return None,
        };

        let (mut name, mut bytes) = match (subject, seen) {
            (Subject::Stdout, Seen::Program { outcome, .. }) => {
                ("stdout".to_string(), outcome.stdout.clone())
            }
            (Subject::Stderr, Seen::Program { outcome, .. }) => {
                ("stderr".to_string(), outcome.stderr.clone())
            }
            (Subject::Output, Seen::Program { outcome, .. }) => (
                "output".to_string(),
                [outcome.stdout.as_slice(), outcome.stderr.as_slice()].concat(),
            ),
            (Subject::File(path), Seen::Program { cwd, .. }) => {
                let relative = render(path, values);
                let name = format!("file {relative}");
                let full = cwd.join(&relative);
                if let Matcher::Exists = matcher {
                    return match (full.exists(), expect.negated) {
                        (true, false) | (false, true) => None,
                        (false, false) => Some(format!("{name} does not exist")),
                        (true, true) => Some(format!("{name} exists, but it must not")),
                    };
                }
                match std::fs::read(&full) {
                    Ok(bytes) => (name, bytes),
                    Err(_) => return Some(format!("{name} does not exist")),
                }
            }
            (Subject::Body, Seen::Answer(response)) => ("body".to_string(), response.body.clone()),
            (Subject::Header(header), Seen::Answer(response)) => match response.header(header) {
                // Nothing can be wrong with a header that must not hold
                // something and is not there at all.
                None if expect.negated => return None,
                None => return Some(format!("there is no {header} header")),
                Some(value) => {
                    if let Matcher::Exists = matcher {
                        return expect.negated.then(|| {
                            format!(
                                "there is a {header} header, which there must not be; it was {}",
                                quote(&value)
                            )
                        });
                    }
                    (format!("header {header}"), value.into_bytes())
                }
            },
            _ => return None,
        };

        // A matcher on one value inside JSON first narrows the text to it.
        let mut matcher = matcher;
        if let Matcher::JsonAt { path, then } = matcher {
            let text = text_of(&bytes);
            let Ok(document) = serde_json::from_str::<serde_json::Value>(&text) else {
                return Some(format!("{name} is not valid JSON; it was {}", quote(&text)));
            };
            match json_at(&document, path) {
                None if expect.negated => return None,
                None => return Some(format!("{name} has no value at {path}")),
                Some(found) => {
                    if let Matcher::Exists = then.as_ref() {
                        return expect.negated.then(|| {
                            format!(
                                "{name} has {found} at {path}, but there must be no value there"
                            )
                        });
                    }
                    bytes = match found {
                        serde_json::Value::String(text) => text.clone().into_bytes(),
                        other => other.to_string().into_bytes(),
                    };
                    name = format!("{name} at {path}");
                    matcher = then.as_ref();
                }
            }
        }
        let actual = text_of(&bytes);

        // Each arm gives: does it hold, what to say if it should have, and
        // what to say if it should not have.
        let (holds, unmet, unwanted) = match matcher {
            Matcher::Is(expected) => {
                let expected = render(expected, values);
                (
                    without_final_line_breaks(&actual) == without_final_line_breaks(&expected),
                    format!(
                        "{name} was {}, expected {}",
                        quote(&actual),
                        quote(&expected)
                    ),
                    format!("{name} was {}, which it must not be", quote(&actual)),
                )
            }
            Matcher::Contains(expected) => {
                let expected = render(expected, values);
                (
                    actual.contains(&expected),
                    format!(
                        "{name} does not contain {}; it was {}",
                        quote(&expected),
                        quote(&actual)
                    ),
                    format!("{name} contains {}, which it must not", quote(&expected)),
                )
            }
            // Like "is", a pattern is tried without the final line breaks,
            // so that /^ok$/ matches a program that prints "ok" and a newline.
            Matcher::Matches(source) => (
                self.regexes[&index].is_match(without_final_line_breaks(&actual)),
                format!(
                    "{name} does not match /{source}/; it was {}",
                    quote(&actual)
                ),
                format!(
                    "{name} matches /{source}/, which it must not; it was {}",
                    quote(&actual)
                ),
            ),
            Matcher::Empty => (
                bytes.is_empty(),
                format!("{name} is not empty; it was {}", quote(&actual)),
                format!("{name} is empty, but it must not be"),
            ),
            Matcher::SameAs(command) => {
                let reference = memory
                    .references
                    .entry(index)
                    .or_insert_with(|| self.reference_output(command, values))
                    .clone();
                match reference {
                    Err(problem) => return Some(problem),
                    Ok(reference) => (
                        without_final_line_breaks(&actual) == without_final_line_breaks(&reference),
                        format!(
                            "{name} was {}, but the reference printed {}",
                            quote(&actual),
                            quote(&reference)
                        ),
                        format!(
                            "{name} was {}, the same as the reference, which it must not be",
                            quote(&actual)
                        ),
                    ),
                }
            }
            Matcher::Stable => {
                let first = memory
                    .first_outputs
                    .entry(index)
                    .or_insert_with(|| bytes.clone());
                (
                    *first == bytes,
                    format!(
                        "{name} changed between runs of the same input: first {}, then {}",
                        quote(&text_of(first)),
                        quote(&actual)
                    ),
                    format!("{name} did not change between runs of the same input"),
                )
            }
            Matcher::Json { path, value } => {
                let document: serde_json::Value = match serde_json::from_str(&actual) {
                    Ok(document) => document,
                    Err(_) => {
                        return Some(format!(
                            "{name} is not valid JSON; it was {}",
                            quote(&actual)
                        ));
                    }
                };
                let Some(found) = json_at(&document, path) else {
                    return Some(format!("{name} has no value at {path}"));
                };
                let expected = self.json_value(value, values);
                let same = match (found, &expected) {
                    (serde_json::Value::Number(a), serde_json::Value::Number(b)) => {
                        a.as_f64() == b.as_f64()
                    }
                    (a, b) => a == b,
                };
                (
                    same,
                    format!("{name} has {found} at {path}, expected {expected}"),
                    format!("{name} has {found} at {path}, which it must not"),
                )
            }
            Matcher::JsonAt { .. } | Matcher::Exists => {
                unreachable!("the parser allows these only where they are handled above")
            }
        };

        match (holds, expect.negated) {
            (true, false) | (false, true) => None,
            (false, false) => Some(unmet),
            (true, true) => Some(unwanted),
        }
    }

    /// Runs a reference command with the same input and returns its stdout.
    fn reference_output(
        &self,
        command: &[Template],
        values: &HashMap<String, String>,
    ) -> Result<String, String> {
        let work = WorkFolder::create()
            .map_err(|problem| format!("could not make a work folder: {problem}"))?;
        let mut values = values.clone();
        values.insert(
            "work".to_string(),
            work.path().to_string_lossy().into_owned(),
        );
        let launch = self.launch_for(command, &values, work.path());
        match exec::launch(&launch) {
            Err(problem) => Err(format!("the reference could not run: {problem}")),
            Ok(outcome) if outcome.exit == Exit::TimedOut => {
                Err("the reference timed out".to_string())
            }
            Ok(outcome) => Ok(text_of(&outcome.stdout)),
        }
    }

    fn judge_budgets(&mut self, runs: usize) {
        let stats = time_stats(&self.times_ms);
        let measured = self.times_ms.len();
        let over = if measured == 1 {
            "1 run".to_string()
        } else {
            format!("{measured} runs")
        };
        let nothing = match self.check.request {
            Some(_) => "no request was answered",
            None => "no run finished",
        };
        for (index, budget) in self.check.budgets.iter().enumerate() {
            // A budget on the worst run can say which input that run had.
            let culprit = match budget.kind {
                BudgetKind::Time {
                    stat: Stat::Max, ..
                } => self.slowest.as_ref().map(|(_, given)| given.clone()),
                BudgetKind::Time { .. } => None,
                BudgetKind::Memory { .. } => {
                    self.hungriest.as_ref().map(|(_, given)| given.clone())
                }
            };
            let broken = match budget.kind {
                BudgetKind::Time { stat, under_ms } => match stats {
                    None => Some(format!(
                        "{nothing} out of {runs}, so there is no time to compare with the budget"
                    )),
                    Some(stats) => {
                        let (label, value) = match stat {
                            Stat::Max => ("slowest", stats.max),
                            Stat::Median => ("median", stats.median),
                            Stat::P95 => ("p95", stats.p95),
                            Stat::P99 => ("p99", stats.p99),
                        };
                        (value >= under_ms).then(|| {
                            format!(
                                "time ({label} of {over}) was {}; the budget is under {}",
                                time_text(value),
                                time_text(under_ms)
                            )
                        })
                    }
                },
                BudgetKind::Memory { under_bytes } => match self.peak_memory_bytes {
                    None => Some(format!(
                        "{nothing} out of {runs}, so there is no memory use to compare with the budget"
                    )),
                    Some(peak) => (peak >= under_bytes).then(|| {
                        format!(
                            "memory peaked at {}; the budget is under {}",
                            bytes_text(peak),
                            bytes_text(under_bytes)
                        )
                    }),
                },
            };
            if let Some(message) = broken {
                self.tally.push((
                    format!("budget {index}"),
                    Failure {
                        line: budget.line,
                        message,
                        inputs: culprit.unwrap_or_default(),
                        count: None,
                    },
                ));
            }
        }
    }
}

// ---------------------------------------------------------------- helpers

/// An empty folder that exists for one run and is removed afterwards.
struct WorkFolder(PathBuf);

impl WorkFolder {
    fn create() -> std::io::Result<WorkFolder> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // The last part cannot be guessed, so nobody else on the machine
        // can take the name first and make every run fail.
        let name = format!(
            "snaglist-work-{}-{}-{:08x}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst),
            inputs::fresh_seed() as u32
        );
        let path = std::env::temp_dir().join(name);
        // `create` fails if something is already there, so nothing planted
        // under this name is ever used.
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(WorkFolder(path.canonicalize()?))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn render(template: &Template, values: &HashMap<String, String>) -> String {
    template
        .0
        .iter()
        .map(|part| match part {
            Part::Lit(text) => text.as_str(),
            Part::Var(name) => values.get(name).map(String::as_str).unwrap_or_default(),
        })
        .collect()
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Follows a path such as `items[0].id` into a JSON document.
fn json_at<'a>(document: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut current = document;
    for segment in path.split('.').filter(|segment| !segment.is_empty()) {
        let (key, indexes) = match segment.find('[') {
            Some(at) => segment.split_at(at),
            None => (segment, ""),
        };
        if !key.is_empty() {
            current = current.get(key)?;
        }
        for index in indexes.split(['[', ']']).filter(|part| !part.is_empty()) {
            current = current.get(index.parse::<usize>().ok()?)?;
        }
    }
    Some(current)
}

/// Text as a JSON string, with everything escaped that has to be.
fn json_string(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// A number as written in a check, in a form JSON accepts.
fn json_number(written: &str) -> String {
    match written.parse::<i64>() {
        Ok(whole) => whole.to_string(),
        Err(_) => serde_json::Value::from(written.parse::<f64>().unwrap_or(0.0)).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Listens, so that it looks ready, then gives up without ever accepting
    /// a connection.
    const GIVES_UP: &str = r#"import os, socket, sys, time
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(16)
time.sleep(0.2)
sys.stderr.write("could not reach the database\n")
sys.stderr.flush()
os._exit(3)
"#;

    // A service that ends between two runs is something only timing can
    // produce from outside, so this test drives a session by hand.
    #[test]
    fn a_service_that_stops_before_answering_anything_is_not_blamed_on_a_request() {
        let root = std::env::temp_dir().join(format!("snaglist-runner-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("gives_up.py"), GIVES_UP).unwrap();
        let suite = crate::parse(
            "serve `python3 {root}/gives_up.py {port}`\ncheck \"c\"\n request GET \"/\"\n expect status 200\n",
        )
        .unwrap();
        let check = &suite.checks[0];
        let request = check.request.as_ref().unwrap();
        let mut session = Session::new(check, &root, Vec::new());

        session.start_service().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let broken = session.one_request(request, &[], &mut CaseMemory::default());

        // The copy that ended while nothing was being asked of it.
        assert_eq!(session.tally.len(), 1, "{:?}", session.tally);
        let (key, idle) = &session.tally[0];
        assert_eq!(key, "died idle");
        assert_eq!(idle.line, 1, "the serve line");
        assert_eq!(
            idle.message,
            "the service stopped before it had answered anything (exit code 3); its last output: \"could not reach the database\""
        );
        assert!(idle.inputs.is_empty(), "{:?}", idle.inputs);

        // The copy started in its place, which ended with the request waiting.
        assert_eq!(broken.len(), 1, "{broken:?}");
        assert_eq!(broken[0].1, 3, "the request line");
        assert_eq!(
            broken[0].2,
            "the service stopped while handling this request (exit code 3), before it had ever answered one; its last output: \"could not reach the database\""
        );

        drop(session);
        let _ = std::fs::remove_dir_all(&root);
    }
}
