//! Turns the text of a `.snag` file into a [`Suite`].
//!
//! The language is line based. A `check "name"` line opens a check and every
//! line up to the next `check` belongs to it. Indentation carries no meaning.

use crate::ast::*;

const TOP_LEVEL_WORDS: &[&str] = &["suite", "seal", "serve", "check"];
const CHECK_WORDS: &[&str] = &[
    "given", "cases", "secret", "env", "pass", "in", "stdin", "run", "request", "header", "json",
    "body", "timeout", "repeat", "expect", "budget",
];
const BUILT_IN_PLACEHOLDERS: &[&str] = &["root", "work"];
/// Has a value on the serve line only, but is never free to be redefined.
const PORT: &str = "port";
const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
/// Headers that say how a request is framed. Snaglist writes them itself.
const FRAMING_HEADERS: &[&str] = &["content-length", "transfer-encoding", "connection"];
const DEFAULT_TEXT_LENGTH: (usize, usize) = (0, 40);
const LONGEST_TEXT: usize = 100_000;
const MOST_REPEATS: u32 = 100_000;

pub fn parse(source: &str) -> Result<Suite, ParseError> {
    let mut suite = Suite {
        name: None,
        sealed_files: Vec::new(),
        serve: None,
        checks: Vec::new(),
    };
    let mut open: Option<Draft> = None;

    for (index, text) in source.lines().enumerate() {
        let line_no = index + 1;
        let tokens = lex(text, line_no)?;
        if tokens.is_empty() {
            continue;
        }
        let mut line = Line {
            tokens,
            pos: 0,
            line_no,
            end_col: text.chars().count() + 1,
        };
        let (word, col) = line.word("a line that starts with a word such as \"check\"")?;

        match word.as_str() {
            "suite" => {
                if open.is_some() || !suite.checks.is_empty() {
                    return Err(err(
                        line_no,
                        col,
                        "the suite line goes before the first check",
                    ));
                }
                if suite.name.is_some() {
                    return Err(err(
                        line_no,
                        col,
                        "a file has one suite line; this is a second one",
                    ));
                }
                suite.name = Some(line.string("the suite's name in quotes")?.0);
            }
            "seal" => {
                suite
                    .sealed_files
                    .push(line.string("a file path in quotes")?.0);
            }
            "serve" => {
                if open.is_some() || !suite.checks.is_empty() {
                    return Err(err(
                        line_no,
                        col,
                        "the serve line goes before the first check",
                    ));
                }
                if suite.serve.is_some() {
                    return Err(err(
                        line_no,
                        col,
                        "a file has one serve line; this is a second one",
                    ));
                }
                suite.serve = Some(serve(&mut line)?);
            }
            "check" => {
                if let Some(draft) = open.take() {
                    suite.checks.push(draft.finish()?);
                }
                let (name, name_col) = line.string("the check's name in quotes")?;
                if let Some(earlier) = suite.checks.iter().find(|c| c.name == name) {
                    return Err(err(
                        line_no,
                        name_col,
                        format!(
                            "a check named \"{name}\" already exists (line {})",
                            earlier.line
                        ),
                    ));
                }
                open = Some(Draft::new(name, line_no, suite.serve.clone()));
            }
            other if CHECK_WORDS.contains(&other) => match open.as_mut() {
                Some(draft) => draft.line(other, col, &mut line)?,
                None => {
                    return Err(err(
                        line_no,
                        col,
                        format!(
                            "a \"{other}\" line must be inside a check: start one with check \"name\""
                        ),
                    ));
                }
            },
            other => return Err(err(line_no, col, unknown_word(other))),
        }
        line.end()?;
    }

    if let Some(draft) = open.take() {
        suite.checks.push(draft.finish()?);
    }
    if suite.checks.is_empty() {
        return Err(err(
            1,
            1,
            "this file has no checks: add one with check \"name\"",
        ));
    }
    Ok(suite)
}

/// Reads the rest of a serve line: the command, then how long it may take
/// to be ready.
fn serve(line: &mut Line) -> Result<Serve, ParseError> {
    let line_no = line.line_no;
    let (text, col) = line.command()?;
    let words = split_command(&text).map_err(|problem| err(line_no, col, problem))?;
    let mut command = Vec::new();
    for word in &words {
        let template = parse_template(word).map_err(|problem| err(line_no, col, problem))?;
        if let Some(name) = template
            .vars()
            .find(|name| !BUILT_IN_PLACEHOLDERS.contains(name) && *name != PORT)
        {
            return Err(err(
                line_no,
                col,
                format!(
                    "{{{name}}} is not defined here: a serve line can use {{root}}, {{work}} and {{port}}"
                ),
            ));
        }
        command.push(template);
    }

    let mut ready_within_ms = None;
    if line.take_word("ready") {
        line.keyword("within")?;
        let (ms, ms_col) = duration_ms(line)?;
        if ms < 1.0 {
            return Err(err(
                line_no,
                ms_col,
                "the service needs at least 1 ms to be ready",
            ));
        }
        ready_within_ms = Some(ms.round() as u64);
    }
    Ok(Serve {
        line: line_no,
        command,
        ready_within_ms,
    })
}

fn err(line: usize, col: usize, message: impl Into<String>) -> ParseError {
    ParseError {
        line,
        col,
        message: message.into(),
    }
}

