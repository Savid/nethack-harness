//! The command line: `nethack-harness [--dir D] [--json] [--socket PATH] COMMAND`, where COMMAND is
//! `look`, `send [--guard TEXT]… [--at TEXT]… KEYS`, `go [--wet|--lava|--inland] [--near N] TARGET`, `rest [--near N] COUNT`,
//! `explore [--near N] LEGS`, `fight DIR COUNT HP`, `learn ROW… COLOURS…`, `request JSON`, `stop`, `schema` or
//! `serve`. `schema` prints every command's request as JSON Schema without a daemon; `request` sends a request
//! object as `schema` describes it.
//!
//! A client command connects to `<dir>/sock`, sends one request line, prints the reply's text (or, with `--json`,
//! the reply object) and exits with its code. When nothing answers it takes `flock(<dir>/lock)`, checks again, and
//! starts `serve` detached in its own process group with output to `<dir>/log`, waiting at most 10 s for the
//! daemon's `ready` line. `serve` runs the daemon in the foreground.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::daemon::{COMMAND_TIME, Cmd, NEAR_MAX, Request, check, parse_request, serve, serving};
use crate::level::Ground;
use crate::types::{ExitCode, Reply};

/// The session directory when `--dir` is not given.
pub const DEFAULT_DIR: &str = ".nethack-harness";
/// The terminal socket when `--socket` is not given.
pub const DEFAULT_SOCKET: &str = "/run/nethack/terminal.sock";
/// Longest a client waits for a daemon it started, or for a busy one to accept it.
pub const START_TIMEOUT_MS: u64 = 10_000;
/// Longest a client waits for its reply: the daemon's own limit on a command, with room for one slow exchange.
const REPLY_TIMEOUT: Duration = Duration::from_secs(COMMAND_TIME.as_secs() + 30);
/// Longest a client waits for its standard output to take a reply.
const PRINT_TIMEOUT: Duration = Duration::from_secs(30);
/// Most bytes of the daemon log's end a client's failure quotes.
const LOG_TAIL: u64 = 2048;
/// The usage line printed with exit code 64.
pub const USAGE: &str = "usage: nethack-harness [--dir D] [--json] [--socket PATH] \
                         look | send [--guard TEXT]... [--at TEXT]... KEYS | go [--wet|--lava|--inland] [--near N] TARGET | \
                         steps [--near N] KEYS | rest [--near N] COUNT | explore [--near N] LEGS | fight DIR COUNT HP | \
                         learn ROW... COLOURS... | request JSON | stop | schema | serve";

/// A parsed command line: the options, then the request for the daemon, or `schema`, or `serve` (neither).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub dir: PathBuf,
    pub json: bool,
    pub socket: PathBuf,
    pub request: Option<Request>,
    pub schema: bool,
}

/// The parts of a reply line the client acts on.
#[derive(Deserialize)]
struct Answer {
    code: i32,
    text: String,
}

