//! Generic REAL migration between any two installed agents, verified by
//! read-back. Prints the resume command.
//!
//!   cargo run -p portal-adapters --example migrate_any <src> <dst>        # candidates
//!   cargo run -p portal-adapters --example migrate_any <src> <dst> <id>   # migrate one
//!
//! Flags: `--dry-run` plans only; `--kind native|compacted|brief`;
//! `--target-store <dir>` writes into a sandbox store instead of the real one.

use std::sync::Arc;

use portal_core::adapter::{AgentAdapter, HostEnv, SessionLocator};
use portal_core::migration::engine::{self, BriefConfig};
use portal_core::migration::ledger::Ledger;
use portal_core::migration::types::MigrationKind;

fn main() {
    let mut dry_run = false;
    let mut kind = MigrationKind::Native;
    let mut target_store = None;
    let mut positional = Vec::new();
    let mut raw = std::env::args().skip(1);
    while let Some(arg) = raw.next() {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--kind" => {
                kind = match raw.next().as_deref() {
                    Some("native") => MigrationKind::Native,
                    Some("compacted") => MigrationKind::CompactedNative,
                    Some("brief") => MigrationKind::Brief,
                    other => panic!("unknown kind {other:?}"),
                }
            }
            "--target-store" => target_store = raw.next(),
            _ => positional.push(arg),
        }
    }
    let mut args = positional.into_iter();
    let (src, dst) = match (args.next(), args.next()) {
        (Some(s), Some(d)) => (s, d),
        _ => {
            eprintln!("usage: migrate_any <src-agent> <dst-agent> [session-id]");
            return;
        }
    };
    let session_id = args.next();

    let mut env = HostEnv::from_system();
    if let Some(dir) = target_store {
        std::fs::create_dir_all(&dir).expect("create target store");
        env.store_overrides.insert(dst.clone(), dir.into());
    }
    let adapters = portal_adapters::builtin_adapters();
    let find = |id: &str| -> Arc<dyn AgentAdapter> {
        adapters
            .iter()
            .find(|a| a.id() == id)
            .cloned()
            .unwrap_or_else(|| {
                panic!("unknown agent '{id}'");
            })
    };
    let source = find(&src);
    let target = find(&dst);
    let source_inst = source.detect(&env).expect("source not detected");
    let target_inst = target.detect(&env).expect("target not detected");

    let Some(id) = session_id else {
        let mut all: Vec<_> = source
            .snapshot(&source_inst)
            .expect("snapshot")
            .into_iter()
            .flat_map(|(_, s)| s)
            .filter(|s| !s.maybe_live && s.message_count.unwrap_or(0) > 3)
            .collect();
        all.sort_by_key(|s| s.message_count.unwrap_or(0));
        println!("smallest {src} sessions:");
        for s in all.iter().take(10) {
            println!(
                "  {} | {} msgs | {} | {}",
                s.native_id,
                s.message_count.unwrap_or(0),
                s.cwd.as_deref().unwrap_or("?"),
                s.title.as_deref().unwrap_or("(untitled)")
            );
        }
        return;
    };

    println!("planning {src} -> {dst} of {id} ...");
    let started = std::time::Instant::now();
    let planned = engine::plan(
        &source,
        &source_inst,
        &target,
        &target_inst,
        &SessionLocator {
            native_id: id,
            store_path: None,
        },
        kind,
        &BriefConfig::default(),
    )
    .expect("plan");
    println!("  planned in {:.1}s", started.elapsed().as_secs_f32());
    println!(
        "  tokens: ~{} to load (~{} in the source transcript), target window {:?}",
        planned.report.estimated_tokens,
        planned.report.original_estimated_tokens,
        planned.report.target_context_tokens
    );
    for w in &planned.report.warnings {
        println!("  warning: {w}");
    }
    println!("  title: {:?}", planned.report.source_title);
    println!(
        "  cwd: {} | turns: {}",
        planned.report.cwd, planned.report.turn_count
    );
    println!("  census: {:?}", planned.report.census);
    for l in &planned.report.predicted_losses {
        println!("  loss [{:?}]: {}", l.code, l.detail);
    }

    if dry_run {
        if let Some(brief) = &planned.report.brief_preview {
            println!("\n{brief}");
        }
        return;
    }

    let ledger = Ledger::new(std::env::temp_dir().join("agent-portal-smoke"));
    let result = engine::execute(&planned, &target, &target_inst, &ledger).expect("execute");
    println!("\nMIGRATED OK");
    if let Some(v) = &result.verify {
        println!("  verify: {:?} over {} blocks", v.grade, v.compared_blocks);
    }
    println!("  target: {}", result.target_path);
    println!("  new id: {}", result.target_native_id);
    println!("  resume: {}", result.resume_command.display());
}