fn unknown_word(word: &str) -> String {
    let known = TOP_LEVEL_WORDS.iter().chain(CHECK_WORDS.iter());
    let closest = known
        .map(|k| (edit_distance(word, k), *k))
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance);
    match closest {
        Some((_, k)) => format!("I don't know the line \"{word}\": did you mean \"{k}\"?"),
        None => format!(
            "I don't know the line \"{word}\". A line starts with one of: {}, {}",
            TOP_LEVEL_WORDS.join(", "),
            CHECK_WORDS.join(", ")
        ),
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut diagonal = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let above = row[j];
            let substitution = diagonal + usize::from(a[i - 1] != b[j - 1]);
            row[j] = substitution.min(above + 1).min(row[j - 1] + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

// ---------------------------------------------------------------- tokens

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Cmd(String),
    Regex(String),
    Num(String),
    /// A placeholder outside quotes, such as `{price}`.
    Var(String),
    Colon,
    Comma,
    Equals,
    DotDot,
}

impl Tok {
    fn describe(&self) -> String {
        match self {
            Tok::Word(w) => format!("\"{w}\""),
            Tok::Str(_) => "a quoted text".to_string(),
            Tok::Cmd(_) => "a command in backticks".to_string(),
            Tok::Regex(_) => "a regular expression".to_string(),
            Tok::Num(n) => format!("the number {n}"),
            Tok::Var(name) => format!("the placeholder {{{name}}}"),
            Tok::Colon => "\":\"".to_string(),
            Tok::Comma => "\",\"".to_string(),
            Tok::Equals => "\"=\"".to_string(),
            Tok::DotDot => "\"..\"".to_string(),
        }
    }
}

fn lex(text: &str, line_no: usize) -> Result<Vec<(Tok, usize)>, ParseError> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        let col = i + 1;
        if c.is_whitespace() {
            i += 1;
        } else if c == '#' {
            break;
        } else if c == '"' {
            let (value, next) = lex_string(&chars, i, line_no)?;
            tokens.push((Tok::Str(value), col));
            i = next;
        } else if c == '`' {
            let close = chars[i + 1..]
                .iter()
                .position(|&x| x == '`')
                .ok_or_else(|| {
                    err(
                        line_no,
                        col,
                        "this command is never closed: it needs a second ` on the same line",
                    )
                })?;
            tokens.push((Tok::Cmd(chars[i + 1..i + 1 + close].iter().collect()), col));
            i += close + 2;
        } else if c == '/' {
            let (value, next) = lex_regex(&chars, i, line_no)?;
            tokens.push((Tok::Regex(value), col));
            i = next;
        } else if c.is_ascii_digit()
            || (c == '-' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let decimal =
                chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit());
            if decimal {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            tokens.push((Tok::Num(chars[start..i].iter().collect()), col));
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push((Tok::Word(chars[start..i].iter().collect()), col));
        } else if c == '{' {
            let close = chars[i + 1..].iter().position(|&x| x == '}');
            let name: String = match close {
                Some(close) => chars[i + 1..i + 1 + close].iter().collect(),
                None => String::new(),
            };
            if name.is_empty() || !name.chars().all(|x| x.is_alphanumeric() || x == '_') {
                return Err(err(
                    line_no,
                    col,
                    "a { here starts a placeholder such as {name}",
                ));
            }
            i += name.chars().count() + 2;
            tokens.push((Tok::Var(name), col));
        } else if c == ':' {
            tokens.push((Tok::Colon, col));
            i += 1;
        } else if c == ',' {
            tokens.push((Tok::Comma, col));
            i += 1;
        } else if c == '=' {
            tokens.push((Tok::Equals, col));
            i += 1;
        } else if c == '.' && chars.get(i + 1) == Some(&'.') {
            tokens.push((Tok::DotDot, col));
            i += 2;
        } else {
            return Err(err(
                line_no,
                col,
                format!("I don't know what \"{c}\" means here"),
            ));
        }
    }
    Ok(tokens)
}

fn lex_string(chars: &[char], open: usize, line_no: usize) -> Result<(String, usize), ParseError> {
    let mut value = String::new();
    let mut i = open + 1;
    loop {
        match chars.get(i) {
            None => {
                return Err(err(
                    line_no,
                    open + 1,
                    "this text is never closed: it needs a second \" on the same line",
                ));
            }
            Some('"') => return Ok((value, i + 1)),
            Some('\\') => {
                let escaped = match chars.get(i + 1) {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('r') => '\r',
                    Some('\\') => '\\',
                    Some('"') => '"',
                    Some(other) => {
                        return Err(err(
                            line_no,
                            i + 1,
                            format!(
                                "\\{other} is not an escape I know: use \\n, \\t, \\r, \\\\ or \\\""
                            ),
                        ));
                    }
                    None => {
                        return Err(err(
                            line_no,
                            open + 1,
                            "this text is never closed: it needs a second \" on the same line",
                        ));
                    }
                };
                value.push(escaped);
                i += 2;
            }
            Some(&c) => {
                value.push(c);
                i += 1;
            }
        }
    }
}

fn lex_regex(chars: &[char], open: usize, line_no: usize) -> Result<(String, usize), ParseError> {
    let mut value = String::new();
    let mut i = open + 1;
    loop {
        match chars.get(i) {
            None => {
                return Err(err(
                    line_no,
                    open + 1,
                    "this regular expression is never closed: it needs a second / on the same line",
                ));
            }
            Some('/') => return Ok((value, i + 1)),
            Some('\\') if chars.get(i + 1) == Some(&'/') => {
                value.push('/');
                i += 2;
            }
            Some('\\') if chars.get(i + 1).is_some() => {
                value.push('\\');
                value.push(chars[i + 1]);
                i += 2;
            }
            Some(&c) => {
                value.push(c);
                i += 1;
            }
        }
    }
}

