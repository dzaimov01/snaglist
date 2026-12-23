//! The shape of a parsed `.snag` file.

/// One `.snag` file.
#[derive(Debug, Clone, PartialEq)]
pub struct Suite {
    pub name: Option<String>,
    /// Extra files the seal covers, such as a reference program.
    pub sealed_files: Vec<String>,
    /// How to start the service that request checks talk to.
    pub serve: Option<Serve>,
    pub checks: Vec<Check>,
}

/// A `serve` line: the command that starts a service.
#[derive(Debug, Clone, PartialEq)]
pub struct Serve {
    pub line: usize,
    /// Split into arguments like a `run` command. `{port}` is the port the
    /// service must listen on.
    pub command: Vec<Template>,
    /// How long the service may take to accept its first connection.
    pub ready_within_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    /// Line of the `check` keyword, counted from 1.
    pub line: usize,
    pub givens: Vec<Given>,
    pub cases: Option<u32>,
    pub secrets: Vec<String>,
    pub env: Vec<(String, Template)>,
    pub pass_env: Vec<String>,
    pub in_project: bool,
    pub stdin: Option<Template>,
    /// The command, already split into arguments. No shell is involved.
    /// Empty when the check makes a request instead.
    pub run: Vec<Template>,
    /// The request, when the check talks to a service instead of running a
    /// command.
    pub request: Option<Request>,
    /// The service a request check starts for itself.
    pub service: Option<Serve>,
    pub timeout_ms: Option<u64>,
    pub repeat: u32,
    pub expects: Vec<Expect>,
    pub budgets: Vec<Budget>,
}

/// One HTTP request to the service.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub line: usize,
    /// In capitals, for example `GET`.
    pub method: String,
    /// Starts with `/`. Placeholder values are percent-encoded when sent;
    /// the text around them is sent as written.
    pub path: Template,
    pub headers: Vec<(String, Template)>,
    pub body: Option<Body>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    /// Sent as written.
    Text(Template),
    /// One JSON object, its fields in the order written.
    Json(Vec<(String, Field)>),
}

/// The value of one field of a JSON body.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    Text(Template),
    /// A number, kept as it was written.
    Number(String),
    Bool(bool),
    Null,
    /// A placeholder outside quotes: a whole number stays a number, anything
    /// else is sent as text.
    Given(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Given {
    pub name: String,
    pub kind: GivenKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GivenKind {
    Int { min: i64, max: i64 },
    Text { min_len: usize, max_len: usize },
    HostileText,
    OneOf(Vec<String>),
}

/// Text with `{name}` placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct Template(pub Vec<Part>);

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit(String),
    Var(String),
}

impl Template {
    pub fn lit(text: &str) -> Template {
        Template(vec![Part::Lit(text.to_string())])
    }

    pub fn vars(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter_map(|p| match p {
            Part::Var(name) => Some(name.as_str()),
            Part::Lit(_) => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expect {
    pub line: usize,
    pub negated: bool,
    pub kind: ExpectKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExpectKind {
    Exit(i32),
    NoCrash,
    Status(StatusIs),
    Text { subject: Subject, matcher: Matcher },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StatusIs {
    Code(u16),
    /// `2` for `2xx`: any status from 200 to 299.
    Class(u16),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    Stdout,
    Stderr,
    /// Stdout followed by stderr.
    Output,
    File(Template),
    /// The body of the service's answer.
    Body,
    /// The value of one header of the answer, by name.
    Header(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Matcher {
    /// Equal, ignoring line breaks at the very end.
    Is(Template),
    Contains(Template),
    /// A regular expression, already checked to compile.
    Matches(String),
    Empty,
    /// Equal to the stdout of a reference command given the same input.
    SameAs(Vec<Template>),
    /// Identical on every repeat of the same case.
    Stable,
    Json {
        path: String,
        value: JsonLit,
    },
    /// Another matcher applied to the value at a path in JSON, as text.
    JsonAt {
        path: String,
        then: Box<Matcher>,
    },
    Exists,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonLit {
    Str(Template),
    Num(f64),
    Bool(bool),
    Null,
    /// A placeholder outside quotes: compared as a number when it was
    /// generated as a whole number, as text otherwise.
    Given(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Budget {
    pub line: usize,
    pub kind: BudgetKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BudgetKind {
    Time { stat: Stat, under_ms: f64 },
    Memory { under_bytes: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stat {
    Max,
    Median,
    P95,
    P99,
}

/// A problem in a `.snag` file, with where it is.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.col, self.message
        )
    }
}

impl std::error::Error for ParseError {}
