//! Diagnostic signals shared by text compressors.

pub(super) const PYTHON_TRACEBACK_HEADER: &str = "Traceback (most recent call last):";

pub(super) fn is_error_word(word: &str) -> bool {
    ["error", "fatal", "panic"]
        .iter()
        .any(|level| word.eq_ignore_ascii_case(level))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogSignal {
    Diagnostic,
    TraceStart,
    Summary,
    Other,
}

pub(crate) fn jest_suite(line: &str, prefix: &str) -> bool {
    line.strip_prefix(prefix)
        .and_then(|rest| rest.split_ascii_whitespace().next())
        .is_some_and(|path| {
            path.starts_with("packages/") || path.contains(".test.") || path.contains(".spec.")
        })
}

pub(super) fn pytest_detail(line: &str) -> Option<&str> {
    line.strip_prefix("E  ").map(str::trim_start)
}

fn exception_header(line: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(kind, _)| exception_kind(kind))
}

fn exception_kind(kind: &str) -> bool {
    kind.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && kind.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && (kind.ends_with("Error") || kind.ends_with("Exception"))
}

pub(super) fn python_trace_tail(line: &str) -> bool {
    let kind = line.split_once(':').map_or(line, |(kind, _)| kind);
    exception_kind(kind)
        || matches!(
            kind,
            "KeyboardInterrupt"
                | "SystemExit"
                | "GeneratorExit"
                | "StopIteration"
                | "StopAsyncIteration"
        )
        || kind.rsplit_once('.').is_some_and(|(module, name)| {
            exception_kind(name)
                && module.split('.').all(|part| {
                    part.as_bytes()
                        .first()
                        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                })
        })
}

pub(super) fn framework_diagnostic(line: &str) -> bool {
    jest_suite(line, "FAIL ")
        || line
            .strip_prefix("Worker ")
            .and_then(|rest| rest.split_once(": SIG"))
            .is_some_and(|(id, signal)| {
                let signal = signal.split_ascii_whitespace().next().unwrap_or_default();
                !id.is_empty()
                    && id.bytes().all(|byte| byte.is_ascii_digit())
                    && !signal.is_empty()
                    && signal.bytes().all(|byte| byte.is_ascii_uppercase())
            })
        || line
            .strip_prefix("FAILED ")
            .is_some_and(|rest| rest.contains(".py::"))
        || pytest_detail(line).is_some_and(exception_header)
        || line.split_once(": ").is_some_and(|(prefix, rest)| {
            prefix.rsplit_once(".py:").is_some_and(|(_, n)| {
                !n.is_empty()
                    && n.bytes().all(|byte| byte.is_ascii_digit())
                    && (exception_kind(rest) || exception_header(rest))
            })
        })
}

pub(crate) fn log_signal(line: &str) -> LogSignal {
    let line = super::logs::strip_timestamp(line.trim());
    if line.starts_with(PYTHON_TRACEBACK_HEADER)
        || line.starts_with("stack backtrace:")
        || line.starts_with("thread '") && line.contains("' panicked at ")
        || line.starts_with("panic:")
        || line.starts_with("Exception in thread ")
        || line.starts_with("Caused by:")
        || line.starts_with("During handling of the above exception,")
        || line.starts_with("The above exception was the direct cause")
    {
        return LogSignal::TraceStart;
    }
    if line.starts_with("test result:")
        || line.starts_with("Test Suites:")
        || line.starts_with("Tests:")
        || line.starts_with("BUILD SUCCESS")
        || line.starts_with("BUILD FAILURE")
        || line.starts_with("Build succeeded.")
        || line.starts_with("Build FAILED.")
        || (line.starts_with('=')
            && line.ends_with('=')
            && [" passed", " failed", " skipped", " error"]
                .iter()
                .any(|text| line.contains(text)))
    {
        return LogSignal::Summary;
    }
    let first = line
        .trim_start_matches('[')
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default();
    if is_error_word(first)
        || first.eq_ignore_ascii_case("warn")
        || first.eq_ignore_ascii_case("warning")
        || first.eq_ignore_ascii_case("critical")
        || line.starts_with("npm ERR! ")
        || line.starts_with("npm error ")
        || line.starts_with("--- FAIL: ")
        || line.starts_with("FAILURE: ")
        || first.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && matches!(line.as_bytes().get(first.len()), Some(b':'))
            && (first.ends_with("Error") || first.ends_with("Exception"))
        || line.split_once(": ").is_some_and(|(prefix, rest)| {
            prefix
                .rsplit_once(':')
                .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
                && ["error ", "error:", "warning:"]
                    .iter()
                    .any(|word| rest.starts_with(word))
        })
    {
        return LogSignal::Diagnostic;
    }
    LogSignal::Other
}

pub(crate) fn diagnostic_continuation(line: &str) -> bool {
    !line.trim().is_empty() && (line.starts_with([' ', '\t']) || line.starts_with("assertion "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modern_and_legacy_npm_errors_are_diagnostics() {
        for line in ["npm ERR! code ERESOLVE", "npm error code ERESOLVE"] {
            assert!(log_signal(line) == LogSignal::Diagnostic, "{line}");
        }
        assert!(log_signal("npm notice catalog loaded") == LogSignal::Other);
    }
}