// ---------------------------------------------------------------- one line

struct Line {
    tokens: Vec<(Tok, usize)>,
    pos: usize,
    line_no: usize,
    end_col: usize,
}

impl Line {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|(tok, _)| tok)
    }

    fn col(&self) -> usize {
        self.tokens
            .get(self.pos)
            .map(|(_, col)| *col)
            .unwrap_or(self.end_col)
    }

    fn fail<T>(&self, wanted: &str) -> Result<T, ParseError> {
        let found = match self.peek() {
            Some(tok) => format!("found {}", tok.describe()),
            None => "the line ends".to_string(),
        };
        Err(err(
            self.line_no,
            self.col(),
            format!("I need {wanted} here, but {found}"),
        ))
    }

    fn word(&mut self, wanted: &str) -> Result<(String, usize), ParseError> {
        let col = self.col();
        match self.peek().cloned() {
            Some(Tok::Word(w)) => {
                self.pos += 1;
                Ok((w, col))
            }
            _ => self.fail(wanted),
        }
    }

    fn string(&mut self, wanted: &str) -> Result<(String, usize), ParseError> {
        let col = self.col();
        match self.peek().cloned() {
            Some(Tok::Str(s)) => {
                self.pos += 1;
                Ok((s, col))
            }
            _ => self.fail(wanted),
        }
    }

    fn command(&mut self) -> Result<(String, usize), ParseError> {
        let col = self.col();
        match self.peek().cloned() {
            Some(Tok::Cmd(c)) => {
                self.pos += 1;
                Ok((c, col))
            }
            _ => self.fail("a command in backticks, such as `./app --flag`"),
        }
    }

    fn number(&mut self, wanted: &str) -> Result<(String, usize), ParseError> {
        let col = self.col();
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok((n, col))
            }
            _ => self.fail(wanted),
        }
    }

    fn whole<T: std::str::FromStr>(&mut self, wanted: &str) -> Result<(T, usize), ParseError> {
        let (text, col) = self.number(wanted)?;
        match text.parse::<T>() {
            Ok(value) => Ok((value, col)),
            Err(_) => Err(err(
                self.line_no,
                col,
                format!("I need {wanted} here, but found the number {text}"),
            )),
        }
    }

    /// Consumes the next token if it is this word.
    fn take_word(&mut self, word: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Word(w)) if w == word) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn keyword(&mut self, word: &str) -> Result<(), ParseError> {
        if self.take_word(word) {
            Ok(())
        } else {
            self.fail(&format!("the word \"{word}\""))
        }
    }

    fn punctuation(&mut self, tok: Tok) -> Result<(), ParseError> {
        if self.peek() == Some(&tok) {
            self.pos += 1;
            Ok(())
        } else {
            self.fail(&tok.describe())
        }
    }

    fn end(&self) -> Result<(), ParseError> {
        match self.peek() {
            None => Ok(()),
            Some(tok) => Err(err(
                self.line_no,
                self.col(),
                format!(
                    "I expected the line to end here, but found {}",
                    tok.describe()
                ),
            )),
        }
    }
}

// ---------------------------------------------------------------- one check

/// A check while its lines are still being read.
struct Draft {
    check: Check,
    /// The file's serve line, if it has one.
    serve: Option<Serve>,
    run_seen: bool,
    run_line: usize,
    /// Headers and the body are kept here until the check ends, because
    /// they may be written before the request line.
    headers: Vec<(String, Template)>,
    body: Option<Body>,
    /// Lines that only make sense for a program, and those that only make
    /// sense for a request: where each is, and what to call it.
    for_a_program: Vec<Misfit>,
    for_a_request: Vec<Misfit>,
    cases_line: Option<usize>,
    /// Every placeholder used, with where, so it can be checked once all
    /// `given` and `secret` lines are known.
    used: Vec<(String, usize, usize)>,
    stable_lines: Vec<(usize, usize)>,
}

/// A line that may turn out not to fit the kind of check it is in.
struct Misfit {
    line: usize,
    col: usize,
    word: &'static str,
    /// True for a line of its own, false for the subject of an expect line.
    whole_line: bool,
}

impl Draft {
    fn new(name: String, line: usize, serve: Option<Serve>) -> Draft {
        Draft {
            check: Check {
                name,
                line,
                givens: Vec::new(),
                cases: None,
                secrets: Vec::new(),
                env: Vec::new(),
                pass_env: Vec::new(),
                in_project: false,
                stdin: None,
                run: Vec::new(),
                request: None,
                service: None,
                timeout_ms: None,
                repeat: 1,
                expects: Vec::new(),
                budgets: Vec::new(),
            },
            serve,
            run_seen: false,
            run_line: 0,
            headers: Vec::new(),
            body: None,
            for_a_program: Vec::new(),
            for_a_request: Vec::new(),
            cases_line: None,
            used: Vec::new(),
            stable_lines: Vec::new(),
        }
    }