/// Parses the arguments after the program name. `send` keys may start with `-`; they are checked against the escape
/// syntax and the 1–256 byte limit here. `learn` takes the map's rows and then their colours, one operand each.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        dir: PathBuf::from(DEFAULT_DIR),
        json: false,
        socket: PathBuf::from(DEFAULT_SOCKET),
        request: None,
        schema: false,
    };
    let mut rest = args;
    let (name, operands) = loop {
        let Some((arg, after)) = rest.split_first() else {
            return Err("missing command".to_owned());
        };
        rest = after;
        if arg == "--json" {
            parsed.json = true;
            continue;
        }
        let path = match arg.as_str() {
            "--dir" => &mut parsed.dir,
            "--socket" => &mut parsed.socket,
            _ => break (arg.as_str(), rest),
        };
        let Some((value, after)) = rest.split_first() else {
            return Err(format!("{arg} takes a value"));
        };
        rest = after;
        *path = PathBuf::from(value);
    };
    let operand = operands.first().cloned();
    let request = |cmd| Request {
        cmd,
        ..Request::default()
    };
    let request = match (name, operands.len()) {
        ("serve", 0) => return Ok(parsed),
        ("schema", 0) => {
            parsed.schema = true;
            return Ok(parsed);
        }
        ("look", 0) => request(Cmd::Look),
        ("stop", 0) => request(Cmd::Stop),
        ("send", 1) => Request {
            keys: operand,
            ..request(Cmd::Send)
        },
        ("send", n) if n % 2 == 1 => {
            // `--guard TEXT` and `--at TEXT` pairs, then the keys, which are always the last operand.
            let (pairs, keys) = operands.split_at(n - 1);
            let (mut guard, mut at) = (Vec::new(), Vec::new());
            for pair in pairs.chunks(2) {
                match pair {
                    [flag, text] if flag == "--guard" => guard.push(text.clone()),
                    [flag, text] if flag == "--at" => at.push(text.clone()),
                    _ => return Err("send takes [--guard TEXT]... [--at TEXT]... KEYS".to_owned()),
                }
            }
            Request {
                keys: keys.first().cloned(),
                guard: (!guard.is_empty()).then_some(guard),
                at: (!at.is_empty()).then_some(at),
                ..request(Cmd::Send)
            }
        }
        ("explore", _) => {
            let mut explore = request(Cmd::Explore);
            match options(name, operands, &mut explore)?.as_slice() {
                [legs] => explore.count = Some(legs.parse().unwrap_or(0)),
                _ => return Err("explore takes [--near N] LEGS".to_owned()),
            }
            explore
        }
        ("fight", 3) => Request {
            direction: operand,
            count: Some(operands[1].parse().unwrap_or(0)),
            hp: Some(operands[2].parse().unwrap_or(u32::MAX)),
            ..request(Cmd::Fight)
        },
        ("request", 1) => parse_request(operands[0].as_bytes())?,
        ("go", _) => {
            let mut go = request(Cmd::Go);
            match options(name, operands, &mut go)?.as_slice() {
                [target] => go.target = Some(target.clone()),
                _ => return Err("go takes [--wet|--lava|--inland] [--near N] TARGET".to_owned()),
            }
            go
        }
        ("steps", _) => {
            let mut steps = request(Cmd::Steps);
            match options(name, operands, &mut steps)?.as_slice() {
                [keys] => steps.keys = Some(keys.clone()),
                _ => return Err("steps takes [--near N] KEYS".to_owned()),
            }
            steps
        }
        ("rest", _) => {
            let mut rest = request(Cmd::Rest);
            match options(name, operands, &mut rest)?.as_slice() {
                [count] => rest.count = Some(count.parse().unwrap_or(0)),
                _ => return Err("rest takes [--near N] COUNT".to_owned()),
            }
            rest
        }
        ("learn", _) => {
            // The map's rows, then as many rows of colours; the request check counts and measures them.
            let (rows, colours) = operands.split_at(operands.len() / 2);
            Request {
                rows: Some(rows.to_vec()),
                colours: Some(colours.to_vec()),
                ..request(Cmd::Learn)
            }
        }
        ("look" | "stop" | "schema" | "serve", _) => {
            return Err(format!("{name} takes no arguments"));
        }
        ("send", _) => return Err("send takes [--guard TEXT]... [--at TEXT]... KEYS".to_owned()),
        ("fight", _) => return Err("fight takes DIR COUNT HP".to_owned()),
        ("request", _) => return Err("request takes one JSON object".to_owned()),
        _ => return Err(format!("unknown command {name}")),
    };
    check(&request)?;
    parsed.request = Some(request);
    Ok(parsed)
}

/// The operands of `go`, `steps`, `rest` or `explore` left once their options, anywhere among them, are set on `request`:
/// `--near N`, and for `go` one of `--wet`, `--lava` and `--inland`.
fn options(name: &str, operands: &[String], request: &mut Request) -> Result<Vec<String>, String> {
    let mut left = Vec::new();
    let mut operands = operands.iter();
    while let Some(operand) = operands.next() {
        match operand.as_str() {
            "--wet" | "--lava" | "--inland" if name == "go" => {
                if request.ground.is_some() {
                    return Err("go takes one of --wet, --lava and --inland".to_owned());
                }
                request.ground = Some(match operand.as_str() {
                    "--wet" => Ground::Wet,
                    "--lava" => Ground::Lava,
                    _ => Ground::Inland,
                });
            }
            "--near" => {
                let near = operands.next().and_then(|n| n.parse().ok());
                request.near = Some(near.ok_or_else(|| format!("--near takes 1 to {NEAR_MAX}"))?);
            }
            _ => left.push(operand.clone()),
        }
    }
    Ok(left)
}

