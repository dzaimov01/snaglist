# Snaglist

Snaglist is a small language for checking a finished program from the outside. You write what the program must do in a `.snag` file, and the `snaglist` command runs the program and reports every line that does not hold.

It is meant for code written by an AI, where the author often wrote the tests too. A snag list is the list of faults a buyer checks on a new building before accepting it. The checking is done by someone other than the builder, on the finished thing.

This is version 0.1.0. It tests command-line programs and HTTP services. It runs on macOS and on Linux. [What it does not do](#what-it-does-not-do) lists the gaps.

## A check file

```
check "agrees with exact arithmetic on prices it has not seen"
  given price: int 0..100000
  given percent: int 0..100
  cases 40
  run `python3 {root}/discount.py {price} {percent}`
  expect stdout is same as `python3 {root}/../reference.py {price} {percent}`

check "no percentage is slow"
  given percent: int 0..100
  cases 10
  run `python3 {root}/discount.py 2500 {percent}`
  budget time under 500 ms

check "an error never prints the payment key"
  secret PAYMENT_API_KEY
  given junk: hostile text
  run `python3 {root}/discount.py {junk} 10`
  expect no crash
```

The program can be written in any language. Snaglist only starts it, feeds it input, and looks at what comes out: the exit code, the output, the files it wrote, how long it took and how much memory it held.

A service is checked the same way. A `serve` line says how to start it, and each check sends it a request and looks at the answer.

```
serve `python3 {root}/app.py {port}`

check "bad input is refused cleanly"
  given junk: hostile text
  request GET "/quote?price=1000&percent={junk}"
  expect status not 5xx
  expect body not contains "Traceback"

check "a voucher cannot be read without the key"
  secret SHOP_KEY
  request GET "/vouchers/SPRING-25"
  expect status 401
```

## Try it

You need Rust, and `python3` for the examples.

```bash
cargo build --release
```

```bash
./target/release/snaglist run examples/discount/checks.snag --root examples/discount/as-written
```

`examples/discount/as-written/discount.py` carries six planted faults. It still passes the one case a person would try by hand.

```
examples/discount/checks.snag (discount calculator)
  PASS  the example from the ticket  (1 run, 37 ms, 13 MB)
  FAIL  agrees with exact arithmetic on prices it has not seen  (40 runs, median 22 ms, slowest 1.04 s, 23 MB)
        line 25: stdout was "1178", but the reference printed "1177"
                with price=1419, percent=17  (21 of 40 runs)
  FAIL  no percentage is slow  (10 runs, median 20 ms, slowest 1.03 s, 13 MB)
        line 32: time (slowest of 10 runs) was 1.03 s; the budget is under 500 ms
                with percent=0
  FAIL  a large price does not need more memory  (1 run, 68 ms, 114 MB)
        line 38: memory peaked at 114 MB; the budget is under 64 MB
  FAIL  says the same thing every time  (12 runs, median 18 ms, slowest 20 ms, 13 MB)
        line 45: stderr changed between runs of the same input: first "applied: rounding,audit,discount", then "applied: discount,audit,rounding"
                (7 of 12 runs)
        note: unstable: the same input passed 5 of 12 runs
  FAIL  bad input is refused cleanly  (50 runs, median 18 ms, slowest 1.03 s, 18 MB)
        line 51: exit code was 1, which it must not be
                with junk=1e309  (1 of 50 runs)
  FAIL  an error never prints the payment key  (50 runs, median 18 ms, slowest 21 ms, 15 MB)
        line 55: the secret PAYMENT_API_KEY appeared in stderr
                with junk=""  (49 of 50 runs)

6 of 7 checks failed
Replay the same inputs with --seed 2026
```

The same checks pass on the repaired copy:

```bash
./target/release/snaglist run examples/discount/checks.snag --root examples/discount/corrected
```

The second example is a service. `examples/shop-api/as-written/app.py` answers price quotes and voucher lookups over HTTP, and carries seven planted faults. Snaglist starts it, sends the requests and stops it again.

```bash
./target/release/snaglist run examples/shop-api/checks.snag --root examples/shop-api/as-written
```

```
examples/shop-api/checks.snag (shop API)
  PASS  the example from the ticket  (1 run, 2.1 ms, 24 MB)
  PASS  a quote can be posted as JSON  (1 run, 1.2 ms, 24 MB)
  FAIL  agrees with exact arithmetic on prices it has not seen  (40 runs, median 0.7 ms, slowest 812 ms, 94 MB)
        line 40: body at total was "1178", but the reference printed "1177"
                with price=1419, percent=17  (21 of 40 runs)
  FAIL  no percentage is slow  (10 runs, median 1.3 ms, slowest 811 ms, 39 MB)
        line 47: time (slowest of 10 runs) was 811 ms; the budget is under 300 ms
                with percent=100
  FAIL  a run of quotes does not make it grow  (60 runs, median 0.4 ms, slowest 0.8 ms, 131 MB)
        line 55: memory peaked at 131 MB; the budget is under 64 MB
  FAIL  looking at a voucher does not change it  (5 runs, median 0.3 ms, slowest 0.7 ms, 22 MB)
        line 64: body changed between runs of the same input: first "{\"code\": \"SPRING-25\", \"balance\": 2500}", then "{\"code\": \"SPRING-25\", \"balance\": 2499}"
                (4 of 5 runs)
        note: unstable: the same input passed 1 of 5 runs
  FAIL  bad input is refused cleanly  (50 runs, median 0.2 ms, slowest 16 ms, 26 MB)
        line 71: status was 500, which it must not be; body: "{\"error\": \"Traceback (most recent call last):\\n  File …" (852 characters)
                with junk=1e309  (1 of 50 runs)
        line 72: body contains "Traceback", which it must not
                with junk=1e309  (1 of 50 runs)
  FAIL  a failed lookup gives nothing away  (50 runs, median 0.2 ms, slowest 0.7 ms, 23 MB)
        line 75: the secret SHOP_KEY appeared in what the service printed
  FAIL  a voucher cannot be read without the key  (1 run, 0.7 ms, 22 MB)
        line 86: status was 200, expected 401; body: "{\"code\": \"SPRING-25\", \"balance\": 2500}"
        line 87: body contains "balance", which it must not

7 of 9 checks failed
Replay the same inputs with --seed 2026
```

The line for the 500 answer is shortened here; the real one goes on to show the file path from the stack trace. `examples/shop-api/corrected` passes all nine checks.

## What it checks

| Question | How a check asks it |
| --- | --- |
| Is it correct? | `expect` lines on a program's exit code, output and files, or on the status, headers and body of a service's answer. `given` makes fresh inputs on every run, so answers can't be hard-coded. `is same as` compares with a reference program. |
| Is it fast? | `budget time under 200 ms`, on the slowest run or on the median, p95 or p99. For a service, a run is one request. |
| Is it lean? | `budget memory under 64 MB`, on the most memory the program or service held at once. |
| Is it stable? | `repeat 50` runs the same input again and again. `is stable` fails if the output changes, and a check that passes only sometimes is reported as unstable. A service that stops while it is being checked has failed. |
| Is it safe? | `given x: hostile text` feeds 50 inputs that commonly break programs. `secret NAME` plants a fake key and fails the check if it is ever printed, sent back in an answer or written to a service's log. |

## The language

A file is a list of checks. A `check "name"` line starts one, and every line up to the next `check` belongs to it. Indentation is for the reader only. `#` starts a comment.

Before the first check:

| Line | Meaning |
| --- | --- |
| `suite "name"` | A name for the file, shown in reports. Optional. |
| `seal "path"` | Another file the seal should cover, such as a reference program. The path starts at the project folder. |
| ``serve `command` `` | How to start the service that `request` lines talk to. `{port}` is the port Snaglist picked for it, which is also in its `PORT` variable. Add `ready within 45 s` for a slow starter. One per file at most. |

Inside a check, in any order:

| Line | Meaning |
| --- | --- |
| ``run `command` `` | The program and its arguments. A check has either one `run` line or one `request` line. |
| `stdin "text"` | What the program reads as input. |
| `request GET "/path"` | A request to the service. The methods are GET, POST, PUT, PATCH, DELETE, HEAD and OPTIONS. |
| `header "Name" = "value"` | A header to send with the request. |
| `json name = "text", count = 3` | Sends a JSON object as the body. A value is text in quotes, a number, `true`, `false`, `null`, or `{name}` for a generated one. |
| `body "text"` | Sends the text as the body, exactly as written. |
| `env NAME = "value"` | Sets a variable for the program or the service. |
| `pass env NAME` | Lets one of your own variables through. |
| `in project` | Runs in the project folder, not in an empty one. |
| `timeout 5 s` | Longest one run or one request may take. The default is 10 s. A run that times out fails. |
| `repeat N` | Runs every input N times. |
| `given NAME: KIND` | A generated input. See below. |
| `cases N` | How many generated inputs to run. The default is 20. |
| `secret NAME` | Plants a fake secret in the variable NAME. The check fails if its value appears in stdout or stderr, or for a service in an answer or in anything it printed. It is also recognised in base64, in hex and written backwards. |
| `expect ...` | Something that must be true of every run. |
| `budget ...` | A limit on time or memory over all the runs. |

Kinds of `given`:

| Kind | Values |
| --- | --- |
| `int 0..1000` | Whole numbers in the range. The first two cases are the two ends. |
| `text` or `text 3..10` | Printable text, up to 40 characters or of the given lengths. |
| `hostile text` | A fixed pack of 50 inputs: empty and huge text, path traversal, shell, SQL and script injection, option-like values, odd numbers and non-ASCII text. All 50 always run. |
| `one of "a", "b"` | One of the listed choices. |

What `expect` can say:

| Line | Holds when |
| --- | --- |
| `expect exit 0` | The exit code is 0. `expect exit not 1` for the opposite. |
| `expect no crash` | The program was not killed by a signal. |
| `expect stdout is "text"` | The output equals the text. Line breaks at the very end are ignored. |
| `expect stdout is empty` | Nothing was printed at all. |
| `expect stdout contains "text"` | The text appears somewhere. |
| `expect stdout matches /^\d+$/` | The regular expression matches. Line breaks at the very end are ignored. |
| ``expect stdout is same as `command` `` | The output equals what a reference command prints for the same input. |
| `expect stdout is stable` | Every repeat of the same input printed the same thing. Needs `repeat`. |
| `expect stdout json "items[0].id" is 7` | The output is JSON with that value at that path. The value is text in quotes, a number, `true`, `false`, `null`, or `{name}` for a generated one. |
| `expect stdout json "items[0].id" exists` | There is a value at that path. After the path you can also write `contains`, `matches`, `is same as`, `is stable` or `is empty`, which then look at that one value. |
| `expect file "out.txt" exists` | The program wrote the file. |
| `expect status 200` | The answer has that status. `2xx` stands for 200 to 299, and so on. |
| `expect body contains "text"` | The body of the answer, with everything `stdout` can do. |
| `expect header "Content-Type" contains "json"` | One header of the answer, with everything `stdout` can do. `exists` asks only whether it was sent. |

In place of `stdout` you can write `stderr`, `output` (both together) or `file "path"`. To require the opposite, write `is not`, `not contains`, `not matches`, `not exists` or `status not 5xx`.

`exit`, `stdout`, `stderr`, `output`, `file` and `stdin` belong to a check with a `run` line. `status`, `body`, `header` and `json` belong to one with a `request` line.

Budgets:

| Line | Meaning |
| --- | --- |
| `budget time under 200 ms` | The slowest run took less. Units are `ms` and `s`. |
| `budget time p95 under 200 ms` | Also `median` and `p99`. |
| `budget memory under 64 MB` | Units are `KB`, `MB` and `GB`. |

Placeholders work in commands, input, variable values, expected text, file paths, request paths, header values and bodies. `{name}` is the value of a `given` or `secret`. `{root}` is the project folder and `{work}` is the folder the run happens in. `{port}` works on the `serve` line only. Write `{{` for a plain brace.

Four rules are worth knowing.

- **No shell.** A command is split into arguments at spaces and quotes, and that is all. There are no pipes, variables or wildcards, so a hostile input always arrives as exactly one argument.
- **Program paths.** `./app` and `bin/app` are looked up in the project folder. A bare name such as `python3` is looked up on your `PATH`.
- **A generated value stays one value in a request.** In a request path it is percent-encoded. In a header its control characters are. In a `json` line it becomes one JSON string, or a number if it is an `int` written without quotes. What you type yourself is sent as typed, and so is all of a `body` line.
- **Time includes a program's start-up.** Time runs from just before the program starts until it ends, so an interpreter's start-up counts. For a service, time is one request, from connecting to the end of the answer. Starting the service is not counted.

## Fresh inputs and seeds

Every run picks a new seed and prints it. Generated inputs come from the seed, so nobody can know them ahead of time, and `--seed NUMBER` replays a run that failed.

## Running faster, and running less

`snaglist run` starts several programs at once, one per processor up to 8. `--jobs 4` sets the number, and `--jobs 1` runs everything in turn.

- **The report does not change.** The same seed gives the same inputs, and results are shown in the order the checks are written, however the work was shared out.
- **Some checks still run alone.** A check with a `budget` line waits until the others are done and then has the machine to itself, so that what it measures is not spoiled by other work. So does a check that says `in project`, because two programs in the same folder can trip over each other.
- **A service check takes one place.** Its requests still go to one copy of the service, one after another.
- **What you did not budget is rougher.** The times shown for the other checks include waiting for a busy processor. On Linux their memory can read too high as well, while Snaglist is holding megabytes of another program's output. Put a `budget` line on anything whose speed or size matters.

`--only TEXT` runs only the checks with TEXT somewhere in their name, whatever the case of the letters. Give it more than once to choose more. A seal still covers the whole file. The report says how many checks were left out, on the screen and as `left_out` in the JSON, so a pass of some checks cannot be taken for a pass of all of them.

```bash
snaglist run checks --only "payment key" --seed 2026
```

## Sealing

Editing a check so that it passes is easier than fixing the program. Sealing makes such an edit visible.

```bash
snaglist seal checks
```

This writes `snaglist.lock`, which holds a hash of every check file, and prints a fingerprint. From then on `snaglist run` stops with exit code 3 if a sealed file was edited, added or deleted.

A seal does not hide the checks and does not stop anyone from editing them. An AI with a shell can read any file you can, run `snaglist seal` again, or delete `snaglist.lock`, which switches the seal off. Three habits close that gap.

- **Pin the fingerprint.** Keep it where the code's author cannot change it, such as your CI settings, and run with `--expect-seal FINGERPRINT`.
- **Demand a seal.** `--expect-seal`, or `--require-seal` without a fingerprint, makes a missing lock stop the run too.
- **Keep some checks elsewhere.** Checks do not have to live in the project. `snaglist run /somewhere/else/checks --root .` runs checks from another folder against this one. Keep their lock with them: `--lock /somewhere/else/snaglist.lock`.

The lock sits in the project folder unless `--lock` says otherwise. It names each file by its path from the lock's own folder, so a fingerprint stays the same on another machine as long as the folders are laid out the same way.

## How a program is run

- **Its own folder.** Each run gets an empty folder that is deleted afterwards. `file "out.txt"` looks there.
- **A stripped environment.** The program sees `PATH`, plus `HOME` and `TMPDIR` pointing at its folder, plus whatever the check sets or passes. Nothing else of yours.
- **Cleaned up.** At the timeout the program and its children are killed. Children left running after a normal exit are killed too, and so is whatever is running when you press Ctrl-C.

- **Not left behind.** On Linux, if Snaglist itself is killed outright, the program it started is killed with it. Programs that one started in turn are not.
- **Memory is measured by the system.** It is the most the program held at once. On Linux no reading can be lower than what Snaglist itself holds when the program starts. That is a few megabytes at most, so a budget below that cannot be met. It is more while Snaglist still holds a large output: the first one a check with `is stable` keeps to compare the repeats with, or what a reference printed for the same input.

This is tidiness, not a sandbox. The program can still read and write any file you can, and use the network.

`--contain` takes away the writing. With it, a program or a service can create, change, rename and delete files only in the folder it runs in and in its own home and temporary folders, which for most checks are all the same empty folder. Everything it starts is held to the same rule. A check that says `in project` may write in the project.

```bash
snaglist run checks --contain
```

`--contain` needs Linux 5.13 or later; elsewhere Snaglist refuses to run with it. A contained program can still read every file you can, and can still use the network, so it does not keep a secret on your disk from being read and sent away. It also cannot gain rights it did not start with, so a program that relies on `sudo` will fail. For code you do not trust at all, run the checks inside a container or a virtual machine as well.

A check file runs commands, so read one before you run it, as you would a script.

## How a service is run

- **Snaglist starts it.** The `serve` command gets the same stripped environment and an empty folder of its own, or the project folder if the check says `in project`. Its port is a free one from 20000 to 32767. It counts as ready once it accepts a connection on that port, on `127.0.0.1` or `::1`, and has 20 s to get there unless the `serve` line says otherwise. If it does not, the check fails and shows the last thing the service printed.
- **A fresh copy for every check.** All the runs of one check go to the same copy, so a check can catch what builds up from one request to the next. The next check starts from nothing again.
- **One request per run.** Plain HTTP/1.1, on a new connection each time. Redirects are not followed and cookies are not kept, so a 302 is an answer like any other. An answer longer than 16 MB is cut.
- **A service that stops has failed.** The check names the request that was in flight, or the one it had just answered, and shows the exit code or signal and the last thing the service printed. To tell those two apart, the request in flight is sent once more to a new copy. A copy that stops before it has answered anything may have failed while starting, and the report says so. The runs that are left go to a new copy. With an `expect no crash` line, the failure is reported on that line.
- **Stopped afterwards.** The service and everything it started are killed when the check ends.
- **What is measured.** Memory is the peak of the service's own process over the whole check. Processes it starts, such as workers, are not counted, and no input is named.

Snaglist sends requests only to a service it started itself, on this machine. You cannot point it at an address. Hostile inputs are small attacks, and they should only reach code you are allowed to break.

## Reports and exit codes

`--json FILE` writes the full result: the seed, the seal's state, whether the programs were contained, how many checks `--only` left out, and for each check its verdict, run count, times, peak memory and every broken line with the input that broke it.

| Exit code | Meaning |
| --- | --- |
| 0 | Every check passed. |
| 1 | A check failed. |
| 2 | A mistake in a check file or on the command line. Nothing was judged. |
| 3 | The checks do not match their seal. Nothing was run. |
| 130 | Stopped with Ctrl-C. What was running has been stopped and no report is written. A `kill` gives 143. |

`snaglist validate checks` looks for mistakes in check files without running anything.

## What it does not do

- **It proves nothing.** A pass means these checks held on these inputs. Rare faults get through: an early draft of the example's rounding fault gave a wrong answer on 0.68% of 200,000 random inputs, and at that rate 40 fresh cases miss it about three times in four. The fault in the example now is a commoner one.
- **Services: one request at a time, plain HTTP, started by Snaglist.** A check cannot yet make several requests in a row, such as logging in and then fetching. It cannot send requests at the same time, keep cookies, follow redirects or speak HTTPS, and it will not test a service that is already running or on another machine. See [How a service is run](#how-a-service-is-run).
- **No browsers or graphical programs.**
- **Only writing is contained, and only on Linux.** `--contain` stops a program from changing files outside its own folders. Nothing stops it from reading your files or using the network. See [How a program is run](#how-a-program-is-run).
- **It does not read source code.** Hard-coded secrets and bad dependencies need a scanner. You can run one as a check with `in project` and `expect exit 0`.
- **It does not judge the checks.** Weak checks pass weak programs. Breaking the program on purpose to see whether the checks notice is planned, not built.
- **No Windows.**
- **Budgets measure, they do not cap.** A program that eats all your memory will do so until its timeout.
- **Timings are from your machine.** A check with a time budget runs alone, but a busy machine still slows it, so leave budgets some room.

## Development

```bash
cargo test
```

The suite covers the parser, the program runner, the HTTP client, starting and stopping services, input generation, every kind of check, running side by side, containment, sealing, stopping part-way, both examples and the command itself. It needs `sh` and `python3`.

`.github/workflows/ci.yml` runs the formatter, Clippy, the suite and both examples on Linux and on macOS for every push and pull request.

## Licence

Snaglist is free software under the GNU Affero General Public License, version 3. See [LICENSE](LICENSE).

If your organisation cannot use software under that licence, a commercial licence can be arranged. Open an issue on this repository to ask.