    fn line(&mut self, word: &str, col: usize, line: &mut Line) -> Result<(), ParseError> {
        let line_no = line.line_no;
        match word {
            "given" => self.given(line)?,
            "cases" => {
                let (count, count_col) = line.whole::<u32>("a whole number of cases")?;
                if count == 0 {
                    return Err(err(line_no, count_col, "cases needs to be 1 or more"));
                }
                self.check.cases = Some(count);
                self.cases_line = Some(line_no);
            }
            "secret" => {
                let (name, name_col) = line.word("a name for the secret, such as API_KEY")?;
                self.declare(&name, line_no, name_col)?;
                self.check.secrets.push(name);
            }
            "env" => {
                let (name, _) = line.word("the variable's name")?;
                line.punctuation(Tok::Equals)?;
                let (value, value_col) = line.string("the variable's value in quotes")?;
                let value = self.template(&value, line_no, value_col)?;
                self.check.env.push((name, value));
            }
            "pass" => {
                line.keyword("env")?;
                let (name, _) = line.word("the name of the variable to pass through")?;
                self.check.pass_env.push(name);
            }
            "in" => {
                line.keyword("project")?;
                self.check.in_project = true;
            }
            "stdin" => {
                self.for_a_program.push(Misfit {
                    line: line_no,
                    col,
                    word: "stdin",
                    whole_line: true,
                });
                let (value, value_col) = line.string("the input text in quotes")?;
                self.check.stdin = Some(self.template(&value, line_no, value_col)?);
            }
            "run" => {
                if self.run_seen {
                    return Err(err(
                        line_no,
                        col,
                        "a check has exactly one run line; this is a second one",
                    ));
                }
                if let Some(request) = &self.check.request {
                    return Err(err(
                        line_no,
                        col,
                        format!(
                            "this check already makes a request (line {}); a check runs a command or makes a request, not both",
                            request.line
                        ),
                    ));
                }
                self.run_seen = true;
                self.run_line = line_no;
                self.check.run = self.command(line)?;
            }
            "request" => self.request(col, line)?,
            "header" => {
                let (name, name_col) = line.string("the header's name in quotes")?;
                let is_token = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c));
                if !is_token {
                    return Err(err(
                        line_no,
                        name_col,
                        format!(
                            "{} is not a header name: a name is letters, digits and hyphens with no spaces",
                            quoted(&name)
                        ),
                    ));
                }
                if FRAMING_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                    return Err(err(
                        line_no,
                        name_col,
                        format!("snaglist sets the {name} header itself"),
                    ));
                }
                line.punctuation(Tok::Equals)?;
                let (value, value_col) = line.string("the header's value in quotes")?;
                let value = self.template(&value, line_no, value_col)?;
                if literal_text(&value).any(|c| c == '\r' || c == '\n') {
                    return Err(err(
                        line_no,
                        value_col,
                        "a header's value can't hold a line break",
                    ));
                }
                self.headers.push((name, value));
                self.for_a_request.push(Misfit {
                    line: line_no,
                    col,
                    word: "header",
                    whole_line: true,
                });
            }
            "json" => {
                let fields = self.json_fields(line)?;
                self.set_body(Body::Json(fields), "json", line_no, col)?;
            }
            "body" => {
                let (text, text_col) = line.string("the body's text in quotes")?;
                let text = self.template(&text, line_no, text_col)?;
                self.set_body(Body::Text(text), "body", line_no, col)?;
            }
            "timeout" => {
                let (ms, ms_col) = duration_ms(line)?;
                if ms < 1.0 {
                    return Err(err(
                        line_no,
                        ms_col,
                        "the timeout needs to be at least 1 ms",
                    ));
                }
                self.check.timeout_ms = Some(ms.round() as u64);
            }
            "repeat" => {
                let (count, count_col) = line.whole::<u32>("a whole number of repeats")?;
                if count == 0 || count > MOST_REPEATS {
                    return Err(err(
                        line_no,
                        count_col,
                        format!("repeat needs to be between 1 and {MOST_REPEATS}"),
                    ));
                }
                self.check.repeat = count;
            }
            "expect" => self.expect(line)?,
            "budget" => self.budget(line)?,
            _ => unreachable!("the caller only passes words from CHECK_WORDS"),
        }
        Ok(())
    }

    fn request(&mut self, col: usize, line: &mut Line) -> Result<(), ParseError> {
        let line_no = line.line_no;
        if self.run_seen {
            return Err(err(
                line_no,
                col,
                format!(
                    "this check already has a run line (line {}); a check runs a command or makes a request, not both",
                    self.run_line
                ),
            ));
        }
        if self.check.request.is_some() {
            return Err(err(
                line_no,
                col,
                "a check makes one request; this is a second one",
            ));
        }
        if self.serve.is_none() {
            return Err(err(
                line_no,
                col,
                "a request needs a service to talk to: add a serve line before the first check, such as serve `./app --port {port}`",
            ));
        }

        let (method, method_col) = line.word("a method such as GET or POST")?;
        let method = method.to_ascii_uppercase();
        if !METHODS.contains(&method.as_str()) {
            return Err(err(
                line_no,
                method_col,
                format!(
                    "\"{method}\" is not a method I know: use GET, POST, PUT, PATCH, DELETE, HEAD or OPTIONS"
                ),
            ));
        }

        let (path, path_col) = line.string("a path in quotes, such as \"/items\"")?;
        let path = self.template(&path, line_no, path_col)?;
        let starts_with_slash =
            matches!(path.0.first(), Some(Part::Lit(text)) if text.starts_with('/'));
        if !starts_with_slash {
            return Err(err(
                line_no,
                path_col,
                "a request goes to the service started by the serve line, so its path starts with /, such as \"/items\"",
            ));
        }
        if literal_text(&path).any(|c| c == '\r' || c == '\n') {
            return Err(err(line_no, path_col, "a path can't hold a line break"));
        }
        if literal_text(&path).any(|c| c.is_whitespace() || c.is_control()) {
            return Err(err(
                line_no,
                path_col,
                "a path can't hold a space: write %20 in its place",
            ));
        }

        self.check.request = Some(Request {
            line: line_no,
            method,
            path,
            headers: Vec::new(),
            body: None,
        });
        Ok(())
    }

    /// Reads `name = value, name = value` for a JSON body.
    fn json_fields(&mut self, line: &mut Line) -> Result<Vec<(String, Field)>, ParseError> {
        let line_no = line.line_no;
        let mut fields: Vec<(String, Field)> = Vec::new();
        loop {
            let name_col = line.col();
            let name = match line.peek().cloned() {
                Some(Tok::Word(name)) | Some(Tok::Str(name)) => {
                    line.pos += 1;
                    name
                }
                _ => return line.fail("a field name, such as price"),
            };
            if fields.iter().any(|(existing, _)| *existing == name) {
                return Err(err(
                    line_no,
                    name_col,
                    format!("the field {} is already set on this line", quoted(&name)),
                ));
            }
            line.punctuation(Tok::Equals)?;

            let value_col = line.col();
            let value = match line.peek().cloned() {
                Some(Tok::Str(text)) => Field::Text(self.template(&text, line_no, value_col)?),
                Some(Tok::Num(number)) => Field::Number(number),
                Some(Tok::Word(word)) if word == "true" => Field::Bool(true),
                Some(Tok::Word(word)) if word == "false" => Field::Bool(false),
                Some(Tok::Word(word)) if word == "null" => Field::Null,
                Some(Tok::Var(name)) => {
                    self.used.push((name.clone(), line_no, value_col));
                    Field::Given(name)
                }
                _ => {
                    return line.fail(
                        "a value: quoted text, a number, true, false, null or a placeholder such as {price}",
                    );
                }
            };
            line.pos += 1;
            fields.push((name, value));

            if line.peek() == Some(&Tok::Comma) {
                line.pos += 1;
            } else {
                return Ok(fields);
            }
        }
    }

    fn set_body(
        &mut self,
        body: Body,
        word: &'static str,
        line_no: usize,
        col: usize,
    ) -> Result<(), ParseError> {
        if self.body.is_some() {
            return Err(err(
                line_no,
                col,
                "a request has one body; this is a second one",
            ));
        }
        self.body = Some(body);
        self.for_a_request.push(Misfit {
            line: line_no,
            col,
            word,
            whole_line: true,
        });
        Ok(())
    }

    fn given(&mut self, line: &mut Line) -> Result<(), ParseError> {
        let line_no = line.line_no;
        let (name, name_col) = line.word("a name for the value, such as n")?;
        self.declare(&name, line_no, name_col)?;
        line.punctuation(Tok::Colon)?;
        let (kind, kind_col) = line.word("a kind of value: int, text, hostile text, or one of")?;
        let kind = match kind.as_str() {
            "int" => {
                let (min, min_col) = line.whole::<i64>("the smallest number")?;
                line.punctuation(Tok::DotDot)?;
                let (max, _) = line.whole::<i64>("the largest number")?;
                if min > max {
                    return Err(err(
                        line_no,
                        min_col,
                        format!(
                            "the range {min}..{max} is backwards: the smaller number goes first"
                        ),
                    ));
                }
                GivenKind::Int { min, max }
            }
            "text" => {
                if matches!(line.peek(), Some(Tok::Num(_))) {
                    let (min_len, min_col) = line.whole::<usize>("the shortest length")?;
                    line.punctuation(Tok::DotDot)?;
                    let (max_len, _) = line.whole::<usize>("the longest length")?;
                    if min_len > max_len {
                        return Err(err(
                            line_no,
                            min_col,
                            format!(
                                "the range {min_len}..{max_len} is backwards: the smaller number goes first"
                            ),
                        ));
                    }
                    if max_len > LONGEST_TEXT {
                        return Err(err(
                            line_no,
                            min_col,
                            format!("generated text can be at most {LONGEST_TEXT} long"),
                        ));
                    }
                    GivenKind::Text { min_len, max_len }
                } else {
                    GivenKind::Text {
                        min_len: DEFAULT_TEXT_LENGTH.0,
                        max_len: DEFAULT_TEXT_LENGTH.1,
                    }
                }
            }
            "hostile" => {
                line.keyword("text")?;
                GivenKind::HostileText
            }
            "one" => {
                line.keyword("of")?;
                let mut options = vec![line.string("a choice in quotes")?.0];
                while line.peek() == Some(&Tok::Comma) {
                    line.pos += 1;
                    options.push(line.string("another choice in quotes")?.0);
                }
                GivenKind::OneOf(options)
            }
            other => {
                return Err(err(
                    line_no,
                    kind_col,
                    format!(
                        "\"{other}\" is not a kind of value: use int, text, hostile text, or one of"
                    ),
                ));
            }
        };
        self.check.givens.push(Given { name, kind });
        Ok(())
    }

    fn expect(&mut self, line: &mut Line) -> Result<(), ParseError> {
        let line_no = line.line_no;
        let (what, what_col) = line
            .word("one of: exit, no crash, stdout, stderr, output, file, status, body, header")?;
        let mut program_only = |word: &'static str| {
            self.for_a_program.push(Misfit {
                line: line_no,
                col: what_col,
                word,
                whole_line: false,
            })
        };

        let subject = match what.as_str() {
            "exit" => {
                program_only("exit");
                let negated = line.take_word("not");
                let (code, _) = line.whole::<i32>("an exit code such as 0")?;
                self.check.expects.push(Expect {
                    line: line_no,
                    negated,
                    kind: ExpectKind::Exit(code),
                });
                return Ok(());
            }
            "no" => {
                line.keyword("crash")?;
                self.check.expects.push(Expect {
                    line: line_no,
                    negated: false,
                    kind: ExpectKind::NoCrash,
                });
                return Ok(());
            }
            "status" => {
                self.request_only("status", line_no, what_col, false);
                let negated = line.take_word("not");
                let (number, number_col) = line.whole::<u16>("a status such as 200 or 2xx")?;
                let status = if line.take_word("xx") {
                    if !(1..=5).contains(&number) {
                        return Err(err(
                            line_no,
                            number_col,
                            "a status class is one of 1xx, 2xx, 3xx, 4xx or 5xx",
                        ));
                    }
                    StatusIs::Class(number)
                } else {
                    if !(100..=599).contains(&number) {
                        return Err(err(
                            line_no,
                            number_col,
                            "a status code is a number from 100 to 599",
                        ));
                    }
                    StatusIs::Code(number)
                };
                self.check.expects.push(Expect {
                    line: line_no,
                    negated,
                    kind: ExpectKind::Status(status),
                });
                return Ok(());
            }
            "stdout" => {
                program_only("stdout");
                Subject::Stdout
            }
            "stderr" => {
                program_only("stderr");
                Subject::Stderr
            }
            "output" => {
                program_only("output");
                Subject::Output
            }
            "file" => {
                program_only("file");
                let (path, path_col) = line.string("the file's path in quotes")?;
                Subject::File(self.template(&path, line_no, path_col)?)
            }
            "body" => {
                self.request_only("body", line_no, what_col, false);
                Subject::Body
            }
            "header" => {
                self.request_only("header", line_no, what_col, false);
                Subject::Header(line.string("the header's name in quotes")?.0)
            }
            other => {
                return Err(err(
                    line_no,
                    what_col,
                    format!(
                        "I can't expect anything of \"{other}\": use exit, no crash, stdout, stderr, output or file for a program, and status, body or header for a request"
                    ),
                ));
            }
        };

        let mut negated = line.take_word("not");
        let (word, word_col) = line.word("one of: is, contains, matches, json, exists")?;
        let matcher = if word == "json" {
            let (path, _) = line.string("a path in quotes, such as \"items[0].id\"")?;
            is_not(line, &mut negated)?;
            let (next, next_col) = line.word("one of: is, contains, matches, exists")?;
            if next == "is" {
                is_not(line, &mut negated)?;
                match self.json_value(line)? {
                    Some(value) => Matcher::Json { path, value },
                    None => Matcher::JsonAt {
                        path,
                        then: Box::new(self.after_is(line, word_col)?),
                    },
                }
            } else {
                Matcher::JsonAt {
                    path,
                    then: Box::new(self.plain_matcher(&next, next_col, line, &mut negated)?),
                }
            }
        } else {
            self.plain_matcher(&word, word_col, line, &mut negated)?
        };

        let can_exist = matches!(subject, Subject::File(_) | Subject::Header(_));
        if matches!(matcher, Matcher::Exists) && !can_exist {
            return Err(err(
                line_no,
                word_col,
                "\"exists\" applies to a file, a header or a JSON value, for example: expect file \"out.txt\" exists",
            ));
        }
        if matches!(subject, Subject::File(_))
            && matches!(matcher, Matcher::SameAs(_) | Matcher::Stable)
        {
            return Err(err(
                line_no,
                word_col,
                "\"is same as\" and \"is stable\" apply to stdout, stderr or output, not to a file",
            ));
        }

        self.check.expects.push(Expect {
            line: line_no,
            negated,
            kind: ExpectKind::Text { subject, matcher },
        });
        Ok(())
    }

    fn request_only(&mut self, word: &'static str, line: usize, col: usize, whole_line: bool) {
        self.for_a_request.push(Misfit {
            line,
            col,
            word,
            whole_line,
        });
    }

    /// Reads a matcher that starts with the word already taken from the line.
    fn plain_matcher(
        &mut self,
        word: &str,
        word_col: usize,
        line: &mut Line,
        negated: &mut bool,
    ) -> Result<Matcher, ParseError> {
        let line_no = line.line_no;
        Ok(match word {
            "is" => {
                is_not(line, negated)?;
                self.after_is(line, word_col)?
            }
            "contains" => {
                let (text, text_col) = line.string("the text to look for, in quotes")?;
                Matcher::Contains(self.template(&text, line_no, text_col)?)
            }
            "matches" => {
                let col = line.col();
                match line.peek().cloned() {
                    Some(Tok::Regex(source)) => {
                        line.pos += 1;
                        if let Err(problem) = regex::Regex::new(&source) {
                            let reason = problem
                                .to_string()
                                .lines()
                                .last()
                                .unwrap_or_default()
                                .to_string();
                            return Err(err(
                                line_no,
                                col,
                                format!("this regular expression does not compile: {reason}"),
                            ));
                        }
                        Matcher::Matches(source)
                    }
                    _ => return line.fail("a regular expression between slashes, such as /^ok$/"),
                }
            }
            "exists" => Matcher::Exists,
            other => {
                return Err(err(
                    line_no,
                    word_col,
                    format!(
                        "\"{other}\" is not something I can check: use is, contains, matches, json or exists"
                    ),
                ));
            }
        })
    }

    /// Reads what follows "is": empty, stable, same as a command, or a text.
    fn after_is(&mut self, line: &mut Line, is_col: usize) -> Result<Matcher, ParseError> {
        let line_no = line.line_no;
        Ok(if line.take_word("empty") {
            Matcher::Empty
        } else if line.take_word("stable") {
            self.stable_lines.push((line_no, is_col));
            Matcher::Stable
        } else if line.take_word("same") {
            line.keyword("as")?;
            Matcher::SameAs(self.command(line)?)
        } else {
            let (text, text_col) =
                line.string("a quoted text, or one of: empty, stable, same as `command`")?;
            Matcher::Is(self.template(&text, line_no, text_col)?)
        })
    }

    /// Reads the value a JSON path is compared with, when the next thing on
    /// the line is one. `None` leaves the line untouched.
    fn json_value(&mut self, line: &mut Line) -> Result<Option<JsonLit>, ParseError> {
        let line_no = line.line_no;
        let col = line.col();
        let value = match line.peek().cloned() {
            Some(Tok::Str(text)) => JsonLit::Str(self.template(&text, line_no, col)?),
            Some(Tok::Num(number)) => JsonLit::Num(
                number
                    .parse()
                    .expect("the lexer only produces valid numbers"),
            ),
            Some(Tok::Word(word)) if word == "true" => JsonLit::Bool(true),
            Some(Tok::Word(word)) if word == "false" => JsonLit::Bool(false),
            Some(Tok::Word(word)) if word == "null" => JsonLit::Null,
            Some(Tok::Var(name)) => {
                self.used.push((name.clone(), line_no, col));
                JsonLit::Given(name)
            }
            Some(Tok::Word(word)) if ["empty", "stable", "same"].contains(&word.as_str()) => {
                return Ok(None);
            }
            _ => {
                return line.fail(
                    "a value: quoted text, a number, true, false, null, a placeholder such as {price}, or same as `command`",
                );
            }
        };
        line.pos += 1;
        Ok(Some(value))
    }

    fn budget(&mut self, line: &mut Line) -> Result<(), ParseError> {
        let line_no = line.line_no;
        let (what, what_col) = line.word("\"time\" or \"memory\"")?;
        let kind = match what.as_str() {
            "time" => {
                let stat = if line.take_word("max") {
                    Stat::Max
                } else if line.take_word("median") {
                    Stat::Median
                } else if line.take_word("p95") {
                    Stat::P95
                } else if line.take_word("p99") {
                    Stat::P99
                } else {
                    Stat::Max
                };
                line.keyword("under")?;
                let (under_ms, _) = duration_ms(line)?;
                BudgetKind::Time { stat, under_ms }
            }
            "memory" => {
                line.keyword("under")?;
                let (amount, _) = line.number("an amount such as 150")?;
                let (unit, unit_col) = line.word("a unit: KB, MB or GB")?;
                let scale: f64 = match unit.to_ascii_uppercase().as_str() {
                    "KB" => 1024.0,
                    "MB" => 1024.0 * 1024.0,
                    "GB" => 1024.0 * 1024.0 * 1024.0,
                    _ => {
                        return Err(err(
                            line_no,
                            unit_col,
                            format!("\"{unit}\" is not a memory unit: use KB, MB or GB"),
                        ));
                    }
                };
                let amount: f64 = amount
                    .parse()
                    .expect("the lexer only produces valid numbers");
                BudgetKind::Memory {
                    under_bytes: (amount * scale).round() as u64,
                }
            }
            other => {
                return Err(err(
                    line_no,
                    what_col,
                    format!("I can't budget \"{other}\": use time or memory"),
                ));
            }
        };
        self.check.budgets.push(Budget {
            line: line_no,
            kind,
        });
        Ok(())
    }

    /// Reads a backticked command and splits it into arguments.
    fn command(&mut self, line: &mut Line) -> Result<Vec<Template>, ParseError> {
        let line_no = line.line_no;
        let (text, col) = line.command()?;
        let words = split_command(&text).map_err(|problem| err(line_no, col, problem))?;
        words
            .iter()
            .map(|word| self.template(word, line_no, col))
            .collect()
    }

    fn template(&mut self, text: &str, line_no: usize, col: usize) -> Result<Template, ParseError> {
        let template = parse_template(text).map_err(|problem| err(line_no, col, problem))?;
        for name in template.vars() {
            self.used.push((name.to_string(), line_no, col));
        }
        Ok(template)
    }

    fn declare(&self, name: &str, line_no: usize, col: usize) -> Result<(), ParseError> {
        if BUILT_IN_PLACEHOLDERS.contains(&name) || name == PORT {
            return Err(err(
                line_no,
                col,
                format!("\"{name}\" is built in, so it can't be used as a name here"),
            ));
        }
        let taken = self.check.givens.iter().any(|g| g.name == name)
            || self.check.secrets.iter().any(|s| s == name);
        if taken {
            return Err(err(
                line_no,
                col,
                format!("the name \"{name}\" is already used in this check"),
            ));
        }
        Ok(())
    }

    fn finish(self) -> Result<Check, ParseError> {
        let mut check = self.check;
        let quoted = format!("check \"{}\"", check.name);

        if !self.run_seen && check.request.is_none() {
            let advice = if self.serve.is_some() {
                "has no run or request line: add one such as run `./app` or request GET \"/path\""
            } else {
                "has no run line: add one such as run `./app`"
            };
            return Err(err(check.line, 1, format!("{quoted} {advice}")));
        }
        if check.request.is_some() {
            if let Some(misfit) = self.for_a_program.iter().min_by_key(|m| m.line) {
                let message = if misfit.whole_line {
                    format!(
                        "{} feeds a program, but this check makes a request: send a body with a json or body line",
                        misfit.word
                    )
                } else {
                    format!(
                        "\"{}\" is about a program, but this check makes a request: use status, body or header",
                        misfit.word
                    )
                };
                return Err(err(misfit.line, misfit.col, message));
            }
        } else if let Some(misfit) = self.for_a_request.iter().min_by_key(|m| m.line) {
            let message = if misfit.whole_line {
                format!(
                    "a {} line belongs to a request, but this check runs a command",
                    misfit.word
                )
            } else {
                format!(
                    "\"{}\" is about the answer to a request, but this check runs a command: use exit, stdout, stderr, output or file",
                    misfit.word
                )
            };
            return Err(err(misfit.line, misfit.col, message));
        }
        if let Some(request) = check.request.as_mut() {
            request.headers = self.headers;
            request.body = self.body;
            check.service = self.serve;
        }
        if check.expects.is_empty() && check.budgets.is_empty() && check.secrets.is_empty() {
            return Err(err(
                check.line,
                1,
                format!("{quoted} checks nothing: add an expect, budget or secret line"),
            ));
        }
        if let Some(line_no) = self.cases_line
            && check.givens.is_empty()
        {
            return Err(err(
                line_no,
                1,
                "cases counts generated inputs, so the check needs a given line too",
            ));
        }
        for (name, line_no, col) in &self.used {
            if name == PORT {
                return Err(err(
                    *line_no,
                    *col,
                    "{port} only has a value on the serve line",
                ));
            }
            let known = BUILT_IN_PLACEHOLDERS.contains(&name.as_str())
                || check.givens.iter().any(|g| &g.name == name)
                || check.secrets.iter().any(|s| s == name);
            if !known {
                return Err(err(
                    *line_no,
                    *col,
                    format!(
                        "{{{name}}} is not defined: add a line such as \"given {name}: int 1..10\", or use {{root}} or {{work}}"
                    ),
                ));
            }
        }
        if check.repeat < 2
            && let Some((line_no, col)) = self.stable_lines.first()
        {
            return Err(err(
                *line_no,
                *col,
                "\"is stable\" compares repeated runs, so the check needs a repeat line of 2 or more",
            ));
        }
        Ok(check)
    }
}