/// Runs a parsed command and returns the exit code.
pub fn run(args: &Args) -> i32 {
    if args.schema {
        let mut stdout = std::io::stdout().lock();
        let printed = serde_json::to_writer_pretty(&mut stdout, &crate::schema::schema())
            .map_err(std::io::Error::from)
            .and_then(|()| writeln!(stdout));
        return match printed {
            Ok(()) => ExitCode::Done.code(),
            Err(e) => fail(format_args!("cannot print the schema: {e}")),
        };
    }
    match &args.request {
        None => {
            let (socket, _, _) = paths(&args.dir);
            let started = private_dir(&args.dir).and_then(|()| {
                let mut stdout = std::io::stdout().lock();
                serve(&socket, &args.socket, &mut stdout)
            });
            match started {
                Ok(()) => ExitCode::Done.code(),
                Err(e) => fail(format_args!("serve: {e}")),
            }
        }
        Some(request) => {
            // Unbuffered, so a reply is written whole here, and a refused write is seen and said.
            match std::io::stdout().as_fd().try_clone_to_owned() {
                Ok(fd) => client(args, request, &mut File::from(fd)),
                Err(_) => client(args, request, &mut std::io::stdout().lock()),
            }
        }
    }
}

/// Prints an error to standard error and returns the failure code.
fn fail(message: std::fmt::Arguments) -> i32 {
    let _ = writeln!(std::io::stderr(), "nethack-harness: {message}");
    ExitCode::Failed.code()
}

/// Whether a connect error means no daemon is listening.
fn absent(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
}

/// Sends one request and prints its reply to `out`. A failure of its own is printed to standard error and, with
/// `--json`, as a reply object with code 1 on `out` too, so a caller reading only standard output learns its cause.
fn client(args: &Args, request: &Request, out: &mut dyn Write) -> i32 {
    match ask(args, request) {
        Ok(Asked::NoDaemon) => {
            let _ = write_out(out, b"no daemon is running\n");
            ExitCode::Done.code()
        }
        Ok(Asked::Answer(line, answer)) => {
            let text = if args.json {
                line
            } else if answer.text.is_empty() || answer.text.ends_with('\n') {
                answer.text
            } else {
                format!("{}\n", answer.text)
            };
            // A reply that cannot be printed, or whose code no exit status carries, is a failure of its own,
            // said on standard error and in the session's log: the caller would otherwise see only a code with
            // nothing printed.
            let why = match write_out(out, text.as_bytes()) {
                Ok(()) if (0..=255).contains(&answer.code) => return answer.code,
                Ok(()) => format!(
                    "the daemon answered code {}, which no exit status carries",
                    answer.code
                ),
                Err(e) => format!(
                    "cannot print the reply (code {}): {e}; it began {:?}",
                    answer.code,
                    clip(&text, 200)
                ),
            };
            let _ = fail(format_args!("{why}"));
            let _ = OpenOptions::new()
                .append(true)
                .open(paths(&args.dir).2)
                .and_then(|mut file| writeln!(file, "nethack-harness: client: {why}"));
            ExitCode::Unprinted.code()
        }
        Err(why) => {
            let code = fail(format_args!("{why}"));
            if args.json {
                print_failure(out, &why);
            }
            code
        }
    }
}

/// The first `max` bytes of `text`, cut at a character boundary.
fn clip(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Prints `why` as a reply object with code 1 and a newline.
fn print_failure(out: &mut dyn Write, why: &str) {
    let reply = Reply::message(ExitCode::Failed, format!("nethack-harness: {why}"));
    if let Ok(mut line) = serde_json::to_vec(&reply) {
        line.push(b'\n');
        let _ = write_out(out, &line);
    }
}

/// Writes all of `bytes` to `out` and flushes it, waiting out an output that would block, such as a full
/// non-blocking pipe, for up to `PRINT_TIMEOUT`.
fn write_out(out: &mut dyn Write, mut bytes: &[u8]) -> std::io::Result<()> {
    let deadline = Instant::now() + PRINT_TIMEOUT;
    let mut pause = Duration::from_millis(1);
    let mut wait = |e: std::io::Error| {
        if e.kind() == ErrorKind::Interrupted {
            return Ok(());
        }
        if e.kind() != ErrorKind::WouldBlock || Instant::now() >= deadline {
            return Err(e);
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(50));
        Ok(())
    };
    while !bytes.is_empty() {
        match out.write(bytes) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) => wait(e)?,
        }
    }
    loop {
        match out.flush() {
            Ok(()) => return Ok(()),
            Err(e) => wait(e)?,
        }
    }
}

