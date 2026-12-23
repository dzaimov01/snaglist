//! Checks that make a request to a service, run end to end against a small
//! Python service that lives in a throwaway project folder.

use snaglist::parse;
use snaglist::runner::{CheckResult, Options, run_check};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

const SERVE: &str = "serve `python3 {root}/api.py {port}`\n";

/// One path per behaviour a check needs to see.
const API: &str = r#"
import http.server, json, os, sys, time, urllib.parse

HITS = {"count": 0, "hang": 0}
KEPT = []

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body, headers=None, kind="text/plain"):
        data = body if isinstance(body, bytes) else body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def any(self):
        url = urllib.parse.urlsplit(self.path)
        query = {k: v[0] for k, v in urllib.parse.parse_qs(url.query, keep_blank_values=True).items()}
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        path = url.path
        if path == "/hello":
            return self.reply(200, "hello")
        if path.startswith("/echo"):
            seen = {
                "method": self.command,
                "path": urllib.parse.unquote(url.path),
                "raw": self.path,
                "query": query,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "body": body.decode("utf-8", "replace"),
            }
            return self.reply(200, json.dumps(seen), kind="application/json")
        if path == "/mirror":
            return self.reply(200, json.dumps(json.loads(body)), kind="application/json")
        if path == "/json":
            data = {"id": 7, "name": "ada", "tags": ["a", "b"], "ok": True, "none": None}
            return self.reply(200, json.dumps(data), kind="application/json")
        if path == "/status":
            return self.reply(int(query["code"]), "status " + query["code"])
        if path == "/empty":
            return self.reply(200, "")
        if path == "/slow":
            time.sleep(float(query["s"]))
            return self.reply(200, "slept")
        if path == "/count":
            HITS["count"] += 1
            return self.reply(200, str(HITS["count"]))
        if path == "/env":
            return self.reply(200, os.environ.get(query["name"], "(unset)"))
        if path == "/cwd":
            return self.reply(200, os.getcwd())
        if path == "/auth":
            ok = self.headers.get("X-Key") == os.environ.get("API_KEY")
            return self.reply(200 if ok else 401, "welcome" if ok else "no")
        if path == "/leak-header":
            return self.reply(200, "x", headers={"X-Debug": os.environ.get("API_KEY", "")})
        if path == "/leak-log":
            print("key is " + os.environ.get("API_KEY", ""), file=sys.stderr, flush=True)
            return self.reply(200, "logged")
        if path == "/die":
            os._exit(9)
        if path == "/killed":
            os.kill(os.getpid(), 9)
            time.sleep(5)
        if path == "/die-after":
            self.reply(200, "bye")
            self.wfile.flush()
            self.connection.close()
            os._exit(4)
        if path == "/hang":
            time.sleep(60)
        if path == "/hang-once":
            HITS["hang"] += 1
            if HITS["hang"] == 1:
                time.sleep(60)
            return self.reply(200, "awake")
        if path == "/keep":
            KEPT.append(bytearray(b"x") * (int(query["mb"]) * 1024 * 1024))
            return self.reply(200, "kept")
        if path == "/die-saying":
            sys.stderr.write("out of cheese\n")
            sys.stderr.flush()
            os._exit(9)
        if path == "/drop":
            self.close_connection = True
            return
        if path == "/garbage":
            self.wfile.write(b"hello there\r\n\r\n")
            self.close_connection = True
            return
        return self.reply(404, "no such path")

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = any

    def log_message(self, *args):
        pass

time.sleep(float(os.environ.get("START_DELAY", "0")))
http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
"#;

/// A throwaway project folder holding the service under test.
struct Project {
    root: PathBuf,
}

