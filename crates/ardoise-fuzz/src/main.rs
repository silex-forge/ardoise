//! Banc de fuzzing : `ardoise-fuzz <cible> [--seconds S] [--seed G] [--cases N]`,
//! `ardoise-fuzz --list`. Chaque cas est rejoué par sa graine.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ardoise_fuzz::rng::Rng;
use ardoise_fuzz::targets::{TARGETS, run};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--list") {
        for t in TARGETS {
            println!("{t}");
        }
        return ExitCode::SUCCESS;
    }
    let Some(target) = args.first().cloned() else {
        eprintln!("usage : ardoise-fuzz <cible> [--seconds S] [--seed G] [--cases N] | --list");
        return ExitCode::from(2);
    };
    if !TARGETS.contains(&target.as_str()) {
        eprintln!("cible inconnue : {target}");
        return ExitCode::from(2);
    }
    let mut seconds = 10u64;
    let mut seed: Option<u64> = None;
    let mut cases: Option<u64> = None;
    let mut it = args.iter().skip(1);
    while let Some(flag) = it.next() {
        let v = it.next().and_then(|s| s.parse::<u64>().ok());
        match (flag.as_str(), v) {
            ("--seconds", Some(v)) => seconds = v,
            ("--seed", Some(v)) => seed = Some(v),
            ("--cases", Some(v)) => cases = Some(v),
            _ => {
                eprintln!("option invalide : {flag}");
                return ExitCode::from(2);
            }
        }
    }
    // Une graine donnée sans nombre de cas : rejouer ce seul cas.
    if let (Some(s), None) = (seed, cases) {
        let o = run(&target, s);
        println!("{target} graine {s} : {}", o.label);
        return ExitCode::SUCCESS;
    }
    let mut master = Rng::new(seed.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs() ^ (u64::from(d.subsec_nanos()) << 20))
    }));
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut fields: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
    let mut n = 0u64;
    std::panic::set_hook(Box::new(|_| {}));
    loop {
        if cases.map_or(Instant::now() >= deadline, |c| n >= c) {
            break;
        }
        let s = master.next_u64();
        let t = target.clone();
        match std::panic::catch_unwind(move || run(&t, s)) {
            Ok(o) => {
                *counts.entry(o.label).or_default() += 1;
                if let Some(f) = o.field {
                    let e = fields.entry(f).or_default();
                    e.0 += 1;
                    e.1 += u64::from(o.detected);
                }
            }
            Err(p) => {
                let msg = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_string()))
                    .unwrap_or_default();
                eprintln!("ÉCHEC {target}, graine {s} : {msg}");
                eprintln!(
                    "rejouer : cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- {target} --seed {s}"
                );
                return ExitCode::FAILURE;
            }
        }
        n += 1;
    }
    println!("{target} : {n} cas");
    for (k, v) in &counts {
        println!("  {v:>8}  {k}");
    }
    if !fields.is_empty() {
        println!("  champs mutés : {} (cas, détectés)", fields.len());
        for (k, (c, d)) in &fields {
            println!("  {c:>8} {d:>8}  {k}");
        }
    }
    ExitCode::SUCCESS
}
