//! Reversible selection for recognized build/test logs, after lossless folding.

use std::{cmp::Reverse, collections::BinaryHeap};

use crate::relevance::score_prose_checked;
use crate::transforms::json_prune::EvidenceProducer;
use crate::transforms::text_select::{
    ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked,
};

use super::signals::{
    LogSignal, PYTHON_TRACEBACK_HEADER, diagnostic_continuation, framework_diagnostic, log_signal,
    pytest_detail, python_trace_tail,
};

pub(crate) const TRANSFORM_ID: &str = "log_select";
pub(crate) const TRANSFORM_VERSION: &str = "1.5.0";

fn log_identity(line: &str) -> bool {
    line.strip_prefix("Cargo build session: cb-")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        || line.strip_prefix("commit ").is_some_and(|id| {
            matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
        })
        || line
            .strip_prefix("CI run: gh-run-")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn cargo_progress(line: &str) -> bool {
    line.strip_prefix("Compiling ")
        .or_else(|| line.strip_prefix("Checking "))
        .and_then(|rest| rest.split_once(" v"))
        .is_some_and(|(name, version)| {
            !name.is_empty()
                && !name.contains(char::is_whitespace)
                && version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        })
        || line.starts_with("Finished ") && line.contains(" profile")
}

fn python_group_sibling(next: &str, closing: &str) -> bool {
    let indent = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let sibling_indent = indent(next);
    (4..indent(closing)).contains(&sibling_indent)
        && sibling_indent.is_multiple_of(2)
        && next[sibling_indent..]
            .trim_end()
            .strip_prefix("+---------------- ")
            .and_then(|rest| rest.strip_suffix(" ----------------"))
            .is_some_and(|branch| {
                branch == "..." || !branch.is_empty() && branch.bytes().all(|b| b.is_ascii_digit())
            })
}

fn python_group_summary(line: &str) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    line.strip_prefix("  | ExceptionGroup: ")
        .or_else(|| line.strip_prefix("  | BaseExceptionGroup: "))
        .and_then(|message| message.rsplit_once(" ("))
        .is_some_and(|(_, tail)| {
            tail == "1 sub-exception)"
                || tail.strip_suffix(" sub-exceptions)").is_some_and(|count| {
                    !count.starts_with(['0', '+'])
                        && count.parse::<usize>().is_ok_and(|count| count > 1)
                })
        })
}

pub(crate) fn plan_selection(
    text: &str,
    query: &str,
    budget: usize,
    namespace: &str,
    max_items: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if text.len() > crate::sdk::MAX_RESTORE_BYTES || text.contains('\0') || expired() {
        return None;
    }
    plan_with_checked(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::LogSelect,
        &expired,
        |text, query, budget| {
            select_spans(text, query, budget, max_items, true, &expired).map(|(spans, _)| spans)
        },
    )
}