/// Makes a panic in this process print its message and place to standard error and, with `--json` set by
/// `json`, a reply object with code 1 to standard output, so a caller reading only standard output learns of it.
pub fn panic_hook(json: bool) {
    std::panic::set_hook(Box::new(move |info| {
        let why = format!("panicked: {}", panic_text(info));
        let _ = writeln!(std::io::stderr(), "nethack-harness: {why}");
        if let Ok(mut last) = crate::daemon::PANICKED.lock() {
            last.clone_from(&why);
        }
        if json {
            print_failure(&mut std::io::stdout(), &why);
        }
    }));
}

/// A panic's message and where it happened.
pub fn panic_text(info: &std::panic::PanicHookInfo) -> String {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_owned());
    match info.location() {
        Some(at) => format!("{message} at {}:{}", at.file(), at.line()),
        None => message,
    }
}

/// What a client's request came to: the reply line and its parsed parts, or, for `stop`, no daemon running.
enum Asked {
    Answer(String, Answer),
    NoDaemon,
}

/// Sends one request and reads its reply line; the error says why there is none.
fn ask(args: &Args, request: &Request) -> Result<Asked, String> {
    let stop = request.cmd == Cmd::Stop;
    let connected = if stop {
        UnixStream::connect(paths(&args.dir).0)
    } else {
        connect(args)
    };
    let stream = match connected {
        Ok(stream) => stream,
        Err(e) if stop && absent(&e) => return Ok(Asked::NoDaemon),
        Err(e) if stop => return Err(format!("cannot reach the daemon: {e}")),
        Err(e) => return Err(e.to_string()),
    };
    let mut line =
        serde_json::to_string(request).map_err(|e| format!("cannot encode the request: {e}"))?;
    line.push('\n');
    let mut writer = &stream;
    writer
        .write_all(line.as_bytes())
        .map_err(|e| format!("cannot send the request: {e}"))?;
    line.clear();
    let log = paths(&args.dir).2;
    let read = stream
        .set_read_timeout(Some(REPLY_TIMEOUT))
        .and_then(|()| BufReader::new(&stream).read_line(&mut line));
    match read {
        Ok(0) => {
            return Err(format!(
                "the daemon closed the connection without a reply; the end of {}: {}",
                log.display(),
                log_tail(&log)
            ));
        }
        Ok(_) => {}
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Err(format!(
                "the daemon did not answer within {} s; the end of {}: {}",
                REPLY_TIMEOUT.as_secs(),
                log.display(),
                log_tail(&log)
            ));
        }
        Err(e) => return Err(format!("cannot read the reply: {e}")),
    }
    let answer: Answer = serde_json::from_str(line.trim_end())
        .map_err(|e| format!("the daemon sent a malformed reply: {e}"))?;
    Ok(Asked::Answer(line, answer))
}

/// The daemon log's last lines, at most `LOG_TAIL` bytes of them joined with ` | `, or why it cannot be read.
fn log_tail(path: &Path) -> String {
    let read = std::fs::File::open(path).and_then(|mut file| {
        let len = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(len.saturating_sub(LOG_TAIL)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    });
    match read {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            // A cut first line is dropped unless it is the only one.
            let from = usize::from(lines.len() > 1 && bytes.len() as u64 == LOG_TAIL);
            match lines.get(from..) {
                Some(rest) if !rest.is_empty() => rest.join(" | "),
                _ => "nothing".to_owned(),
            }
        }
        Err(e) => format!("unreadable ({e})"),
    }
}

/// Connects to the daemon in `dir`, starting one under the directory lock if nothing answers. A refused connect
/// while a daemon holds the socket's lock means its queue of waiting clients is full, so the client retries with
/// growing pauses instead of starting another.
pub fn connect(args: &Args) -> std::io::Result<UnixStream> {
    let (socket, lock, _) = paths(&args.dir);
    match UnixStream::connect(&socket) {
        Err(e) if absent(&e) => {}
        other => return other,
    }
    private_dir(&args.dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)?;
    lock.lock()?;
    let deadline = Instant::now() + Duration::from_millis(START_TIMEOUT_MS);
    let mut pause = Duration::from_millis(10);
    loop {
        match UnixStream::connect(&socket) {
            Err(e) if e.kind() == ErrorKind::ConnectionRefused && serving(&socket) => {
                if Instant::now() + pause >= deadline {
                    return Err(e);
                }
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(500));
            }
            Err(e) if absent(&e) => break,
            other => return other,
        }
    }
    start(args)?;
    UnixStream::connect(&socket)
}