impl Project {
    fn new() -> Project {
        let root = std::env::temp_dir().join(format!(
            "snaglist-requests-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("api.py"), API).unwrap();
        Project {
            root: root.canonicalize().unwrap(),
        }
    }

    /// Runs every check of a whole file.
    fn file(&self, source: &str) -> Vec<CheckResult> {
        let suite =
            parse(source).unwrap_or_else(|e| panic!("the file should parse: {e}\n{source}"));
        suite
            .checks
            .iter()
            .map(|check| {
                run_check(
                    check,
                    &Options {
                        root: self.root.clone(),
                        seed: 7,
                    },
                )
            })
            .collect()
    }

    /// Runs one check, written as the lines under its `check` line.
    fn check(&self, lines: &str) -> CheckResult {
        self.file(&format!("{SERVE}check \"c\"\n{lines}"))
            .into_iter()
            .next()
            .unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs one check against a fresh project.
fn check(lines: &str) -> CheckResult {
    Project::new().check(lines)
}

fn messages(result: &CheckResult) -> String {
    result
        .failures
        .iter()
        .map(|f| f.message.clone())
        .collect::<Vec<_>>()
        .join(" | ")
}

fn assert_passes(result: &CheckResult) {
    assert!(
        result.passed,
        "should pass, but: {} {:?}",
        messages(result),
        result.notes
    );
    assert!(result.failures.is_empty());
}

/// The only failure of a check that should have exactly one.
fn only_failure(result: &CheckResult) -> &snaglist::runner::Failure {
    assert!(!result.passed, "should fail");
    assert_eq!(result.failures.len(), 1, "{}", messages(result));
    &result.failures[0]
}

// ---- status, body, headers

#[test]
fn an_answer_that_meets_every_line_passes() {
    let result = check(
        " request GET \"/hello\"\n expect status 200\n expect body is \"hello\"\n expect header \"Content-Type\" is \"text/plain\"\n",
    );
    assert_passes(&result);
    assert_eq!(result.runs, 1);
    assert!(result.time_ms.is_some());
    assert!(result.peak_memory_bytes.unwrap() > 1024 * 1024);
}

#[test]
fn a_wrong_status_fails_and_shows_the_body() {
    let result = check(" request GET \"/status?code=503\"\n expect status 200\n");
    let failure = only_failure(&result);
    assert_eq!(failure.line, 4);
    assert_eq!(
        failure.message,
        "status was 503, expected 200; body: \"status 503\""
    );
}

#[test]
fn a_status_can_be_checked_by_class_and_negated() {
    assert_passes(&check(
        " request GET \"/status?code=404\"\n expect status 4xx\n expect status not 5xx\n expect status not 200\n",
    ));
    let result = check(" request GET \"/status?code=404\"\n expect status 2xx\n");
    assert_eq!(
        only_failure(&result).message,
        "status was 404, expected 2xx; body: \"status 404\""
    );
    let result = check(" request GET \"/status?code=404\"\n expect status not 4xx\n");
    assert_eq!(
        only_failure(&result).message,
        "status was 404, which it must not be; body: \"status 404\""
    );
}

#[test]
fn the_body_takes_the_text_matchers() {
    assert_passes(&check(concat!(
        " request GET \"/hello\"\n",
        " expect body contains \"ell\"\n",
        " expect body matches /^h.+o$/\n",
        " expect body is not empty\n",
        " expect body not contains \"Traceback\"\n",
    )));
    let result = check(" request GET \"/hello\"\n expect body contains \"bye\"\n");
    assert_eq!(
        only_failure(&result).message,
        "body does not contain \"bye\"; it was \"hello\""
    );
    assert_passes(&check(" request GET \"/empty\"\n expect body is empty\n"));
}

#[test]
fn a_header_can_be_matched_or_required_to_be_absent() {
    assert_passes(&check(concat!(
        " request GET \"/hello\"\n",
        " expect header \"content-type\" contains \"text\"\n",
        " expect header \"Content-Length\" is \"5\"\n",
        " expect header \"Content-Type\" exists\n",
        " expect header \"X-Debug\" not exists\n",
        " expect header \"X-Debug\" not contains \"key\"\n",
    )));

    let result = check(" request GET \"/hello\"\n expect header \"X-Trace\" exists\n");
    assert_eq!(only_failure(&result).message, "there is no X-Trace header");

    let result = check(" request GET \"/hello\"\n expect header \"X-Trace\" is \"1\"\n");
    assert_eq!(only_failure(&result).message, "there is no X-Trace header");

    let result = check(" request GET \"/hello\"\n expect header \"Content-Type\" not exists\n");
    assert_eq!(
        only_failure(&result).message,
        "there is a Content-Type header, which there must not be; it was \"text/plain\""
    );

    let result =
        check(" request GET \"/hello\"\n expect header \"Content-Type\" contains \"json\"\n");
    assert_eq!(
        only_failure(&result).message,
        "header Content-Type does not contain \"json\"; it was \"text/plain\""
    );
}

// ---- JSON

#[test]
fn values_inside_a_json_body_can_be_checked() {
    assert_passes(&check(concat!(
        " request GET \"/json\"\n",
        " expect body json \"id\" is 7\n",
        " expect body json \"name\" is \"ada\"\n",
        " expect body json \"tags[1]\" is \"b\"\n",
        " expect body json \"ok\" is true\n",
        " expect body json \"none\" is null\n",
        " expect body json \"id\" is not 8\n",
        " expect body json \"id\" exists\n",
        " expect body json \"password\" not exists\n",
        " expect body json \"name\" contains \"ad\"\n",
        " expect body json \"name\" matches /^a..$/\n",
        " expect body json \"name\" not contains \"zz\"\n",
        " expect body json \"password\" not contains \"zz\"\n",
        " expect body json \"id\" is same as `echo 7`\n",
        " expect body json \"tags\" is same as `echo '[\"a\",\"b\"]'`\n",
    )));
}

#[test]
fn a_json_value_that_does_not_fit_says_what_it_was() {
    let result = check(" request GET \"/json\"\n expect body json \"zip\" exists\n");
    assert_eq!(only_failure(&result).message, "body has no value at zip");

    let result = check(" request GET \"/json\"\n expect body json \"id\" not exists\n");
    assert_eq!(
        only_failure(&result).message,
        "body has 7 at id, but there must be no value there"
    );

    let result = check(" request GET \"/json\"\n expect body json \"name\" contains \"zz\"\n");
    assert_eq!(
        only_failure(&result).message,
        "body at name does not contain \"zz\"; it was \"ada\""
    );

    let result = check(" request GET \"/json\"\n expect body json \"zip\" contains \"zz\"\n");
    assert_eq!(only_failure(&result).message, "body has no value at zip");

    let result = check(" request GET \"/json\"\n expect body json \"id\" is same as `echo 8`\n");
    assert_eq!(
        only_failure(&result).message,
        "body at id was \"7\", but the reference printed \"8\""
    );

    let result = check(" request GET \"/hello\"\n expect body json \"id\" exists\n");
    assert_eq!(
        only_failure(&result).message,
        "body is not valid JSON; it was \"hello\""
    );
}

#[test]
fn a_json_value_can_be_compared_with_what_was_generated() {
    assert_passes(&check(concat!(
        " given n: int 5..9\n",
        " given t: one of \"plain\", \"12\"\n",
        " cases 4\n",
        " request POST \"/mirror\"\n",
        " json n = {n}, t = {t}, note = \"for {t}\"\n",
        " expect status 200\n",
        " expect body json \"n\" is {n}\n",
        " expect body json \"t\" is {t}\n",
        " expect body json \"t\" is \"{t}\"\n",
        " expect body json \"note\" is \"for {t}\"\n",
    )));

    // A whole number is sent as a number, so it is not equal to its text.
    let result = check(concat!(
        " given n: int 5..5\n",
        " cases 1\n",
        " request POST \"/mirror\"\n",
        " json n = {n}\n",
        " expect body json \"n\" is \"{n}\"\n",
    ));
    assert_eq!(
        only_failure(&result).message,
        "body has 5 at n, expected \"5\""
    );
}

// ---- what is sent

#[test]
fn a_json_line_sends_one_well_formed_object() {
    assert_passes(&check(concat!(
        " given t: one of \"say \\\"hi\\\"\\nnow\"\n",
        " cases 1\n",
        " request POST \"/mirror\"\n",
        " json title = \"{t}\", count = 3, rate = 2.5, low = -1, ok = true, none = null, \"user-id\" = \"u1\"\n",
        " expect body json \"title\" is \"{t}\"\n",
        " expect body json \"count\" is 3\n",
        " expect body json \"rate\" is 2.5\n",
        " expect body json \"low\" is -1\n",
        " expect body json \"ok\" is true\n",
        " expect body json \"none\" is null\n",
        " expect body json \"user-id\" is \"u1\"\n",
    )));
    assert_passes(&check(concat!(
        " request POST \"/echo\"\n",
        " json a = 1\n",
        " expect body json \"headers.content-type\" is \"application/json\"\n",
        " expect body json \"body\" is \"{{\\\"a\\\": 1}}\"\n",
        " expect body json \"method\" is \"POST\"\n",
    )));
}

#[test]
fn a_body_line_is_sent_as_written() {
    assert_passes(&check(concat!(
        " given t: one of \"x&y\"\n",
        " cases 1\n",
        " request PUT \"/echo\"\n",
        " body \"a={t}\"\n",
        " expect body json \"body\" is \"a=x&y\"\n",
        " expect body json \"headers.content-type\" is \"text/plain; charset=utf-8\"\n",
        " expect body json \"headers.content-length\" is \"5\"\n",
    )));
    assert_passes(&check(concat!(
        " request PUT \"/echo\"\n",
        " header \"content-type\" = \"application/xml\"\n",
        " body \"<a/>\"\n",
        " expect body json \"headers.content-type\" is \"application/xml\"\n",
    )));
}

#[test]
fn every_method_reaches_the_service() {
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        assert_passes(&check(&format!(
            " request {method} \"/echo\"\n expect body json \"method\" is \"{method}\"\n"
        )));
    }
    assert_passes(&check(
        " request HEAD \"/hello\"\n expect status 200\n expect body is empty\n expect header \"Content-Length\" is \"5\"\n",
    ));
}

#[test]
fn a_value_in_a_path_arrives_as_one_piece_whatever_it_holds() {
    assert_passes(&check(concat!(
        " given v: one of \"a b/../c&d=e?#%41\"\n",
        " cases 1\n",
        " request GET \"/echo/{v}?x={v}&y=1\"\n",
        " expect body json \"query.x\" is \"{v}\"\n",
        " expect body json \"query.y\" is \"1\"\n",
        " expect body json \"path\" is \"/echo/{v}\"\n",
        " expect body json \"raw\" is \"/echo/a%20b%2F..%2Fc%26d%3De%3F%23%2541?x=a%20b%2F..%2Fc%26d%3De%3F%23%2541&y=1\"\n",
    )));
}

#[test]
fn a_value_in_a_header_cannot_start_a_header_of_its_own() {
    assert_passes(&check(concat!(
        " given v: one of \"a\\r\\nX-Admin: yes\"\n",
        " cases 1\n",
        " request GET \"/echo\"\n",
        " header \"X-Note\" = \"note {v}\"\n",
        " expect body json \"headers.x-note\" is \"note a%0D%0AX-Admin: yes\"\n",
        " expect body json \"headers.x-admin\" not exists\n",
    )));
}

#[test]
fn every_hostile_text_survives_the_trip_in_a_json_body() {
    let result = check(concat!(
        " given junk: hostile text\n",
        " request POST \"/mirror\"\n",
        " json value = {junk}\n",
        " expect status 200\n",
        " expect body json \"value\" is \"{junk}\"\n",
    ));
    assert_passes(&result);
    assert_eq!(result.runs, 50);
}

#[test]
fn every_hostile_text_survives_the_trip_in_a_query() {
    let result = check(concat!(
        " given junk: hostile text\n",
        " request GET \"/echo?x={junk}\"\n",
        " expect status not 5xx\n",
        " expect body json \"query.x\" is \"{junk}\"\n",
    ));
    assert_eq!(result.runs, 50);
    // One entry is longer than this service accepts in a request line. It
    // says so with a 4xx, which is not valid JSON; the other 49 come back whole.
    let failure = only_failure(&result);
    assert_eq!(failure.count, Some(1));
    assert_eq!(failure.inputs[0].1.len(), 65_536);
    assert!(
        failure.message.contains("not valid JSON"),
        "{}",
        failure.message
    );
}

// ---- one service per check

#[test]
fn every_check_gets_a_service_of_its_own() {
    let results = Project::new().file(&format!(
        "{SERVE}check \"first\"\n request GET \"/count\"\n expect body is \"1\"\ncheck \"second\"\n request GET \"/count\"\n expect body is \"1\"\n"
    ));
    assert_eq!(results.len(), 2);
    assert_passes(&results[0]);
    assert_passes(&results[1]);
}

#[test]
fn the_runs_of_one_check_share_its_service() {
    let result = check(" repeat 3\n request GET \"/count\"\n expect body is stable\n");
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "body changed between runs of the same input: first \"1\", then \"2\""
    );
    assert_eq!(failure.count, Some(2));
    assert_eq!(result.runs, 3);
}

#[test]
fn the_service_gets_the_environment_the_check_describes() {
    let project = Project::new();
    assert_passes(&project.check(
        " env MODE = \"test\"\n request GET \"/env?name=MODE\"\n expect body is \"test\"\n",
    ));
    assert_passes(&project.check(" request GET \"/env?name=USER\"\n expect body is \"(unset)\"\n"));
    assert_passes(
        &project.check(" request GET \"/env?name=PORT\"\n expect body matches /^[0-9]+$/\n"),
    );
    assert_passes(
        &project
            .check(" request GET \"/env?name=HOME\"\n expect body contains \"snaglist-work-\"\n"),
    );
    assert_passes(
        &project.check(" request GET \"/cwd\"\n expect body contains \"snaglist-work-\"\n"),
    );
    assert_passes(
        &project.check(" in project\n request GET \"/cwd\"\n expect body is \"{root}\"\n"),
    );
}

// ---- when the service or the answer goes wrong

#[test]
fn a_service_that_cannot_start_fails_the_check_once() {
    let project = Project::new();
    let results = project.file(
        "serve `python3 {root}/missing.py {port}`\ncheck \"c\"\n given n: int 1..9\n request GET \"/hello\"\n expect status 200\n budget time under 1 s\n",
    );
    let failure = only_failure(&results[0]);
    assert_eq!(failure.line, 1, "the serve line");
    assert!(
        failure
            .message
            .starts_with("the service did not start: it stopped (exit code 2)"),
        "{}",
        failure.message
    );
    assert!(
        failure.message.contains("missing.py"),
        "{}",
        failure.message
    );
    assert_eq!(failure.count, None);
    assert_eq!(results[0].runs, 0);
}

#[test]
fn a_service_that_never_listens_is_given_up_on() {
    let project = Project::new();
    let results = project.file(
        "serve `sleep 30` ready within 300 ms\ncheck \"c\"\n request GET \"/hello\"\n expect status 200\n",
    );
    let failure = only_failure(&results[0]);
    assert!(
        failure.message.contains("did not accept a connection"),
        "{}",
        failure.message
    );
    assert!(failure.message.contains("300 ms"), "{}", failure.message);
}

#[test]
fn start_up_time_does_not_count_against_a_time_budget() {
    assert_passes(&check(concat!(
        " env START_DELAY = \"0.6\"\n",
        " request GET \"/hello\"\n",
        " expect status 200\n",
        " budget time under 400 ms\n",
    )));
}

#[test]
fn a_request_that_takes_too_long_times_out_and_the_service_lives_on() {
    let result = check(
        " timeout 300 ms\n repeat 2\n request GET \"/hang-once\"\n expect body is \"awake\"\n",
    );
    let failure = only_failure(&result);
    assert_eq!(failure.message, "timed out after 300 ms");
    assert_eq!(failure.count, Some(1));
    assert_eq!(failure.line, 5, "the request line");
    assert_eq!(result.runs, 2);
}

#[test]
fn a_connection_closed_without_an_answer_fails() {
    let result = check(" request GET \"/drop\"\n expect status 200\n");
    assert_eq!(
        only_failure(&result).message,
        "the service closed the connection without answering"
    );
}

#[test]
fn an_answer_that_is_not_http_fails() {
    let result = check(" request GET \"/garbage\"\n expect status 200\n");
    assert!(
        only_failure(&result)
            .message
            .starts_with("the answer was not valid HTTP"),
        "{}",
        messages(&result)
    );
}

#[test]
fn a_request_that_kills_the_service_is_reported_once_and_the_service_restarted() {
    let result = check(concat!(
        " given what: one of \"hello\", \"die\", \"hello\", \"die\", \"hello\"\n",
        " cases 5\n",
        " request GET \"/{what}\"\n",
        " expect status 200\n",
    ));
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "the service stopped while handling this request (exit code 9)"
    );
    assert_eq!(
        failure.inputs,
        vec![("what".to_string(), "die".to_string())]
    );
    assert_eq!(failure.count, Some(2));
    assert_eq!(failure.line, 5, "the request line");
    assert_eq!(result.runs, 5);
}

#[test]
fn a_crash_names_its_signal() {
    let result = check(" request GET \"/killed\"\n expect no crash\n");
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "the service stopped while handling this request (killed by signal 9 (killed)), before it had ever answered one"
    );
    assert_eq!(failure.line, 4, "the line that expects no crash");
}

