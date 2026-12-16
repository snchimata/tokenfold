use super::{LABEL, Path, TokenFoldError, problem};
use rustix::fs::{OFlags, fcntl_setfl};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LIMIT: usize = 262_144;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum State {
    Absent,
    Idle,
    Running(u32),
    Starting,
}

// One pipe, one deadline, one byte limit. Never put private diagnostics in errors.
fn run(program: &str, args: &[&str]) -> io::Result<(i32, String)> {
    let deadline = Instant::now() + Duration::from_secs(4);
    let (mut reader, writer) = io::pipe()?;
    fcntl_setfl(&reader, OFlags::NONBLOCK)?;
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()?;
    let mut output = Vec::new();
    let mut buf = [0; 8192];
    let failure = loop {
        if Instant::now() >= deadline {
            break io::ErrorKind::TimedOut.into();
        }
        match reader.read(&mut buf) {
            Ok(0) => match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code().ok_or(io::ErrorKind::Interrupted)?;
                    let text = String::from_utf8(output).map_err(|_| io::ErrorKind::InvalidData)?;
                    return Ok((code, text));
                }
                Ok(None) => {}
                Err(err) => break err,
            },
            Ok(n) if output.len() + n <= LIMIT => {
                output.extend_from_slice(&buf[..n]);
                continue;
            }
            Ok(_) => break io::ErrorKind::InvalidData.into(),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => break err,
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // Only the direct command child; never a reported service PID.
    let _ = child.kill();
    let _ = child.wait();
    Err(failure)
}

pub(super) fn invoke(args: &[&str]) -> Result<(i32, String), TokenFoldError> {
    run("/bin/launchctl", args).map_err(|_| problem("launchctl did not complete safely"))
}

pub(super) fn account_home(uid: u32) -> Result<PathBuf, TokenFoldError> {
    run(
        "/usr/bin/dscacheutil",
        &["-q", "user", "-a", "uid", &uid.to_string()],
    )
    .ok()
    .and_then(|(code, raw)| (code == 0).then_some(raw))
    .and_then(|raw| home(&raw, uid))
    .ok_or_else(|| problem("cannot verify account home"))
}

fn home(raw: &str, uid: u32) -> Option<PathBuf> {
    let mut fields = HashMap::new();
    for line in raw.trim_end_matches('\n').split('\n') {
        let (key, value) = line.split_once(": ")?;
        if key.is_empty() || key.trim() != key || fields.insert(key, value).is_some() {
            return None;
        }
    }
    let dir = *fields.get("dir")?;
    let name = dir.strip_prefix("/Users/")?;
    (*fields.get("uid")? == uid.to_string()
        && !matches!(name, "" | "." | "..")
        && !name.contains('/')
        && name.trim() == name
        && !name.chars().any(char::is_control))
    .then(|| PathBuf::from(dir))
}

fn enabled(raw: &str) -> Option<()> {
    if raw.trim() == "disabled services = {}" {
        return Some(());
    }
    let mut lines = raw.trim().lines();
    if lines.next()? != "disabled services = {" || lines.next_back()?.trim() != "}" {
        return None;
    }
    let mut seen = HashSet::new();
    for line in lines {
        let (quoted, status) = line.trim().split_once(" => ")?;
        let label = quoted.strip_prefix('"')?.strip_suffix('"')?;
        if label.is_empty()
            || label.contains(['"', '\\'])
            || label.chars().any(char::is_control)
            || label == LABEL
            || !seen.insert(label)
            || !matches!(status, "enabled" | "disabled")
        {
            return None;
        }
    }
    Some(())
}

pub(super) fn check_enabled(code: i32, raw: &str) -> Result<(), TokenFoldError> {
    if code == 0 && enabled(raw).is_some() {
        Ok(())
    } else {
        Err(problem("cannot rule out a launchd override"))
    }
}

