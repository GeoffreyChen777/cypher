//! Times progress readings the way a run's narration clock asks for them
//! (`docs/development/progress-model-service.md` has the numbers).
//!
//! It builds the production registry over a staged Runtime and an agent dir
//! of the caller's (no secrets: point its `models.json` at a local
//! OpenAI-compatible endpoint), then asks `BENCH_N` readings one after the
//! other and prints each one's wall time. Spawn vs model time comes from the
//! endpoint's own log (request arrival), processes from a `ps` sampler.
//!
//! ```sh
//! BENCH_RUNTIME=<staged runtime> BENCH_ROOT=<dir holding agent/> \
//! BENCH_MODEL=fake/fake-large BENCH_N=6 [BENCH_TITLE_MODEL=provider/model] \
//!   cargo run -p cypher-engine --example progress_reading_bench
//! ```

#![expect(clippy::print_stdout, reason = "a measurement tool prints its numbers")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cypher_engine::pi::runtime::PiRuntimePaths;
use cypher_proto::HarnessId;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

#[tokio::main]
async fn main() {
    if std::env::var_os("BENCH_TRACE").is_some() {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(std::io::stderr)
            .init();
    }
    let runtime = PathBuf::from(env("BENCH_RUNTIME"));
    let root = PathBuf::from(env("BENCH_ROOT"));
    let model = std::env::var("BENCH_MODEL").ok();
    // Settings → Titles' model, which readings share (unset: the default rule).
    let title_model = std::env::var("BENCH_TITLE_MODEL").ok();
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(5);
    let paths = PiRuntimePaths {
        root: root.clone(),
        current: runtime.clone(),
        executable: runtime.join("bin/pi"),
        npm_executable: runtime.join("bin/npm"),
        package_dir: runtime.join("pi"),
        agent_dir: root.join("agent"),
    };
    let registry = Arc::new(
        cypher_engine::registry::default_registry_with_bridge_and_runtime(
            root.join("sessions"),
            None,
            Some(paths),
        ),
    );
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.display().to_string();
    // The run's harness discovers its models once and keeps them, as a
    // long-lived engine's does: warm that first so it is not timed.
    let harness = registry.resolve(HarnessId::Pi).expect("Pi harness");
    let started = Instant::now();
    let models = harness.models().await.unwrap_or_default();
    println!(
        "discovery: {:?} in {:.2}s",
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        started.elapsed().as_secs_f64()
    );
    let prompt = format!(
        "{}<request>\n{}\n</request>\n<agent_activity>\n{}</agent_activity>\n",
        "Reply with ONLY one JSON object {\"percent\": <integer>, \"current\": \"...\", \
         \"next\": [...], \"steps_left\": <integer>}.\n",
        "Refactor the session module and add tests. ".repeat(20),
        "[Run] cargo test -p cypher-engine\noutput: running 120 tests\n".repeat(30),
    );
    for i in 0..n {
        let sent = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let at = Instant::now();
        let reading = cypher_engine::bench::progress_reading(
            &registry,
            title_model.as_deref(),
            HarnessId::Pi,
            model.as_deref(),
            &cwd,
            prompt.clone(),
        )
        .await;
        println!(
            "reading {i}: sent_at={:.3} total={:.3}s ok={}",
            sent.as_secs_f64(),
            at.elapsed().as_secs_f64(),
            reading.is_some()
        );
    }
    if let Some(service) = registry.model_service() {
        println!(
            "model service: {} start(s), pid now {:?}",
            service.starts(),
            service.pid().await
        );
    }
}
