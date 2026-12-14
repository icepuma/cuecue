//! `CUE_STATS_FILE` and `CUE_BENCH` (Go's `cmd/cue/cmd/root.go`): evaluation statistics with
//! the allocations and resource usage of the process.

use std::alloc::System;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::time::Instant;

use stats_alloc::{INSTRUMENTED_SYSTEM, StatsAlloc};

use crate::output::{Format, Sink};
use crate::{Fail, Result};

/// Counts allocations for `AllocBytes` and `AllocObjects` (Go's `runtime.MemStats`).
#[cfg_attr(not(unix), global_allocator)]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[cfg(unix)]
#[global_allocator]
static TRACKED: tracking_allocator::Allocator<&StatsAlloc<System>> =
    tracking_allocator::Allocator::from_allocator(GLOBAL);

/// Go's `Stats`: the evaluator's counters, the allocations and the process's resource
/// usage.
struct Stats {
    cue: cuecue::Stats,
    alloc_bytes: u64,
    alloc_objects: u64,
    proc: [(&'static str, u64); 3],
}

/// Go's `statsEncoder`: where `CUE_STATS_FILE` asks the stats to be written, by its
/// extension (JSON for `-`, which is stderr). `None` if it is unset.
pub(crate) fn encoder() -> Result<Option<Sink>> {
    let file = std::env::var("CUE_STATS_FILE").unwrap_or_default();
    if file.is_empty() {
        return Ok(None);
    }
    Sink::new(None, Some(&file), true, false, "export").map(Some)
}

/// Files supplied only by the script runner, like Go's testing.Testing branch.
#[derive(Debug, Default)]
pub struct StatsFiles {
    pub memory: Option<OsString>,
    pub usage: Option<OsString>,
}

fn fetch(files: &StatsFiles) -> Result<Stats> {
    let mut s = Stats {
        cue: cuecue::total_stats(),
        alloc_bytes: 0,
        alloc_objects: 0,
        proc: [("UserNano", 0), ("SysNano", 0), ("MaxRssBytes", 0)],
    };
    if let Some(m) = mock(files.memory.as_deref())? {
        s.alloc_bytes = field(&m, "TotalAlloc")?;
        s.alloc_objects = field(&m, "Mallocs")?;
    } else {
        let a = GLOBAL.stats();
        let grown = u64::try_from(a.bytes_reallocated.max(0)).unwrap_or(0);
        s.alloc_bytes = a.bytes_allocated as u64 + grown;
        s.alloc_objects = (a.allocations + a.reallocations) as u64;
    }
    if let Some(m) = mock(files.usage.as_deref())? {
        for (k, v) in &mut s.proc {
            *v = field(&m, k)?;
        }
    } else {
        s.proc = proc_stats();
    }
    Ok(s)
}

/// Read a counter file when the test supplies one.
fn mock(file: Option<&std::ffi::OsStr>) -> Result<Option<String>> {
    let Some(name) = file.filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    std::fs::read_to_string(name)
        .map(Some)
        .map_err(|e| Fail::new(format!("{}: {}", name.display(), crate::os_err(&e))))
}

/// The unsigned integer field `name` of JSON object `text`, 0 if missing (Go's
/// `json.Unmarshal` into a struct).
fn field(text: &str, name: &str) -> Result<u64> {
    let d = cuecue_encoding::json::decode(text, cuecue_encoding::FileId(0))
        .map_err(|e| Fail::new(e.to_string()))?;
    let v = d
        .root()
        .into_iter()
        .flat_map(cuecue_encoding::NodeRef::entries)
        .find(|(k, _)| k.as_str() == Some(name))
        .map(|(_, v)| v.kind().clone());
    Ok(match v {
        Some(cuecue_encoding::Kind::Int(n)) => n.parse().unwrap_or(0),
        _ => 0,
    })
}

/// Go's `getProcStatsSelf`: user and system time and the peak resident set size, which Go
/// takes to be in KiB on every Unix.
#[cfg(unix)]
fn proc_stats() -> [(&'static str, u64); 3] {
    use nix::sys::resource::{UsageWho, getrusage};
    use nix::sys::time::TimeValLike as _;
    let (mut user, mut sys, mut rss) = (0, 0, 0);
    if let Ok(u) = getrusage(UsageWho::RUSAGE_SELF) {
        user = u64::try_from(u.user_time().num_nanoseconds()).unwrap_or(0);
        sys = u64::try_from(u.system_time().num_nanoseconds()).unwrap_or(0);
        rss = u64::try_from(u.max_rss()).unwrap_or(0) * 1024;
    }
    [("UserNano", user), ("SysNano", sys), ("MaxRssBytes", rss)]
}

/// Go reports no process stats off Unix.
#[cfg(not(unix))]
fn proc_stats() -> [(&'static str, u64); 3] {
    [("UserNano", 0), ("SysNano", 0), ("MaxRssBytes", 0)]
}

/// Writes the stats with `sink`, to stderr if it names no file.
pub(crate) fn write(sink: &Sink, files: &StatsFiles) -> Result<()> {
    let s = fetch(files)?;
    let mut json = String::from("{\"CUE\":{");
    for (i, (k, v)) in s.cue.fields().into_iter().enumerate() {
        let sep = if i > 0 { "," } else { "" };
        let _ = write!(json, "{sep}\"{k}\":{v}");
    }
    let _ = write!(
        json,
        "}},\"Go\":{{\"AllocBytes\":{},\"AllocObjects\":{}}},\"Proc\":{{",
        s.alloc_bytes, s.alloc_objects
    );
    for (i, (k, v)) in s.proc.iter().enumerate() {
        let sep = if i > 0 { "," } else { "" };
        let _ = write!(json, "{sep}\"{k}\":{v}");
    }
    json.push_str("}}");
    // Go encodes the stats as a CUE value (`ctx.Encode`), as `export` encodes one.
    let mut ctx = cuecue::Context::with_registry(cuecue::Registry::default());
    let v = ctx.compile_source("stats.json", &json)?;
    let text = if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.indent = "\t".into();
        sink.cue(&[ctx.print(v, &popts)]).into_bytes()
    } else {
        sink.encode(&[(String::new(), ctx.export(v)?)])?
    };
    if sink.file.is_some() {
        sink.write(&text)
    } else {
        use std::io::Write as _;
        std::io::stderr()
            .write_all(&text)
            .map_err(|e| Fail::new(e.to_string()))
    }
}

/// `CUE_BENCH=name`: like `go test -bench -benchmem`, the run prints only a benchmark result
/// line (Go's `Main`).
#[derive(Debug)]
pub(crate) struct Bench {
    name: String,
    start: Instant,
}

impl Bench {
    /// The benchmark `CUE_BENCH` names, started now. Other output to stdout is dropped.
    pub(crate) fn start() -> Option<Bench> {
        let name = std::env::var("CUE_BENCH").ok().filter(|n| !n.is_empty())?;
        crate::output::discard_stdout();
        Some(Bench {
            name,
            start: Instant::now(),
        })
    }

    /// Prints the result line.
    pub(crate) fn finish(&self, files: &StatsFiles) {
        let ns = self.start.elapsed().as_nanos();
        let Ok(s) = fetch(files) else { return };
        let [(_, user), (_, sys), (_, rss)] = s.proc;
        println!(
            "Benchmark{}\t1\t{ns} ns/op\t{} B/op\t{} allocs/op\t{rss} max-RSS-B/op\t{user} user-ns/op\t{sys} sys-ns/op",
            self.name, s.alloc_bytes, s.alloc_objects
        );
    }
}