pub(super) fn inspect(
    code: i32,
    raw: &str,
    uid: u32,
    path: &Path,
    expected: Option<(&[String], &str)>,
) -> Result<State, TokenFoldError> {
    let domain = format!("gui/{uid}");
    let missing = format!("Could not find service \"{LABEL}\" in domain for user gui: {uid}");
    if code == 113
        && raw
            .strip_prefix("Bad request.\n")
            .unwrap_or(raw)
            .lines()
            .eq([missing.as_str()])
    {
        return Ok(State::Absent);
    }
    if code == 0
        && let Some((args, id)) = expected
        && let Some(state) = loaded(raw, &domain, path, args, id)
    {
        return Ok(state);
    }
    Err(problem("cannot verify launchd job identity and state"))
}

// launchctl print is not a stable API. Match the qualified fixture shape only.
fn loaded(raw: &str, domain: &str, path: &Path, args: &[String], id: &str) -> Option<State> {
    let mut lines = raw.lines();
    if lines.next()? != format!("{domain}/{LABEL} = {{") || lines.next_back()? != "}" {
        return None;
    }
    let mut fields = HashMap::new();
    let mut blocks = HashMap::new();
    while let Some(line) = lines.next() {
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.strip_prefix('\t')?.split_once(" = ")?;
        if key.is_empty() || key.trim() != key || fields.insert(key, value).is_some() {
            return None;
        }
        if value == "{" {
            let mut items = Vec::new();
            loop {
                let item = lines.next()?;
                if item == "\t}" {
                    break;
                }
                items.push(item.strip_prefix("\t\t")?);
            }
            blocks.insert(key, items);
        }
    }
    let session = fields
        .get("domain")?
        .strip_prefix(domain)?
        .strip_prefix(" [")?
        .strip_suffix(']')?;
    if session.is_empty()
        || !session.bytes().all(|b| b.is_ascii_digit())
        || *fields.get("path")? != path.to_str()?
        || *fields.get("type")? != "LaunchAgent"
        || *fields.get("program")? != args.first()?
        || blocks.get("arguments")?.as_slice() != args
    {
        return None;
    }
    let marker = format!("TOKENFOLD_SERVICE_ID => {id}");
    let mut markers = blocks
        .get("environment")?
        .iter()
        .filter(|s| s.split_whitespace().next() == Some("TOKENFOLD_SERVICE_ID"));
    if id.is_empty() || *markers.next()? != marker || markers.next().is_some() {
        return None;
    }
    match (*fields.get("state")?, fields.get("pid").copied()) {
        ("running", Some(pid))
            if !pid.starts_with('0') && pid.bytes().all(|b| b.is_ascii_digit()) =>
        {
            pid.parse().ok().map(State::Running)
        }
        ("not running", None) => Some(State::Idle),
        ("starting" | "spawn scheduled", None) => Some(State::Starting),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "/private/tmp/job.plist";

    #[test]
    fn manager_pipe_is_bounded_and_preserves_complete_output() {
        assert_eq!(
            run("/bin/echo", &["literal value"]).unwrap(),
            (0, "literal value\n".into())
        );
        assert_eq!(
            run("/bin/cat", &["/dev/zero"]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    // tests/spikes/test_launchd_fixture.py with the managed generation key.
    fn record() -> String {
        format!(
            "gui/501/{LABEL} = {{\n\
            \tpath = {PATH}\n\
            \ttype = LaunchAgent\n\
            \tstate = running\n\
            \tprogram = /bin/sleep\n\
            \targuments = {{\n\t\t/bin/sleep\n\t\t60\n\t}}\n\
            \tenvironment = {{\n\t\tPRIVATE => private-value\n\t\tTOKENFOLD_SERVICE_ID => abc\n\t}}\n\
            \tdomain = gui/501 [100019]\n\
            \tpid = 8888\n}}\n"
        )
    }

    fn parse(raw: &str) -> Result<State, TokenFoldError> {
        inspect(
            0,
            raw,
            501,
            Path::new(PATH),
            Some((&["/bin/sleep".into(), "60".into()], "abc")),
        )
    }

    #[test]
    fn state_requires_complete_unique_identity() {
        let raw = record();
        assert_eq!(parse(&raw).unwrap(), State::Running(8888));
        assert!(inspect(0, &raw, 501, Path::new(PATH), None).is_err());
        let stopped = raw
            .replace("\tpid = 8888\n", "")
            .replace("state = running", "state = not running");
        assert_eq!(parse(&stopped).unwrap(), State::Idle);
        let starting = stopped.replace("not running", "starting");
        assert_eq!(parse(&starting).unwrap(), State::Starting);
        assert!(parse(&starting.replace("abc", "stale")).is_err());
        for line in raw
            .lines()
            .filter(|s| s.starts_with('\t') && (!s.starts_with("\t\t") || s.contains("TOKENFOLD")))
        {
            let line = format!("{line}\n");
            assert!(parse(&raw.replace(&line, "")).is_err());
            assert!(parse(&raw.replace(&line, &line.repeat(2))).is_err());
        }
        for (from, to) in [
            (LABEL, "another.label"),
            (PATH, "/tmp/other.plist"),
            ("gui/501 [100019]", "gui/502 [100019]"),
            ("LaunchAgent", "LaunchDaemon"),
            ("program = /bin/sleep", "program = /bin/echo"),
            ("\t\t60\n", "\t\t60\n\t\t1\n"),
            ("=> abc", "=> stale"),
            ("\tenvironment = {", "\tinherited environment = {"),
            ("state = running", "state = unknown"),
            ("state = running", "state = not running"),
            ("pid = 8888", "pid = 0"),
            ("pid = 8888", "pid = 08888"),
        ] {
            let err = parse(&raw.replace(from, to)).unwrap_err().to_string();
            for private in ["private-value", LABEL, PATH, "8888", "abc"] {
                assert!(!err.contains(private));
            }
        }
    }

    #[test]
    fn absent_requires_exact_status_target_and_domain() {
        let missing = format!("Could not find service \"{LABEL}\" in domain for user gui: 501");
        let check = |code, raw: &str| inspect(code, raw, 501, Path::new(PATH), None);
        for prefix in ["", "Bad request.\n"] {
            assert_eq!(
                check(113, &format!("{prefix}{missing}\n")).unwrap(),
                State::Absent
            );
        }
        for code in [0, 1] {
            assert!(check(code, &missing).is_err());
        }
        for text in [
            "",
            "Permission denied",
            &missing.replace(LABEL, "other"),
            &missing.replace("501", "502"),
            &format!("{missing}\nextra"),
        ] {
            assert!(check(113, text).is_err());
        }
    }

    #[test]
    fn overrides_are_never_authority() {
        let empty = "disabled services = {}";
        assert!(check_enabled(0, empty).is_ok());
        assert!(check_enabled(1, empty).is_err());
        let unrelated = format!(
            "disabled services = {{\n\t\"42\" => enabled\n\t\"{LABEL}-test.1@abc\" => disabled\n}}\n"
        );
        assert!(check_enabled(0, &unrelated).is_ok());
        for status in ["enabled", "disabled"] {
            assert!(
                check_enabled(
                    0,
                    &format!("disabled services = {{\n\t\"{LABEL}\" => {status}\n}}")
                )
                .is_err()
            );
        }
        for bad in [
            "",
            "disabled services = {",
            "disabled services = {\nbad\n}",
            &unrelated.replace("enabled", "maybe"),
        ] {
            assert!(check_enabled(0, bad).is_err());
        }
    }

    #[test]
    fn account_record_requires_unique_uid_and_direct_home() {
        let raw = "name: runner\nuid: 501\ngid: 20\ndir: /Users/runner\n\n";
        assert_eq!(home(raw, 501).unwrap(), Path::new("/Users/runner"));
        assert!(home(raw, 502).is_none());
        for path in [
            "runner",
            "/Users/",
            "/Users/..",
            "/Users/a/b",
            "/tmp/runner",
        ] {
            assert!(home(&raw.replace("/Users/runner", path), 501).is_none());
        }
        for extra in ["uid: 501", "dir: /Users/runner"] {
            assert!(home(&format!("{extra}\n{raw}"), 501).is_none());
        }
    }
}