/// The characters a template holds as written, placeholders left out.
fn literal_text(template: &Template) -> impl Iterator<Item = char> + '_ {
    template
        .0
        .iter()
        .filter_map(|part| match part {
            Part::Lit(text) => Some(text.chars()),
            Part::Var(_) => None,
        })
        .flatten()
}

fn quoted(text: &str) -> String {
    format!("\"{text}\"")
}

/// Reads the `not` of "is not", which means the same as a `not` before "is".
fn is_not(line: &mut Line, negated: &mut bool) -> Result<(), ParseError> {
    let col = line.col();
    if line.take_word("not") {
        if *negated {
            return Err(err(line.line_no, col, "say \"not\" only once on a line"));
        }
        *negated = true;
    }
    Ok(())
}

/// Reads `NUMBER ms` or `NUMBER s` and returns milliseconds.
fn duration_ms(line: &mut Line) -> Result<(f64, usize), ParseError> {
    let (amount, col) = line.number("an amount of time such as 200")?;
    let (unit, unit_col) = line.word("a unit: ms or s")?;
    let amount: f64 = amount
        .parse()
        .expect("the lexer only produces valid numbers");
    let ms = match unit.as_str() {
        "ms" => amount,
        "s" => amount * 1000.0,
        _ => {
            return Err(err(
                line.line_no,
                unit_col,
                format!("\"{unit}\" is not a time unit: use ms or s"),
            ));
        }
    };
    if ms < 0.0 {
        return Err(err(
            line.line_no,
            col,
            "an amount of time can't be negative",
        ));
    }
    Ok((ms, col))
}

