//! How long a running log's checkpoints take as it grows.
//!
//! `cargo run --release -p mirage-inspect --example checkpoint_bench [samples…]` writes logs of
//! 10, 100 and 500 samples (or the counts given), each sample holding about 400 KB of tool
//! results (five whole pages, as mirage returns them), and prints for each checkpoint policy the
//! total time, the slowest single sample, and the finished log's size. "default" is the
//! writer as `mirage run` uses it, "every 10" flushes after each tenth sample, as Inspect's
//! `log_buffer` of 10 does, and "never" makes no checkpoint before `finish`. Every policy's time
//! includes the uncompressed copy of each waiting sample the writer keeps beside the log
//! (`unflushed_path`). Logs go to a temporary directory in the system's temp folder.

use std::time::{Duration, Instant};

use mirage_inspect::{ChatMessage, EvalLogWriter, EvalPlan, EvalSample, EvalSpec, EvalStats, EvalStatus, Input, LogFinish, SampleId, Target};

const PAGE_BYTES: usize = 80_000;
const PAGES: usize = 5;

/// Text that compresses about as well as rendered pages do (zstd shrinks real samples 6–8×).
fn page(seed: u64) -> String {
    let mut words = Vec::new();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..4000 {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let len = 2 + (state >> 60) as usize % 8;
        words.push((0..len).map(|i| (b'a' + ((state >> (i * 5)) % 26) as u8) as char).collect::<String>());
    }
    let mut state = seed.wrapping_add(1);
    let mut out = String::with_capacity(PAGE_BYTES + 16);
    while out.len() < PAGE_BYTES {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        // Zipf-ish: small indexes far more often than large ones.
        let r = (state >> 33) as f64 / (1u64 << 31) as f64;
        let index = ((words.len() as f64).powf(r) as usize).min(words.len() - 1);
        out.push_str(&words[index]);
        out.push(if state.is_multiple_of(17) { '\n' } else { ' ' });
    }
    out
}

fn sample(n: usize) -> EvalSample {
    let mut messages = vec![ChatMessage::user("Search, then read the pages.")];
    for p in 0..PAGES {
        messages.push(ChatMessage::tool(page((n * PAGES + p) as u64), format!("toolu_{p}"), "web_fetch"));
    }
    messages.push(ChatMessage::assistant("Done.", Some("claude-haiku-5-5".into())));
    EvalSample { id: SampleId::from(format!("s{n}").as_str()), epoch: 1, input: Input::Text("Search.".into()), target: Target::One("t".into()), messages, ..Default::default() }
}

struct Outcome {
    total: Duration,
    slowest: Duration,
    size: u64,
}

/// Writes `count` samples, flushing after each `every`th of them, or when the writer itself does.
fn run(count: usize, samples: &[EvalSample], every: Option<usize>) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.eval");
    let started = Instant::now();
    let mut writer = EvalLogWriter::create(&path, EvalSpec::new("bench", "anthropic/claude-haiku-5-5"), EvalPlan::default()).unwrap();
    if every.is_some() {
        writer = writer.flush_every(usize::MAX);
    }
    let mut slowest = Duration::ZERO;
    for (n, template) in samples.iter().cycle().take(count).enumerate() {
        let sample = EvalSample { id: SampleId::from(format!("s{n}").as_str()), ..template.clone() };
        let one = Instant::now();
        writer.write_sample(&sample).unwrap();
        if every.is_some_and(|every| (n + 1).is_multiple_of(every)) {
            writer.flush().unwrap();
        }
        slowest = slowest.max(one.elapsed());
    }
    writer.finish(LogFinish { status: EvalStatus::Success, stats: EvalStats::default(), results: None, error: None, reductions: None }).unwrap();
    Outcome { total: started.elapsed(), slowest, size: std::fs::metadata(&path).unwrap().len() }
}

fn main() {
    let counts: Vec<usize> = std::env::args().skip(1).map(|a| a.parse().expect("a sample count")).collect();
    let counts = if counts.is_empty() { vec![10, 100, 500] } else { counts };
    // Distinct pages per sample for the first 20; later samples reuse them, which zstd can't
    // exploit across zip members, so each still costs its full compressed size.
    let samples: Vec<EvalSample> = (0..20).map(sample).collect();
    let raw = mirage_inspect::json::to_vec(&samples[0]).unwrap().len();
    println!("each sample: {} KB of JSON", raw / 1000);
    println!("{:>7}  {:>8}  {:>10}  {:>10}  {:>9}", "samples", "policy", "total", "slowest", "log");
    for &count in &counts {
        for (label, every) in [("default", None), ("every 10", Some(10)), ("never", Some(usize::MAX))] {
            let o = run(count, &samples, every);
            println!("{count:>7}  {label:>8}  {:>9.2}s  {:>8.1}ms  {:>7.1}MB", o.total.as_secs_f64(), o.slowest.as_secs_f64() * 1000.0, o.size as f64 / 1e6);
        }
    }
}