pub(crate) fn select_spans(
    text: &str,
    query: &str,
    budget: usize,
    max_items: Option<usize>,
    whole_build_log: bool,
    expired: &impl Fn() -> bool,
) -> Option<(Vec<SelectionSpan>, usize)> {
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut remaining = budget;
    let limit = max_items.unwrap_or(usize::MAX);
    let mut available = limit;
    let mut in_diagnostic = false;
    let mut in_python_trace = false;
    let mut in_python_group = false;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if expired() {
            return None;
        }
        let signal = log_signal(line);
        let trimmed = line.trim();
        let identity = whole_build_log && log_identity(trimmed);
        // ExceptionGroup gutters delimit the trace without admitting unrelated indented progress.
        let group_line = whole_build_log
            && line.starts_with(' ')
            && (trimmed == "+ Exception Group Traceback (most recent call last):"
                || in_python_group
                    && (trimmed == "|"
                        || trimmed.starts_with("| ")
                        || trimmed.starts_with("+---")
                        || trimmed.starts_with("+-+---"))
                // A zero-frame report has no traceback header; require its first branch.
                || python_group_summary(line)
                    && lines.peek().is_some_and(|next| {
                        matches!(
                            next.trim_end_matches(['\r', '\n']),
                            "  +-+---------------- 1 ----------------"
                                | "  +-+---------------- ... ----------------"
                        )
                    }));
        // The last nested branch can close the outer group at a deeper indentation.
        in_python_group = group_line
            && (trimmed != "+------------------------------------"
                || lines
                    .peek()
                    .is_some_and(|next| python_group_sibling(next, line)));
        let continuation = (in_diagnostic || in_python_trace) && diagnostic_continuation(line);
        let trace_tail = in_python_trace && !continuation && python_trace_tail(trimmed);
        let keep = group_line
            || trace_tail
            || match signal {
                LogSignal::Diagnostic | LogSignal::TraceStart | LogSignal::Summary => true,
                LogSignal::Other => {
                    identity
                        || whole_build_log
                            && (framework_diagnostic(trimmed)
                                || trimmed.starts_with(">  ")
                                    && lines
                                        .peek()
                                        .is_some_and(|next| pytest_detail(next).is_some()))
                        || in_diagnostic
                            && (whole_build_log && pytest_detail(line).is_some()
                                || continuation && !(whole_build_log && cargo_progress(trimmed))
                                || trimmed.is_empty()
                                    && lines.peek().is_some_and(|next| {
                                        diagnostic_continuation(next)
                                            || log_signal(next) == LogSignal::TraceStart
                                    }))
                }
            };
        in_python_trace = whole_build_log
            && !group_line
            && (signal == LogSignal::TraceStart
                && super::logs::strip_timestamp(trimmed).starts_with(PYTHON_TRACEBACK_HEADER)
                || in_python_trace && !trace_tail && (continuation || trimmed.is_empty()));
        in_diagnostic = keep && !group_line && !identity && signal != LogSignal::Summary;
        if keep {
            remaining = remaining.checked_sub(line.len())?;
            available = available.checked_sub(1)?;
        }
        spans.push(SelectionSpan {
            range: offset..offset + line.len(),
            keep,
        });
        offset += line.len();
    }
    if !spans.iter().any(|span| span.keep) {
        return None;
    }
    if available > 0 && remaining > 0 && query.chars().any(char::is_alphanumeric) {
        let scores = score_prose_checked(
            spans.iter().map(|span| &text[span.range.clone()]),
            query,
            expired,
        )?;
        if expired() {
            return None;
        }
        let mut ranked = BinaryHeap::new();
        for (index, score) in scores.into_iter().enumerate() {
            if expired() {
                return None;
            }
            let span = &spans[index];
            if !span.keep && score > 0.0 && span.range.len() <= remaining {
                // Positive float bits sort by score; the earlier line wins a tie.
                ranked.push((score.to_bits(), Reverse(index)));
            }
        }
        while available > 0 && remaining > 0 {
            if expired() {
                return None;
            }
            let Some((_, Reverse(index))) = ranked.pop() else {
                break;
            };
            let span = &mut spans[index];
            if let Some(rest) = remaining.checked_sub(span.range.len()) {
                span.keep = true;
                remaining = rest;
                available -= 1;
            }
        }
    }
    if expired() {
        return None;
    }
    let spans = coalesce_spans(spans)?;
    (!expired()).then_some((spans, limit - available))
}

#[cfg(all(test, feature = "tiktoken"))]
mod tests {
    use super::*;
    use crate::retrieval_store::{
        RetrievalOutcome, RetrievalStore, TEXT_FRAME_KEY, resolve_markers,
    };
    use std::cell::Cell;
    use std::fmt::Write;

    #[test]
    fn query_ranked_log_checks_deadline_during_scoring() {
        let diagnostic = "error: build failed\r\n";
        let matching = "artifact 東京 label\r\n";
        let filler = "ordinary progress contents\r\n".repeat(128);
        let input = format!("{diagnostic}{filler}{matching}{filler}{matching}{filler}");
        let query = "artifact 東京 artifact";
        let select = |expired: &dyn Fn() -> bool| {
            select_spans(&input, query, input.len(), Some(2), true, &expired)
        };

        let (spans, kept) = select(&|| false).expect("query should retain one matching line");
        assert_eq!(kept, 2);
        let first_match = input.find(matching).unwrap();
        assert_eq!(
            spans
                .into_iter()
                .filter(|span| span.keep)
                .map(|span| span.range)
                .collect::<Vec<_>>(),
            [
                0..diagnostic.len(),
                first_match..first_match + matching.len()
            ]
        );

        // Let classification and the old post-score/rank checks fit. The scoring
        // pass itself must poll and decline instead of returning the selection.
        let polls = Cell::new(0);
        let limit = input.lines().count() + 3;
        let expired = || {
            polls.set(polls.get() + 1);
            polls.get() > limit
        };
        assert!(select(&expired).is_none());
    }