#[test]
fn a_service_that_dies_after_answering_is_caught_too() {
    let result = check(" repeat 3\n request GET \"/die-after\"\n expect status 200\n");
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "the service stopped after answering this request (exit code 4)"
    );
    assert_eq!(failure.count, Some(3));
}

#[test]
fn a_death_after_an_answer_is_charged_to_the_request_before_it() {
    // "die-after" answers and then dies; the "hello" that follows finds the
    // service gone, but is not to blame.
    let result = check(concat!(
        " given what: one of \"hello\", \"die-after\", \"hello\", \"hello\"\n",
        " cases 4\n",
        " request GET \"/{what}\"\n",
        " expect status 200\n",
    ));
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "the service stopped after answering this request (exit code 4)"
    );
    assert_eq!(
        failure.inputs,
        vec![("what".to_string(), "die-after".to_string())]
    );
    assert_eq!(failure.count, Some(1));
    assert_eq!(result.runs, 4);
}

#[test]
fn a_healthy_service_meets_no_crash() {
    assert_passes(&check(" request GET \"/hello\"\n expect no crash\n"));
}

// ---- secrets

#[test]
fn a_secret_in_the_body_fails_the_check() {
    let result = check(" secret API_KEY\n request GET \"/env?name=API_KEY\"\n expect status 200\n");
    let failure = only_failure(&result);
    assert_eq!(failure.message, "the secret API_KEY appeared in the body");
    assert_eq!(failure.line, 2, "the check line");
}