/// Creates `dir` and any missing parents, a new directory readable by its owner only.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Starts `serve` detached and waits for its `ready` line.
pub fn start(args: &Args) -> std::io::Result<()> {
    let (_, _, log_path) = paths(&args.dir);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    // The daemon's output is a socket, so its `ready` line can be awaited with a timeout.
    let (ready, output) = UnixStream::pair()?;
    ready.set_read_timeout(Some(Duration::from_millis(START_TIMEOUT_MS)))?;
    let mut child = Process::new(std::env::current_exe()?)
        .arg("--dir")
        .arg(&args.dir)
        .arg("--socket")
        .arg(&args.socket)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(output))
        .stderr(log)
        .process_group(0)
        .spawn()?;
    let failed =
        |why: &str| std::io::Error::other(format!("the daemon {why}; see {}", log_path.display()));
    let mut line = String::new();
    match BufReader::new(&ready).read_line(&mut line) {
        Ok(_) if line.trim_end() == "ready" => Ok(()),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(failed(&format!(
                "did not start within {} s",
                START_TIMEOUT_MS / 1000
            )))
        }
        _ => {
            let _ = child.wait();
            Err(failed("did not start"))
        }
    }
}

/// The paths of the socket, lock and log in `dir`.
pub fn paths(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (dir.join("sock"), dir.join("lock"), dir.join("log"))
}

/// The whole program: parses `std::env::args`, runs, and returns the exit code.
pub fn main() -> i32 {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(_) => return usage("arguments must be UTF-8; write other key bytes as \\xHH"),
        }
    }
    match parse(&args) {
        Ok(args) => {
            panic_hook(args.json && args.request.is_some());
            run(&args)
        }
        Err(why) => usage(&why),
    }
}