/// Splits a command into arguments the way a shell would for plain words and
/// quotes, and nothing more: no variables, pipes or wildcards.
pub(crate) fn split_command(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(inner) => current.push(inner),
                        None => return Err("a ' in this command is never closed".to_string()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"') | Some('\\')) => {
                            current.push(chars.next().expect("peeked"));
                        }
                        Some(inner) => current.push(inner),
                        None => return Err("a \" in this command is never closed".to_string()),
                    }
                }
            }
            other => {
                in_word = true;
                current.push(other);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    if words.is_empty() {
        return Err(
            "this command is empty: put the program to run between the backticks".to_string(),
        );
    }
    Ok(words)
}

fn parse_template(text: &str) -> Result<Template, String> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                literal.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(inner) if inner.is_alphanumeric() || inner == '_' => name.push(inner),
                        _ => {
                            return Err(
                                "a { starts a placeholder such as {name}; write {{ for a plain brace".to_string()
                            );
                        }
                    }
                }
                if name.is_empty() {
                    return Err("{} has no name in it; write {{}} for plain braces".to_string());
                }
                if !literal.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut literal)));
                }
                parts.push(Part::Var(name));
            }
            '}' => return Err("a } has no matching {; write }} for a plain brace".to_string()),
            other => literal.push(other),
        }
    }
    if !literal.is_empty() || parts.is_empty() {
        parts.push(Part::Lit(literal));
    }
    Ok(Template(parts))
}