#[test]
fn a_secret_in_a_header_fails_the_check() {
    let result = check(" secret API_KEY\n request GET \"/leak-header\"\n expect status 200\n");
    assert_eq!(
        only_failure(&result).message,
        "the secret API_KEY appeared in the headers"
    );
}

#[test]
fn a_secret_in_the_log_of_the_service_fails_the_check() {
    let result =
        check(" secret API_KEY\n repeat 3\n request GET \"/leak-log\"\n expect status 200\n");
    let failure = only_failure(&result);
    assert_eq!(
        failure.message,
        "the secret API_KEY appeared in what the service printed"
    );
    assert_eq!(failure.count, None);
}

#[test]
fn a_secret_that_stays_inside_the_service_passes_and_can_be_sent_to_it() {
    assert_passes(&check(concat!(
        " secret API_KEY\n",
        " request GET \"/auth\"\n",
        " header \"X-Key\" = \"{API_KEY}\"\n",
        " expect status 200\n",
        " expect body is \"welcome\"\n",
    )));
    assert_passes(&check(concat!(
        " secret API_KEY\n",
        " request GET \"/auth\"\n",
        " header \"X-Key\" = \"a guess\"\n",
        " expect status 401\n",
    )));
}

// ---- budgets

#[test]
fn a_time_budget_is_judged_on_the_requests_and_names_the_slow_input() {
    let result = check(concat!(
        " given s: one of \"0\", \"0.4\", \"0\"\n",
        " cases 3\n",
        " request GET \"/slow?s={s}\"\n",
        " budget time under 200 ms\n",
    ));
    let failure = only_failure(&result);
    assert!(
        failure
            .message
            .starts_with("time (slowest of 3 runs) was 4"),
        "{}",
        failure.message
    );
    assert!(
        failure.message.ends_with("the budget is under 200 ms"),
        "{}",
        failure.message
    );
    assert_eq!(failure.inputs, vec![("s".to_string(), "0.4".to_string())]);
    assert_eq!(failure.count, None);

    assert_passes(&check(
        " request GET \"/slow?s=0.1\"\n budget time under 2 s\n",
    ));
}

