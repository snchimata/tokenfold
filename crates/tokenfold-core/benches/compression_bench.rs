//! Benchmark suite for `compress`: a p95-latency and bytes-allocated regression gate.
//!
//! ponytail: the conventional picks here are `criterion` + `divan`. Both pull in real
//! dependency trees (criterion: plotting/serde chain; divan: its own harness+macros) for what
//! this project actually needs: a p95-latency and bytes-allocated regression gate against a
//! checked-in threshold file. `std::time::Instant` + a custom counting `GlobalAlloc` do the same
//! job in ~150 lines with zero new dependencies. Revisit if we need criterion's HTML reports or
//! statistical outlier detection.
//!
//! Run with `cargo bench -p tokenfold-core`. Fails (panics, nonzero exit) on regression beyond
//! `benches/THRESHOLDS.toml`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::json;
use tokenfold_core::report::CompressionReport;
use tokenfold_core::retrieval_store::hex_sha256;
use tokenfold_core::token_estimator::configured_estimator;
use tokenfold_core::{
    CompressionInput, CompressionPolicy, Fidelity, Preset, Representation, compress_with_estimator,
};

#[cfg(feature = "tiktoken")]
mod c13 {
    use tokenfold_core as core_under_test;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/c13.rs"
    ));
}

mod transforms;

struct CountingAllocator;