    #[test]
    fn query_ranked_log_checks_deadline_during_candidate_ordering() {
        let input = format!(
            "error: build failed\r\n{}",
            "artifact label\r\n".repeat(128)
        );
        let rows: Vec<_> = input.split_inclusive('\n').collect();
        let query = "artifact";
        let score_polls = Cell::new(0);
        assert!(
            score_prose_checked(rows.iter().copied(), query, &|| {
                score_polls.set(score_polls.get() + 1);
                false
            })
            .is_some()
        );

        // Allow a few checks around ranking, but require polls during the
        // candidate pass even when only one ranked line will be retained.
        let limit = rows.len() + score_polls.get() + 8;
        let polls = Cell::new(0);
        let expired = || {
            polls.set(polls.get() + 1);
            polls.get() > limit
        };
        assert!(select_spans(&input, query, input.len(), Some(2), true, &expired).is_none());
    }

    #[test]
    fn query_ranked_log_skips_oversized_candidates_and_keeps_the_earliest_tie() {
        let diagnostic = "error: build failed\r\n";
        let long = format!("{}details\r\n", "artifact ".repeat(32));
        let chosen = "artifact artifact start\r\n";
        let no_longer_fits = "artifact artifact q x\r\n";
        let first = "artifact alpha\r\n";
        let second = "artifact bravo\r\n";
        let rows = [
            diagnostic,
            long.as_str(),
            chosen,
            no_longer_fits,
            first,
            second,
        ];
        let input = rows.concat();
        let scores = score_prose_checked(rows.into_iter(), "artifact", &|| false).unwrap();
        assert!(scores[1] > scores[2] && scores[2] > scores[3] && scores[3] > scores[4]);
        assert_eq!(scores[4], scores[5]);

        let optional_budget = chosen.len() + first.len();
        assert!(long.len() > optional_budget);
        assert!(no_longer_fits.len() <= optional_budget && no_longer_fits.len() > first.len());

        let (spans, kept) = select_spans(
            &input,
            "artifact",
            diagnostic.len() + optional_budget,
            Some(3),
            true,
            &|| false,
        )
        .expect("lower-ranked lines can still fit after skipping oversized lines");
        assert_eq!(kept, 3);
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.keep)
                .map(|span| &input[span.range.clone()])
                .collect::<Vec<_>>(),
            [diagnostic, chosen, first]
        );
    }

    const JEST_FAILURE: &str = concat!(
        "FAIL packages/media/src/resize.test.ts\r\n",
        "  ● resize job › preserves portrait orientation\r\n",
        "    Jest worker encountered 4 child process exceptions, exceeding retry limit of 3\r\n",
        "    at ChildProcessWorker.initialize (jest-worker/ChildProcessWorker.js:181:21)\r\n",
        "Worker 3: SIGABRT (core dumped)\r\n",
    );
    const JEST_SUMMARY: &str = concat!(
        "Test Suites: 1 failed, 987 passed, 988 total\r\n",
        "Tests:       1 failed, 987 passed, 988 total\r\n",
    );

    fn jest_log() -> String {
        let mut input = String::from(concat!(
            "$ jest --ci --maxWorkers=4\r\n",
            "commit 0123456789abcdef0123456789abcdef01234567\r\n",
            "CI run: gh-run-814593\r\n",
            "Determining test suites to run across 988 workspace packages...\r\n",
        ));
        for suite in 0..987 {
            writeln!(
                input,
                "PASS packages/orders/tests/report_{suite:03}.test.ts (0.{} s)\r",
                200 + suite % 97
            )
            .unwrap();
        }
        input.push_str(JEST_FAILURE);
        input.push_str("FAIL deployment/prod\r\n");
        input.push_str(JEST_SUMMARY);
        input.push_str("Ran all test suites.\r\n");
        input
    }

    #[test]
    fn jest_detection_does_not_need_to_see_the_late_failure() {
        use crate::router::{ContentKind, detect};

        let input = jest_log();
        assert_eq!(input.lines().count(), 1000);
        assert!(!input.lines().take(32).any(|line| line.starts_with("FAIL")));
        for unrelated in [
            "$ jest --ci --maxWorkers=4\nRun that command from the project root.",
            "PASS packages/orders/tests/report_000.test.ts (0.200 s)\nCopy this line into the guide.",
        ] {
            assert_ne!(detect(unrelated.as_bytes()), ContentKind::BuildLog);
        }
        assert_eq!(detect(input.as_bytes()), ContentKind::BuildLog);
        let no_progress = input.replace(
            "Determining test suites to run across 988 workspace packages...\r\n",
            "",
        );
        assert_eq!(detect(no_progress.as_bytes()), ContentKind::BuildLog);
    }

    #[test]
    fn jest_keeps_failed_test_worker_signal_and_summary_inline() {
        let input = jest_log();
        let plan = plan_selection(&input, "", input.len() * 3 / 10, "sdk", None, || false)
            .expect("the Jest log can be selected");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        let kept: Vec<_> = frame[TEXT_FRAME_KEY]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(
            kept.iter().any(|part| part.contains(JEST_FAILURE)),
            "failed test name, stack, and unindented worker signal must stay inline"
        );
        assert!(kept.iter().any(|part| part.contains(JEST_SUMMARY)));
        for literal in ["0123456789abcdef0123456789abcdef01234567", "gh-run-814593"] {
            assert!(kept.iter().any(|part| part.contains(literal)), "{literal}");
        }
        assert_wire_savings_and_restore(&input, &plan);
        assert!(
            !kept
                .iter()
                .any(|part| part.contains("FAIL deployment/prod"))
        );
    }

    #[test]
    fn framework_logs_keep_exact_assertions_locations_and_summary() {
        let pytest_failure = concat!(
            ">       assert ledger.remaining(batch) == 12\r\n",
            "E       assert 9 == 12\r\n",
        );
        let cargo_failure = concat!(
            "error[E0308]: mismatched types\r\n",
            "   --> crates/dispatch/src/reserve.rs:57:13\r\n",
            "    | expected a numeric reservation count\r\n",
        );
        let cases = [
            (
                "pytest",
                "================== test session starts ==================\r\n",
                "tests/test_reserve.py::test_weekly_batch PASSED [worker gw4]\r\n",
                pytest_failure,
                "tests/test_reserve.py:57: AssertionError\r\nFAILED tests/test_reserve.py::test_fenced_batch\r\n================== 1 failed, 993 passed ==================\r\n",
            ),
            (
                "cargo",
                "   Compiling dispatch v0.2.1\r\nCargo build session: cb-c031d03b71aa\r\n",
                "   Compiling inventory_indexer v1.3.1 (workspace checks complete)\r\n",
                cargo_failure,
                "error: could not compile dispatch due to 1 previous error\r\n",
            ),
            (
                "legacy npm",
                "> warehouse@0.1.0 test\r\n> node scripts/check-reserves.js\r\n",
                "npm http fetch GET 200 https://registry.example.invalid/task-metrics 90ms\r\n",
                "npm ERR! code ERESOLVE\r\nnpm ERR! Could not resolve dependency @example/warehouse@2.4.1\r\n",
                "npm ERR! A complete log can be found in: /tmp/npm-ledger.log\r\n",
            ),
            (
                "modern npm",
                "> warehouse@0.1.0 test\r\n> node scripts/check-reserves.js\r\n",
                "npm http fetch GET 200 https://registry.example.invalid/task-metrics 90ms\r\n",
                "npm error code ERESOLVE\r\nnpm error Could not resolve dependency @example/warehouse@2.4.1\r\n",
                "npm error A complete log can be found in: /tmp/npm-ledger.log\r\n",
            ),
        ];
        for (framework, header, filler, failure, summary) in cases {
            let before = 66 - header.lines().count();
            let after = 1000 - 66 - failure.lines().count() - summary.lines().count();
            let input = format!(
                "{header}{}{failure}{}{summary}",
                filler.repeat(before),
                filler.repeat(after)
            );
            assert_eq!(input.lines().count(), 1000);
            assert_eq!(input.lines().nth(66), failure.lines().next());
            assert_eq!(
                crate::router::detect(input.as_bytes()),
                crate::router::ContentKind::BuildLog,
                "{framework}"
            );
            let plan = plan_selection(&input, "", input.len() * 3 / 10, "sdk", None, || false)
                .expect(framework);
            let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
            let kept: Vec<_> = frame[TEXT_FRAME_KEY]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            for literal in [failure, summary] {
                assert!(
                    kept.iter().any(|part| part.contains(literal)),
                    "{framework} must retain {literal:?} inline"
                );
            }
            if framework == "cargo" {
                assert!(kept.iter().any(|part| part.contains("cb-c031d03b71aa")));
            }
            assert!(!kept.iter().any(|part| part.contains(filler)));
            assert_wire_savings_and_restore(&input, &plan);
        }
    }

    #[test]
    fn keeps_the_complete_chained_traceback_on_line_67() {
        let traceback = concat!(
            "Traceback (most recent call last):\r\n",
            "  File \"inventory.py\", line 41, in reserve\r\n",
            "    Compiling = ledger.fetch(batch)\r\n",
            "                ^^^^^^^^^^^^^^^^^^^\r\n",
            "app.errors.ConfigurationError: inventory ledger unavailable\r\n",
            "\r\n",
            "During handling of the above exception, another exception occurred:\r\n",
            "\r\n",
            "Traceback (most recent call last):\r\n",
            "  File \"tests/test_inventory.py\", line 83, in test_reserve_batch\r\n",
            "    reserve(batch)\r\n",
            "KeyboardInterrupt\r\n",
        );
        let mut input = String::from(
            "============================= test session starts ==============================\r\n",
        );
        let append_filler = |input: &mut String, rows: std::ops::Range<usize>| {
            for row in rows {
                writeln!(
                    input,
                    "tests/test_inventory.py::test_reserve_batch_{row:04} PASSED [worker gw{}] in {} ms\r",
                    row % 8,
                    10 + row % 67
                )
                .unwrap();
            }
        };
        append_filler(&mut input, 1..66);
        input.push_str(traceback);
        let progress = "worker.progress.ConfigurationError: archived test metadata";
        writeln!(input, "{progress}\r").unwrap();
        append_filler(&mut input, 67 + traceback.lines().count()..999);
        input.push_str("================== 1 failed, 987 passed in 42.37s ==================\r\n");
        assert_eq!(input.lines().count(), 1000);
        assert_eq!(input.lines().nth(66), traceback.lines().next());
        assert_eq!(
            crate::router::detect(input.as_bytes()),
            crate::router::ContentKind::BuildLog
        );

        let plan = plan_selection(&input, "", input.len() * 3 / 10, "sdk", None, || false)
            .expect("the build log can be selected");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        assert!(
            frame[TEXT_FRAME_KEY]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(|kept| kept.contains(traceback)),
            "the entire chained traceback, including both blank separators, must stay inline"
        );
        assert!(
            frame[TEXT_FRAME_KEY]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .all(|kept| !kept.contains(progress)),
            "dotted progress after a traceback is not part of the traceback"
        );

        assert_wire_savings_and_restore(&input, &plan);
    }

    // Python's traceback.format_exception output, using fixture paths and CRLF.
    const PYTHON_EXCEPTION_GROUP: &str = concat!(
        "  + Exception Group Traceback (most recent call last):\r\n",
        "  |   File \"tests/test_inventory.py\", line 16, in test_reserve_batch\r\n",
        "  |   File \"inventory.py\", line 13, in reserve_batch\r\n",
        "  | ExceptionGroup: inventory worker failures (3 sub-exceptions)\r\n",
        "  +-+---------------- 1 ----------------\r\n",
        "    | Traceback (most recent call last):\r\n",
        "    |   File \"inventory.py\", line 9, in reserve_batch\r\n",
        "    |   File \"inventory.py\", line 4, in reserve_row\r\n",
        "    | ValueError: inventory fixture row unavailable\r\n",
        "    +---------------- 2 ----------------\r\n",
        "    | ExceptionGroup: follow-up checks (2 sub-exceptions)\r\n",
        "    +-+---------------- 1 ----------------\r\n",
        "      | TypeError: invalid quantity\r\n",
        "      +---------------- 2 ----------------\r\n",
        "      | LookupError: missing warehouse\r\n",
        "      +------------------------------------\r\n",
        "    +---------------- 3 ----------------\r\n",
        "    | ExceptionGroup: backup checks (2 sub-exceptions)\r\n",
        "    +-+---------------- 1 ----------------\r\n",
        "      | LookupError: no backup batch\r\n",
        "      +---------------- 2 ----------------\r\n",
        "      | OSError: could not read backup\r\n",
        "      +------------------------------------\r\n",
    );

    #[test]
    fn keeps_the_complete_pytest_exception_group_on_line_67() {
        let header = "================== test session starts ==================\r\n";
        let summary = "================== 1 failed, 974 passed ==================\r\n";
        let progress = "    | Worker progress outside the traceback\r\n";
        let filler = "tests/test_inventory.py::test_available_stock PASSED [worker gw4]\r\n";
        let after = 1000 - 66 - PYTHON_EXCEPTION_GROUP.lines().count() - 2;
        let input = format!(
            "{header}{}{PYTHON_EXCEPTION_GROUP}{progress}{}{summary}",
            filler.repeat(65),
            filler.repeat(after)
        );
        assert_eq!(input.lines().count(), 1000);
        assert_eq!(input.lines().nth(66), PYTHON_EXCEPTION_GROUP.lines().next());
        assert_eq!(
            crate::router::detect(input.as_bytes()),
            crate::router::ContentKind::BuildLog
        );

        let plan = plan_selection(&input, "", input.len() * 3 / 10, "sdk", None, || false)
            .expect("the build log can be selected");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        let kept: Vec<_> = frame[TEXT_FRAME_KEY]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(
            kept.iter()
                .any(|part| part.contains(PYTHON_EXCEPTION_GROUP)),
            "the entire exception group, including nested leaves and gutters, must stay inline"
        );
        assert!(
            kept.iter().all(|part| !part.contains(progress)),
            "pipe-prefixed progress after the last gutter is not part of the trace"
        );
        assert_wire_savings_and_restore(&input, &plan);
    }

    #[test]
    fn mixed_log_fragments_do_not_promote_pytest_exception_group_lookalikes() {
        let summary = "================== 1 failed, 1 passed ==================\r\n";
        let input =
            format!("Copy this sample into the guide:\r\n{PYTHON_EXCEPTION_GROUP}{summary}");
        assert_eq!(visible_log_text(&input, false), summary);
    }

    // CPython's traceback.format_exception(ExceptionGroup(...), limit=0) omits the header.
    const HEADERLESS_PYTHON_EXCEPTION_GROUP: &str = concat!(
        "  | ExceptionGroup: root (2 sub-exceptions)\n",
        "  +-+---------------- 1 ----------------\n",
        "    | ValueError: one\n",
        "    +---------------- 2 ----------------\n",
        "    | TypeError: two\n",
        "    +------------------------------------\n",
    );

    #[test]
    fn keeps_headerless_python_exception_groups_only_in_a_whole_log() {
        let summary = "================== 1 failed, 1 passed ==================\n";
        let lookalike = concat!(
            "  | ExceptionGroup: copied heading (2 sub-exceptions)\n",
            "  +-+---------------- 2 ----------------\n",
            "    | progress outside the real traceback\n",
        );
        let input = format!("{lookalike}{HEADERLESS_PYTHON_EXCEPTION_GROUP}{summary}");

        assert_eq!(visible_log_text(&input, false), summary);
        assert_eq!(
            visible_log_text(&input, true),
            format!("{HEADERLESS_PYTHON_EXCEPTION_GROUP}{summary}")
        );
    }

    #[test]
    fn rejects_shallow_sibling_after_root_exception_group_closes() {
        let group = format!(
            "  + Exception Group Traceback (most recent call last):\n  |   File \"test_inventory.py\", line 1, in test_batch\n{HEADERLESS_PYTHON_EXCEPTION_GROUP}"
        );
        let progress =
            "  +---------------- 3 ----------------\n    | Worker progress outside the traceback\n";
        let summary = "================== 1 failed, 1 passed ==================\n";
        let input = format!("{group}{progress}ordinary build progress\n{summary}");

        assert_eq!(visible_log_text(&input, true), format!("{group}{summary}"));
    }

    fn visible_log_text(input: &str, whole_build_log: bool) -> String {
        let (spans, _) =
            select_spans(input, "", input.len(), None, whole_build_log, &|| false).unwrap();
        spans
            .into_iter()
            .filter(|span| span.keep)
            .map(|span| &input[span.range])
            .collect()
    }

    fn assert_wire_savings_and_restore(input: &str, plan: &ReversibleTextPlan) {
        let estimator = crate::token_estimator::configured_estimator();
        assert!(estimator.info().is_exact);
        let original = estimator.count_bytes(input.as_bytes());
        let compressed = estimator.count_bytes(&plan.wire);
        assert!(
            compressed * 100 <= original * 15,
            "{original} → {compressed} tokens"
        );

        let store = RetrievalStore::memory();
        for item in &plan.originals {
            assert_eq!(
                store.store(&item.bytes, "sdk", None).unwrap().hash,
                item.hash
            );
        }
        let RetrievalOutcome::Found(restored) =
            resolve_markers(&plan.wire, Some(&store), "sdk", &["sdk".into()], None).unwrap()
        else {
            panic!("the original log must restore");
        };
        assert_eq!(restored.bytes, input.as_bytes());
    }
}