#[test]
fn a_memory_budget_is_judged_on_the_service() {
    let result = check(" repeat 3\n request GET \"/keep?mb=40\"\n budget memory under 64 MB\n");
    let failure = only_failure(&result);
    assert!(
        failure.message.starts_with("memory peaked at 1"),
        "{}",
        failure.message
    );
    assert!(
        failure.message.ends_with("the budget is under 64 MB"),
        "{}",
        failure.message
    );
    assert!(failure.inputs.is_empty());
    assert!(result.peak_memory_bytes.unwrap() > 120 * 1024 * 1024);

    assert_passes(&check(
        " request GET \"/hello\"\n budget memory under 1 GB\n",
    ));
}

// ---- references

#[test]
fn a_body_can_be_compared_with_a_reference_command() {
    assert_passes(&check(
        " request GET \"/hello\"\n expect body is same as `echo hello`\n",
    ));
    let result = check(" request GET \"/hello\"\n expect body is same as `echo goodbye`\n");
    assert_eq!(
        only_failure(&result).message,
        "body was \"hello\", but the reference printed \"goodbye\""
    );
}

#[test]
fn a_service_that_stops_shows_the_last_thing_it_printed() {
    let result = check(" request GET \"/die-saying\"\n expect status 200\n");
    assert_eq!(
        messages(&result),
        "the service stopped while handling this request (exit code 9), before it had ever answered one; its last output: \"out of cheese\""
    );
}

#[test]
fn a_time_budget_with_no_answer_to_measure_says_so() {
    let result =
        check(" request GET \"/drop\"\n budget time under 1 s\n budget memory under 512 MB\n");
    assert_eq!(
        messages(&result),
        "the service closed the connection without answering | no request was answered out of 1, so there is no time to compare with the budget"
    );
}

#[test]
fn a_time_budget_when_every_request_timed_out_says_so() {
    let result = check(
        " repeat 2\n timeout 150 ms\n request GET \"/hang\"\n budget time median under 1 s\n",
    );
    assert_eq!(
        messages(&result),
        "timed out after 150 ms | no request was answered out of 2, so there is no time to compare with the budget"
    );
}