static BYTES_ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static RECORD_MEMORY: AtomicBool = AtomicBool::new(false);
static LIVE_CHANGE: AtomicIsize = AtomicIsize::new(0);
static PEAK_LIVE_CHANGE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if RECORD_MEMORY.load(Ordering::Relaxed) && !ptr.is_null() {
            BYTES_ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
            let size = layout.size() as isize;
            let live = LIVE_CHANGE.fetch_add(size, Ordering::Relaxed) + size;
            PEAK_LIVE_CHANGE.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if RECORD_MEMORY.load(Ordering::Relaxed) {
            LIVE_CHANGE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Use the production allocator's realloc rather than forcing allocate-copy-free.
        let ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if RECORD_MEMORY.load(Ordering::Relaxed) && !ptr.is_null() {
            BYTES_ALLOCATED.fetch_add(new_size, Ordering::Relaxed);
            let delta = new_size as isize - layout.size() as isize;
            let live = LIVE_CHANGE.fetch_add(delta, Ordering::Relaxed) + delta;
            PEAK_LIVE_CHANGE.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn command_output_fixture(target_bytes: usize, seed: u64) -> Vec<u8> {
    let mut out = String::with_capacity(target_bytes + 4096);
    let mut i = seed;
    while out.len() < target_bytes {
        i = i.wrapping_add(1);
        if i.is_multiple_of(37) {
            // Sprinkle in secret-shaped lines so `secret_redaction` does real work, not a no-op.
            out.push_str(&format!(
                "auth: Bearer sk-{:0>48}\n",
                i.wrapping_mul(2654435761)
            ));
        } else if i.is_multiple_of(11) {
            // Runs of identical lines (log_compaction fodder; log_compaction was promoted out
            // of --experimental and now runs under the default Balanced policy used here).
            for _ in 0..5 {
                out.push_str("INFO 200 GET /health 3ms\n");
            }
        } else {
            out.push_str(&format!(
                "line {i}: build step completed in {}ms\n",
                i % 500
            ));
        }
    }
    out.into_bytes()
}

fn structured_json_fixture(target_bytes: usize, seed: u64) -> Vec<u8> {
    let mut tools = Vec::new();
    let mut approx_len = 2; // "[]"
    let mut n = seed;
    while approx_len < target_bytes {
        n = n.wrapping_add(1);
        let tool = json!({
            "type": "function",
            "function": {
                "name": format!("lookup_record_{n}"),
                "description": "Looks up a record by ID and returns its normalized fields for downstream processing.",
                "parameters": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string", "description": "Opaque record identifier." },
                        "verbose": { "type": "boolean", "default": false }
                    },
                    "examples": [
                        { "id": "rec_001", "verbose": false },
                        { "id": "rec_002", "verbose": true },
                        { "id": "rec_003", "verbose": false },
                        { "id": "rec_004", "verbose": true },
                        { "id": "rec_005", "verbose": false }
                    ]
                }
            }
        });
        approx_len += serde_json::to_vec(&tool).unwrap().len() + 1;
        tools.push(tool);
    }
    // Pretty-printed, like a real client SDK request log — gives json_minify real whitespace to
    // strip. `to_vec` (compact) would make this fixture measure ~0 savings for reasons that have
    // nothing to do with the transform's quality.
    serde_json::to_vec_pretty(&json!({ "model": "gpt-4o", "tools": tools })).unwrap()
}

struct Timing {
    p50_ms: f64,
    p95_ms: f64,
    latency_samples_ms: Vec<f64>,
}

/// Timed runs follow three untimed warmups; the memory counters are off during timing.
fn measure(
    input_bytes: &[u8],
    format_ctor: impl Fn(Vec<u8>) -> CompressionInput,
    iterations: usize,
    policy: &CompressionPolicy,
) -> (Timing, CompressionReport) {
    measure_checked(input_bytes, format_ctor, iterations, policy, |_| {})
}

fn measure_checked(
    input_bytes: &[u8],
    format_ctor: impl Fn(Vec<u8>) -> CompressionInput,
    iterations: usize,
    policy: &CompressionPolicy,
    mut check: impl FnMut(&tokenfold_core::CompressionOutput),
) -> (Timing, CompressionReport) {
    // Pin the bundled encoding rather than reading a host's models.toml for these fixtures.
    let estimator = configured_estimator();

    for _ in 0..3 {
        let input = format_ctor(input_bytes.to_vec());
        let _ = compress_with_estimator(input, policy, estimator).expect("compress succeeds");
    }

    let mut millis = Vec::with_capacity(iterations);
    let mut last_report = None;
    for _ in 0..iterations {
        let input = format_ctor(input_bytes.to_vec());
        let start = Instant::now();
        let output = compress_with_estimator(input, policy, estimator).expect("compress succeeds");
        millis.push(start.elapsed().as_secs_f64() * 1000.0);
        check(&output);
        last_report = Some(output.report);
    }
    let mut sorted = millis.clone();
    sorted.sort_by(f64::total_cmp);
    let quantile = |pct: usize| sorted[(sorted.len() * pct).div_ceil(100) - 1];
    (
        Timing {
            p50_ms: quantile(50),
            p95_ms: quantile(95),
            latency_samples_ms: millis,
        },
        last_report.expect("at least one sample"),
    )
}

struct Memory {
    allocated_bytes: usize,
    peak_additional_live_bytes: usize,
}

fn measure_memory(input_bytes: &[u8], format_ctor: impl Fn(Vec<u8>) -> CompressionInput) -> Memory {
    measure_memory_for_policy(format_ctor(input_bytes.to_vec()), &balanced_policy())
}

fn balanced_policy() -> CompressionPolicy {
    CompressionPolicy::builder()
        .preset(Preset::Balanced)
        .build()
        .expect("valid policy")
}

fn measure_memory_for_policy(input: CompressionInput, policy: &CompressionPolicy) -> Memory {
    let estimator = configured_estimator();
    BYTES_ALLOCATED.store(0, Ordering::Relaxed);
    LIVE_CHANGE.store(0, Ordering::Relaxed);
    PEAK_LIVE_CHANGE.store(0, Ordering::Relaxed);
    RECORD_MEMORY.store(true, Ordering::Relaxed);
    let output = compress_with_estimator(input, policy, estimator).expect("compress succeeds");
    RECORD_MEMORY.store(false, Ordering::Relaxed);
    std::hint::black_box(output);
    Memory {
        allocated_bytes: BYTES_ALLOCATED.load(Ordering::Relaxed),
        // Signed because compress can free allocations already live when the pass started.
        peak_additional_live_bytes: PEAK_LIVE_CHANGE.load(Ordering::Relaxed) as usize,
    }
}

#[derive(Debug, serde::Deserialize)]
struct Thresholds {
    thresholds: ThresholdValues,
    seeded_smoke: SmokeConfig,
    c10: C10Config,
    c24: C24Config,
    transform_p95_ms: std::collections::BTreeMap<String, f64>,
}

#[derive(Debug, serde::Deserialize)]
struct C10Config {
    input_bytes: usize,
    samples: usize,
    p95_ms: f64,
    max_peak_live_ratio: usize,
}

#[derive(Debug, serde::Deserialize)]
struct C24Config {
    input_chars: usize,
    samples: usize,
    selection_p95_ms: f64,
    with_count_p95_ms: f64,
}

#[derive(Debug, serde::Deserialize)]
struct SmokeConfig {
    command_output_bytes: usize,
    structured_json_bytes: usize,
    samples: usize,
}

#[derive(Debug, serde::Deserialize)]
struct ThresholdValues {
    command_output_under_1mb_p95_ms: f64,
    structured_json_under_2mb_p95_ms: f64,
    max_bytes_allocated_per_call: usize,
    min_exact_token_savings_ratio: f64,
}

fn load_thresholds() -> Thresholds {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/benches/THRESHOLDS.toml");
    let text = std::fs::read_to_string(path).expect("THRESHOLDS.toml readable");
    toml::from_str(&text).expect("THRESHOLDS.toml parses")
}

fn seeded_case(
    bytes: &[u8],
    input: fn(Vec<u8>) -> CompressionInput,
    samples: usize,
) -> (serde_json::Value, bool, f64) {
    let (timing, report) = measure(bytes, input, samples, &balanced_policy());
    let memory = measure_memory(bytes, input);
    let value = json!({
        "input_bytes": bytes.len(),
        "input_sha256": hex_sha256(bytes),
        "estimator": report.estimator,
        "original_tokens": report.original_tokens,
        "compressed_tokens": report.compressed_tokens,
        "savings_ratio": report.savings_ratio,
        "p50_ms": timing.p50_ms,
        "p95_ms": timing.p95_ms,
        "latency_samples_ms": timing.latency_samples_ms,
        "allocated_bytes": memory.allocated_bytes,
        "peak_additional_live_bytes": memory.peak_additional_live_bytes,
    });
    (value, report.estimator.is_exact, report.savings_ratio)
}

fn run_seeded(seed: u64, config: Thresholds) {
    let smoke = config.seeded_smoke;
    let (command, command_exact, _) = seeded_case(
        &command_output_fixture(smoke.command_output_bytes, seed),
        CompressionInput::command_output,
        smoke.samples,
    );
    let (structured, json_exact, json_savings_ratio) = seeded_case(
        &structured_json_fixture(smoke.structured_json_bytes, seed),
        CompressionInput::openai_json,
        smoke.samples,
    );
    let floor = config.thresholds.min_exact_token_savings_ratio;
    let passed = command_exact && json_exact && json_savings_ratio >= floor;
    let output = json!({
        "schema_version": "1.0",
        "profile": "seeded_smoke",
        "seed": seed,
        "samples": smoke.samples,
        "min_exact_json_savings_ratio": floor,
        "passed": passed,
        "cases": { "command_output": command, "structured_json": structured },
    });
    println!("{output:#}");
    if !passed {
        eprintln!("seeded smoke requires exact token counts and the JSON savings floor");
        std::process::exit(1);
    }
}

fn c10_fixture(target: usize, seed: u64) -> Vec<u8> {
    const START: &str = "{\n  \"events\": [\n";
    let mut out = String::with_capacity(target);
    out.push_str(START);
    let mut state = seed;
    let end = "\n  ]\n}";
    loop {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let before = out.len();
        if before > START.len() {
            out.push_str(",\n");
        }
        let region = ["east", "west", "north"][((state >> 32) % 3) as usize];
        write!(
            out,
            "    {{ \"event_id\": {}, \"region\": \"{region}\", \"status\": \"ready\", \"timing\": {{ \"wait_ms\": {}, \"retry\": false }} }}",
            state >> 16,
            state % 500,
        )
        .unwrap();
        if out.len() + end.len() > target {
            out.truncate(before);
            break;
        }
    }
    out.push_str(end);
    out.extend(std::iter::repeat_n(' ', target - out.len()));
    out.into_bytes()
}

fn run_c10(seed: u64, config: C10Config) {
    let input = c10_fixture(config.input_bytes, seed);
    let policy = CompressionPolicy::builder()
        .preset(Preset::Balanced)
        .fidelity(Fidelity::Lossless)
        .representation(Representation::Json)
        .build()
        .expect("valid C10 policy");
    let (timing, report) = measure(&input, CompressionInput::json, config.samples, &policy);
    let memory = measure_memory_for_policy(CompressionInput::json(input.clone()), &policy);
    // Scope the oracle and its tree outside the recorded allocator and time samples.
    let oracle: serde_json::Value = serde_json::from_slice(&input).expect("valid C10 fixture");
    let compact = serde_json::to_vec(&oracle).unwrap();
    let output = compress_with_estimator(
        CompressionInput::json(input.clone()),
        &policy,
        configured_estimator(),
    )
    .unwrap();
    let compact_output = output.bytes == compact && output.bytes.len() < input.len();
    #[cfg(feature = "tiktoken")]
    let reference_tokens = {
        let exact = tiktoken_rs::o200k_base().expect("pinned C10 reference encoding");
        let count = |bytes| {
            exact
                .encode_with_special_tokens(std::str::from_utf8(bytes).unwrap())
                .len()
        };
        Some((count(&input), count(&compact)))
    };
    #[cfg(not(feature = "tiktoken"))]
    let reference_tokens = None;
    let exact_accounting = report.estimator.is_exact
        && report.original_tokens == output.report.original_tokens
        && report.compressed_tokens == output.report.compressed_tokens
        && reference_tokens == Some((report.original_tokens, report.compressed_tokens))
        && report.compressed_tokens < report.original_tokens;
    // measure_memory starts with the owned input buffer already allocated.
    let peak = input.len() + memory.peak_additional_live_bytes;
    let limit = input.len() * config.max_peak_live_ratio;
    let passed =
        compact_output && exact_accounting && timing.p95_ms <= config.p95_ms && peak <= limit;
    let value = json!({
        "schema_version": "1.0",
        "profile": "c10",
        "seed": seed,
        "input_bytes": input.len(),
        "input_sha256": hex_sha256(&input),
        "output_bytes": output.bytes.len(),
        "output_sha256": hex_sha256(&output.bytes),
        "compact_output": compact_output,
        "exact_accounting": exact_accounting,
        "estimator": report.estimator,
        "reference_tokens": reference_tokens,
        "original_tokens": report.original_tokens,
        "compressed_tokens": report.compressed_tokens,
        "samples": config.samples,
        "latency_samples_ms": timing.latency_samples_ms,
        "p50_ms": timing.p50_ms,
        "p95_ms": timing.p95_ms,
        "p95_limit_ms": config.p95_ms,
        "allocated_bytes": memory.allocated_bytes,
        "peak_additional_live_bytes": memory.peak_additional_live_bytes,
        "peak_including_input_bytes": peak,
        "peak_limit_bytes": limit,
        "passed": passed,
    });
    println!("{value:#}");
    if !passed {
        eprintln!("C10 did not meet the exact-output, latency, or peak-allocation gate");
        std::process::exit(1);
    }
}

/// Diagnostic, not a release gate: includes admission and mandatory work after a warmup.
fn run_deadline_probe() {
    let deadline_ms = 25;
    let ceiling_ms = deadline_ms as f64 * 11.0 / 10.0;
    let policy = CompressionPolicy::builder()
        .representation(tokenfold_core::Representation::Json)
        .fidelity(tokenfold_core::Fidelity::Lossless)
        .deadline_ms(deadline_ms)
        .build()
        .expect("valid deadline policy");
    let estimator = configured_estimator();
    let large = structured_json_fixture(524_288, 0);
    let compact =
        serde_json::to_vec(&serde_json::from_slice::<serde_json::Value>(&large).unwrap()).unwrap();
    let credential = "sk-proj-ALPHA2_SYNTHETIC_FIXTURE_013579";
    let with_credential = String::from_utf8(large.clone())
        .unwrap()
        .replacen('{', &format!("{{\n  \"audit\": \"{credential}\","), 1)
        .into_bytes();
    let mut cases = Vec::new();
    for (name, bytes) in [
        ("small_pretty", structured_json_fixture(8_192, 0)),
        ("large_pretty", large),
        ("large_compact", compact),
        ("large_pretty_redaction", with_credential),
    ] {
        let run =
            |input| compress_with_estimator(input, &policy, estimator).expect("compress succeeds");
        let _ = run(CompressionInput::json(bytes.clone()));
        let samples: Vec<_> = (0..3)
            .map(|_| {
                let input = CompressionInput::json(bytes.clone());
                let start = Instant::now();
                let output = run(input);
                let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                assert!(output.report.estimator.is_exact);
                assert!(output.bytes.len() <= bytes.len());
                assert!(output.report.compressed_tokens <= output.report.original_tokens);
                assert!(
                    !output
                        .bytes
                        .windows(credential.len())
                        .any(|part| part == credential.as_bytes())
                );
                assert!(serde_json::from_slice::<serde_json::Value>(&output.bytes).is_ok());
                json!({
                    "elapsed_ms": elapsed_ms,
                    "within_tolerance": elapsed_ms <= ceiling_ms,
                    "bypass": output.report.bypass.map(|b| b.reason),
                    "output_is_input": output.bytes == bytes,
                    "output_bytes": output.bytes.len(),
                    "original_tokens": output.report.original_tokens,
                    "output_tokens": output.report.compressed_tokens,
                })
            })
            .collect();
        let count_start = Instant::now();
        let exact_input_tokens = estimator.count_bytes(&bytes);
        let input_count_ms = count_start.elapsed().as_secs_f64() * 1000.0;
        let memory = measure_memory_for_policy(CompressionInput::json(bytes.clone()), &policy);
        cases.push(json!({
            "layout": name,
            "input_bytes": bytes.len(),
            "input_sha256": hex_sha256(&bytes),
            "input_count_ms": input_count_ms,
            "exact_input_tokens": exact_input_tokens,
            "allocated_bytes": memory.allocated_bytes,
            "peak_additional_live_bytes": memory.peak_additional_live_bytes,
            "samples": samples,
        }));
    }
    println!(
        "{}",
        json!({"deadline_ms": deadline_ms, "ceiling_ms": ceiling_ms, "cases": cases})
    );
}

fn run_c24(config: C24Config) {
    use tokenfold_core::transforms::text_select;

    let estimator = configured_estimator();
    assert!(
        estimator.info().is_exact,
        "C24 requires the pinned tokenizer"
    );
    assert!(config.samples > 0, "C24 needs at least one timed sample");
    let mut passed = true;
    let mut cases = Vec::new();
    for (language, intro, filler, answer, ending, query) in [
        (
            "english",
            "Introduction.\r\n",
            "Warehouse staff sort envelopes by destination. The afternoon shift logs the weather.\r\n",
            "The escalation port is 4821.\r\n",
            "Closing notes.\r\n",
            "What is the escalation port?",
        ),
        (
            "cjk",
            "導言。\r\n",
            "港口有許多貨船。下午的工作人員整理文件。物流部門記錄當地天氣。\r\n",
            "工單的重試延遲為七秒。\r\n",
            "完結。\r\n",
            "工單重試延遲多久？",
        ),
    ] {
        let fixed = intro.chars().count() + answer.chars().count() + ending.chars().count();
        let available = config
            .input_chars
            .checked_sub(fixed)
            .expect("C24 fixture fits");
        let filler_chars = filler.chars().count();
        let repeats = available / filler_chars;
        let input = format!(
            "{intro}{}{answer}{}{}{ending}",
            filler.repeat(repeats / 2),
            filler.repeat(repeats - repeats / 2),
            " ".repeat(available % filler_chars),
        );
        assert_eq!(input.chars().count(), config.input_chars);
        let budget = input.len() * 3 / 10;
        let mut select_ms = Vec::with_capacity(config.samples);
        let mut count_ms = Vec::with_capacity(config.samples);
        let mut counted = None;
        for i in 0..(config.samples + 3) {
            let start = Instant::now();
            let spans = text_select::select(&input, query, budget).expect("visible selection");
            let selection = start.elapsed().as_secs_f64() * 1000.0;
            let visible: String = spans
                .into_iter()
                .filter(|span| span.keep)
                .map(|span| &input[span.range])
                .collect();
            let tokens = estimator.count_bytes(visible.as_bytes());
            let with_count = start.elapsed().as_secs_f64() * 1000.0;
            assert!(visible.len() <= budget && visible.contains(answer));
            assert!(visible.starts_with(intro) && visible.ends_with(ending));
            let output = (tokens, hex_sha256(visible.as_bytes()));
            if let Some(previous) = &counted {
                assert_eq!(&output, previous, "C24 selection must not drift");
            }
            counted = Some(output);
            if i >= 3 {
                select_ms.push(selection);
                count_ms.push(with_count);
            }
        }
        select_ms.sort_by(f64::total_cmp);
        count_ms.sort_by(f64::total_cmp);
        let p95 = (config.samples * 95).div_ceil(100) - 1;
        passed &=
            select_ms[p95] < config.selection_p95_ms && count_ms[p95] < config.with_count_p95_ms;
        let (visible_tokens, visible_sha256) = counted.expect("C24 completed samples");
        cases.push(json!({
            "language": language,
            "input_bytes": input.len(),
            "input_sha256": hex_sha256(input.as_bytes()),
            "visible_budget_bytes": budget,
            "visible_tokens": visible_tokens,
            "visible_sha256": visible_sha256,
            "selection_p95_ms": select_ms[p95],
            "selection_and_count_p95_ms": count_ms[p95],
        }));
    }
    println!(
        "{}",
        json!({
            "schema_version": "1.0",
            "profile": "c24",
            "input_chars": config.input_chars,
            "samples": config.samples,
            "estimator": estimator.info(),
            "selection_p95_limit_ms": config.selection_p95_ms,
            "selection_and_count_p95_limit_ms": config.with_count_p95_ms,
            "cases": cases,
            "passed": passed,
        })
    );
    if !passed {
        eprintln!("C24 did not meet both planner latency targets");
        std::process::exit(1);
    }
}

fn main() {
    let thresholds = load_thresholds();
    let args: Vec<_> = std::env::args()
        .skip(1)
        .filter(|arg| !matches!(arg.as_str(), "--bench" | "--test"))
        .collect();
    if !args.is_empty() {
        if args.as_slice() == ["--deadline-probe"] {
            run_deadline_probe();
            return;
        }
        if args.as_slice() == ["--transforms"] {
            transforms::run(thresholds.transform_p95_ms);
            return;
        }
        if args.as_slice() == ["--c24"] {
            run_c24(thresholds.c24);
            return;
        }
        if args.as_slice() == ["--c13-preview"] {
            #[cfg(feature = "tiktoken")]
            {
                c13::assert_preview_gate();
                return;
            }
            #[cfg(not(feature = "tiktoken"))]
            {
                eprintln!("C13 preview requires the pinned tiktoken estimator");
                std::process::exit(2);
            }
        }
        if let [flag, seed] = args.as_slice()
            && let Ok(seed) = seed.parse()
        {
            if flag == "--seed" {
                run_seeded(seed, thresholds);
                return;
            }
            if flag == "--c10" {
                run_c10(seed, thresholds.c10);
                return;
            }
            if flag == "--c13-durable" && (1..=21).contains(&seed) {
                #[cfg(feature = "tiktoken")]
                {
                    c13::measure_request_modes(&[(Fidelity::Reversible, false)], seed as usize);
                    return;
                }
                #[cfg(not(feature = "tiktoken"))]
                {
                    eprintln!("C13 durable probe requires the pinned tiktoken estimator");
                    std::process::exit(2);
                }
            }
        }
        eprintln!(
            "usage: compression_bench [--seed <n> | --c10 <n> | --c13-preview | --c13-durable <1..=21> | --c24 | --transforms | --deadline-probe]"
        );
        std::process::exit(2);
    }

    let command_output = command_output_fixture(900_000, 0);
    let structured_json = structured_json_fixture(1_800_000, 0);

    let policy = balanced_policy();
    let (command, _) = measure(
        &command_output,
        CompressionInput::command_output,
        15,
        &policy,
    );
    let (structured, report) =
        measure(&structured_json, CompressionInput::openai_json, 15, &policy);
    let command_p95 = command.p95_ms;
    let json_p95 = structured.p95_ms;
    let json_savings_ratio = report.savings_ratio;
    let bytes_allocated =
        measure_memory(&structured_json, CompressionInput::openai_json).allocated_bytes;

    println!(
        "command_output_under_1mb_p95_ms = {command_p95:.3} (threshold {})",
        thresholds.thresholds.command_output_under_1mb_p95_ms
    );
    println!(
        "structured_json_under_2mb_p95_ms = {json_p95:.3} (threshold {})",
        thresholds.thresholds.structured_json_under_2mb_p95_ms
    );
    println!(
        "bytes_allocated_per_call (structured_json) = {bytes_allocated} (threshold {})",
        thresholds.thresholds.max_bytes_allocated_per_call
    );
    println!(
        "exact_token_savings_ratio (structured_json) = {json_savings_ratio:.4} (threshold {})",
        thresholds.thresholds.min_exact_token_savings_ratio
    );

    let mut failures = Vec::new();
    if command_p95 > thresholds.thresholds.command_output_under_1mb_p95_ms {
        failures.push(format!(
            "command_output_under_1mb_p95_ms regressed: {command_p95:.3}ms > {:.3}ms",
            thresholds.thresholds.command_output_under_1mb_p95_ms
        ));
    }
    if json_p95 > thresholds.thresholds.structured_json_under_2mb_p95_ms {
        failures.push(format!(
            "structured_json_under_2mb_p95_ms regressed: {json_p95:.3}ms > {:.3}ms",
            thresholds.thresholds.structured_json_under_2mb_p95_ms
        ));
    }
    if bytes_allocated > thresholds.thresholds.max_bytes_allocated_per_call {
        failures.push(format!(
            "max_bytes_allocated_per_call regressed: {bytes_allocated} > {}",
            thresholds.thresholds.max_bytes_allocated_per_call
        ));
    }
    if json_savings_ratio < thresholds.thresholds.min_exact_token_savings_ratio {
        failures.push(format!(
            "min_exact_token_savings_ratio regressed: {json_savings_ratio:.4} < {:.4}",
            thresholds.thresholds.min_exact_token_savings_ratio
        ));
    }

    if !failures.is_empty() {
        for f in &failures {
            eprintln!("REGRESSION: {f}");
        }
        std::process::exit(1);
    }
}