/// Prints `why` and the usage line to standard error and returns the usage code.
fn usage(why: &str) -> i32 {
    let _ = writeln!(std::io::stderr(), "nethack-harness: {why}\n{USAGE}");
    ExitCode::Usage.code()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &[&str]) -> Result<Args, String> {
        parse(&line.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    fn request(line: &[&str]) -> Request {
        args(line).unwrap().request.expect("a client command")
    }

    #[test]
    fn global_options_come_before_the_command() {
        let parsed = args(&["--dir", "d", "--json", "--socket", "t.sock", "look"]).unwrap();
        assert_eq!(parsed.dir, PathBuf::from("d"));
        assert!(parsed.json);
        assert_eq!(parsed.socket, PathBuf::from("t.sock"));
        assert_eq!(request(&["look"]).cmd, Cmd::Look);
        let defaults = args(&["serve"]).unwrap();
        assert_eq!(defaults.request, None);
        assert_eq!(defaults.dir, PathBuf::from(DEFAULT_DIR));
        assert_eq!(defaults.socket, PathBuf::from(DEFAULT_SOCKET));
    }

    #[test]
    fn send_keys_may_start_with_a_dash_and_stay_escaped() {
        let send = request(&["send", "-\\e"]);
        assert_eq!((send.cmd, send.keys.as_deref()), (Cmd::Send, Some("-\\e")));
        assert_eq!(request(&["send", "--"]).keys.as_deref(), Some("--"));
        assert_eq!(request(&["send", "--json"]).keys.as_deref(), Some("--json"));
    }

    #[test]
    fn explore_fight_guard_schema_and_request_parse() {
        let explore = request(&["explore", "--near", "3", "8"]);
        assert_eq!(
            (explore.cmd, explore.count, explore.near),
            (Cmd::Explore, Some(8), Some(3))
        );
        let fight = request(&["fight", "l", "6", "8"]);
        assert_eq!(
            (fight.cmd, fight.direction.as_deref(), fight.count, fight.hp),
            (Cmd::Fight, Some("l"), Some(6), Some(8))
        );
        let send = request(&[
            "send",
            "--guard",
            "Really attack",
            "--guard",
            "Really quit",
            "Fly",
        ]);
        assert_eq!(send.keys.as_deref(), Some("Fly"));
        assert_eq!(
            send.guard,
            Some(vec!["Really attack".to_owned(), "Really quit".to_owned()])
        );
        // One operand is always the keys, even when it reads like an option.
        assert_eq!(
            request(&["send", "--guard"]).keys.as_deref(),
            Some("--guard")
        );
        let schema = args(&["--dir", "d", "schema"]).unwrap();
        assert!(schema.schema && schema.request.is_none());
        let sent = request(&[
            "request",
            r#"{"cmd":"fight","direction":"h","count":2,"hp":5}"#,
        ]);
        assert_eq!(
            (sent.cmd, sent.direction.as_deref()),
            (Cmd::Fight, Some("h"))
        );
        for bad in [
            &["explore"][..],
            &["explore", "0"],
            &["explore", "31"],
            &["explore", "--wet", "3"],
            &["fight", "l", "6"],
            &["fight", "x", "6", "8"],
            &["fight", "l", "0", "8"],
            &["fight", "l", "6", "-1"],
            &["send", "--guard", "x"],
            &["send", "--gaurd", "x", "Fly"],
            &["send", "--guard", "", "Fly"],
            &["schema", "x"],
            &["request"],
            &["request", "{\"cmd\":\"fight\"}"],
            &["request", "{\"cmd\":\"look\",\"extra\":1}"],
            &["request", "not json"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn operands_are_checked() {
        assert_eq!(request(&["go", "23,3"]).target.as_deref(), Some("23,3"));
        assert_eq!(request(&["go", "23,3"]).ground, None);
        let wet = request(&["go", "--wet", ">"]);
        assert_eq!(
            (wet.target.as_deref(), wet.ground),
            (Some(">"), Some(Ground::Wet))
        );
        assert_eq!(request(&["go", ">", "--wet"]), wet);
        assert!(
            args(&["go", "--wet"])
                .unwrap_err()
                .contains("[--wet|--lava|--inland]")
        );
        assert_eq!(request(&["go", "--lava", "<"]).ground, Some(Ground::Lava));
        let near = request(&["go", "--near", "3", "--inland", "<"]);
        assert_eq!((near.near, near.ground), (Some(3), Some(Ground::Inland)));
        for both in [
            ["go", "--wet", "--inland", ">"],
            ["go", "--inland", ">", "--inland"],
        ] {
            assert!(
                args(&both)
                    .unwrap_err()
                    .contains("one of --wet, --lava and --inland")
            );
        }
        let rest = request(&["rest", "20", "--near", "3"]);
        assert_eq!((rest.count, rest.near), (Some(20), Some(3)));
        assert_eq!(request(&["rest", "--near", "3", "20"]), rest);
        assert_eq!(request(&["rest", "20"]).near, None);
        for bad in [
            &["rest", "20", "--near"][..],
            &["rest", "20", "--near", "0"],
            &["rest", "20", "--near", "x"],
            &["rest", "20", "--near", "300"],
            &["rest", "--wet", "20"],
            &["rest", "--inland", "20"],
            &["go", "--near", "81", ">"],
            &["rest", "--near", "3"],
            &["send", "--near", "3"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
        assert_eq!(request(&["rest", "20"]).count, Some(20));
        for bad in [
            &[][..],
            &["--json"],
            &["dance"],
            &["look", "x"],
            &["send"],
            &["send", ""],
            &["send", "a", "b"],
            &["go", ""],
            &["go", "--wet", ""],
            &["go", "--wet", ">", "x"],
            &["--wet", "go", ">"],
            &["rest"],
            &["rest", "0"],
            &["rest", "201"],
            &["rest", "x"],
            &["--dir"],
            &["serve", "--socket", "x"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
        let (row, colours) = (format!("{:<80}", " |..>"), "7".repeat(80));
        let mut learn = vec!["learn"];
        learn.extend([row.as_str(); 21]);
        learn.extend([colours.as_str(); 21]);
        let told = request(&learn);
        assert_eq!(told.cmd, Cmd::Learn);
        assert_eq!(told.rows, Some(vec![row.clone(); 21]));
        assert_eq!(told.colours, Some(vec![colours.clone(); 21]));
        assert!(args(&learn[..42]).unwrap_err().contains("21 rows"));
        assert!(args(&["learn"]).is_err());
        let long = "a".repeat(257);
        assert!(args(&["send", &long]).unwrap_err().contains("1 to 256"));
        assert!(args(&["send", &long[..256]]).is_ok());
        assert!(args(&["send", "\\x41\\e\\r\\n\\t\\\\"]).is_ok());
    }
}
