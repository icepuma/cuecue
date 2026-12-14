//! CPU samples and heap allocation stacks in the pprof profile format.
use crate::{Cli, Fail, Result};
use flate2::{Compression, write::GzEncoder};
use pprof::protos::{Function, Line, Location, Message, Profile, Sample, ValueType};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::sync::{LazyLock, Mutex};
use tracking_allocator::{AllocationGroupId, AllocationRegistry, AllocationTracker};

fn create(path: &str, kind: &str) -> Result<File> {
    File::create(path).map_err(|e| {
        Fail::new(format!(
            "could not create {kind} profile: open {path}: {}",
            crate::os_err(&e)
        ))
    })
}

fn write(file: File, kind: &str, profile: &Profile) -> Result<()> {
    let mut enc = GzEncoder::new(file, Compression::fast());
    enc.write_all(&profile.encode_to_vec())
        .and_then(|()| enc.finish())
        .map_err(|e| Fail::new(format!("could not write {kind} profile: {e}")))?;
    Ok(())
}

pub(super) fn run(mut cli: Cli) -> Result<()> {
    let cpu = if cli.cpuprofile.is_empty() {
        None
    } else {
        let file = create(&cli.cpuprofile, "CPU")?;
        let guard = pprof::ProfilerGuard::new(100)
            .map_err(|e| Fail::new(format!("could not start CPU profile: {e}")))?;
        Some((guard, file))
    };
    let memory = std::mem::take(&mut cli.memprofile);
    if !memory.is_empty() {
        AllocationRegistry::set_global_tracker(Tracker)
            .map_err(|_| Fail::new("could not start memory profile: tracker already installed"))?;
        AllocationRegistry::enable_tracking();
    }
    let result = crate::run_cmd(cli);
    if !memory.is_empty() {
        AllocationRegistry::disable_tracking();
    }
    if let Some((guard, file)) = cpu {
        let report = guard
            .report()
            .frames_post_processor(|stack| {
                // Some unwinders include the SIGPROF handler itself.
                if let Some(last) = stack.frames.iter().rposition(|frame| {
                    frame
                        .iter()
                        .any(|sym| sym.name().contains("pprof::profiler::perf_signal_handler"))
                }) {
                    stack.frames.drain(..=last);
                }
            })
            .build()
            .and_then(|r| r.pprof())
            .map_err(|e| Fail::new(format!("could not write CPU profile: {e}")))?;
        drop(guard);
        write(file, "CPU", &report)?;
    }
    if !memory.is_empty() {
        let file = create(&memory, "memory")?;
        let heap = std::mem::take(
            &mut *HEAP
                .lock()
                .map_err(|_| Fail::new("memory profile lock poisoned"))?,
        );
        write(file, "memory", &heap.profile())?;
    }
    result
}

struct Tracker;
static HEAP: LazyLock<Mutex<Heap>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Heap {
    // Each distinct stack has total objects/bytes and live objects/bytes.
    stacks: HashMap<Vec<usize>, usize>,
    counts: Vec<[i64; 4]>,
    live: HashMap<usize, usize>,
}

impl AllocationTracker for Tracker {
    fn allocated(&self, addr: usize, size: usize, _: usize, _: AllocationGroupId) {
        // The registry suppresses reentrant callbacks. Resolve symbols only
        // after tracing stops, outside allocator locks.
        let mut stack = Vec::new();
        backtrace::trace(|frame| {
            stack.push(frame.ip() as usize);
            true
        });
        let Ok(mut heap) = HEAP.lock() else { return };
        let index = heap.stacks.len();
        let id = *heap.stacks.entry(stack).or_insert(index);
        if id == index {
            heap.counts.push([0; 4]);
        }
        heap.live.insert(addr, id);
        let counts = &mut heap.counts[id];
        counts[0] += 1;
        counts[1] += size.cast_signed() as i64;
        counts[2] += 1;
        counts[3] += size.cast_signed() as i64;
    }
    fn deallocated(
        &self,
        addr: usize,
        size: usize,
        _: usize,
        _: AllocationGroupId,
        _: AllocationGroupId,
    ) {
        if let Ok(mut heap) = HEAP.lock()
            && let Some(id) = heap.live.remove(&addr)
        {
            heap.counts[id][2] -= 1;
            heap.counts[id][3] -= size.cast_signed() as i64;
        }
    }
}

impl Heap {
    fn profile(self) -> Profile {
        let mut profile = Profile {
            string_table: [
                "",
                "count",
                "bytes",
                "alloc_objects",
                "alloc_space",
                "inuse_objects",
                "inuse_space",
            ]
            .map(str::to_owned)
            .into(),
            sample_type: vec![
                ValueType { ty: 3, unit: 1 },
                ValueType { ty: 4, unit: 2 },
                ValueType { ty: 5, unit: 1 },
                ValueType { ty: 6, unit: 2 },
            ],
            ..Profile::default()
        };
        let mut locations = HashMap::new();
        for (stack, id) in self.stacks {
            let mut location_id = Vec::new();
            for ip in stack {
                let (loc, hook) = *locations
                    .entry(ip)
                    .or_insert_with(|| location(&mut profile, ip));
                // Remove the trace machinery through the allocation hook.
                if hook {
                    location_id.clear();
                } else {
                    location_id.push(loc);
                }
            }
            profile.sample.push(Sample {
                location_id,
                value: self.counts[id].to_vec(),
                ..Sample::default()
            });
        }
        profile
    }
}

fn location(profile: &mut Profile, ip: usize) -> (u64, bool) {
    let mut hook = false;
    let id = profile.location.len() as u64 + 1;
    let mut line = vec![];
    backtrace::resolve(ip as *mut _, |symbol| {
        let Some(name) = symbol.name() else { return };
        let function_id = profile.function.len() as u64 + 1;
        let name = format!("{name:#}");
        hook |= name.contains("tracking_allocator::")
            || name.contains("::__rust_alloc")
            || name.contains("::__rust_realloc");
        profile.string_table.push(name);
        let index = profile.string_table.len().cast_signed() as i64 - 1;
        profile.string_table.push(
            symbol
                .filename()
                .map_or_else(String::new, |p| p.display().to_string()),
        );
        profile.function.push(Function {
            id: function_id,
            name: index,
            system_name: index,
            filename: index + 1,
            ..Function::default()
        });
        line.push(Line {
            function_id,
            line: i64::from(symbol.lineno().unwrap_or_default()),
        });
    });
    profile.location.push(Location {
        id,
        address: ip as u64,
        line,
        ..Location::default()
    });
    (id, hook)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heap_reports_total_and_live_bytes_separately() {
        const GROUP: AllocationGroupId = AllocationGroupId::ROOT;
        Tracker.allocated(1, 123, 128, GROUP);
        Tracker.allocated(2, 234, 240, GROUP);
        Tracker.deallocated(1, 123, 128, GROUP, GROUP);
        let heap = std::mem::take(
            &mut *HEAP
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let profile = heap.profile();
        let mut totals = [0; 4];
        for sample in profile.sample {
            for (counter, value) in totals.iter_mut().zip(sample.value) {
                *counter += value;
            }
        }
        assert_eq!(totals, [2, 357, 1, 234]);
    }
}
