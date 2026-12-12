//! Runs a `cuecue` process with a time limit, so a hang fails one test instead of
//! blocking the suite. Each process runs in its own process group, which is killed when the
//! process exits, times out or is dropped, so nothing it started (an `sh -c` wrapper's
//! command, `cue cmd` tasks) outlives the test.

use std::io::{Read, Write as _};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Per-invocation limit.
const LIMIT: Duration = Duration::from_secs(20);

/// Runs `cmd` (stdout and stderr captured), writing `stdin` to it if given; kills it after
/// [`LIMIT`].
#[allow(dead_code)] // `script` spawns and waits itself
pub(crate) fn output(cmd: &mut Command, stdin: Option<&str>) -> Result<Output, String> {
    spawn(cmd, stdin)?.wait()
}

/// A captured output stream that can be read while the process runs (testscript's
/// `backgroundOutput`): the bytes so far, and whether the stream has ended.
#[derive(Default)]
pub(crate) struct Stream {
    state: Mutex<(Vec<u8>, bool)>,
    more: Condvar,
}

impl Stream {
    fn pump(&self, mut r: impl Read) {
        let mut chunk = [0; 4096];
        loop {
            let n = r.read(&mut chunk).unwrap_or(0);
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if n == 0 {
                st.1 = true;
            } else {
                st.0.extend_from_slice(&chunk[..n]);
            }
            self.more.notify_all();
            if n == 0 {
                return;
            }
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .clone()
    }

    #[allow(dead_code)] // `export_corpus` only collects output
    /// `waitmatch`: blocks until a line matching `re` is written and returns its submatches;
    /// `Ok(None)` if the stream ends first, `Err` at the time limit.
    pub(crate) fn wait_line(&self, re: &regex::Regex) -> Result<Option<Vec<String>>, String> {
        let deadline = Instant::now() + LIMIT;
        let mut off = 0;
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            // Complete lines, then at the end a final unterminated one (`bufio.Scanner`).
            while let Some(i) = st.0[off..].iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&st.0[off..off + i]).into_owned();
                off += i + 1;
                if let Some(m) = submatches(re, &line) {
                    return Ok(Some(m));
                }
            }
            if st.1 {
                let rest = String::from_utf8_lossy(&st.0[off..]).into_owned();
                return Ok((!rest.is_empty()).then(|| submatches(re, &rest)).flatten());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timed out after {}s", LIMIT.as_secs()));
            }
            st = self
                .more
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[allow(dead_code)] // only `waitmatch` uses it
fn submatches(re: &regex::Regex, line: &str) -> Option<Vec<String>> {
    re.captures(line).map(|c| {
        c.iter()
            .skip(1)
            .map(|m| m.map_or_default(|m| m.as_str().to_owned()))
            .collect()
    })
}

/// A started process with its output being captured.
pub(crate) struct Running {
    child: Child,
    pub(crate) stdout: Arc<Stream>,
    pub(crate) stderr: Arc<Stream>,
    pumps: Vec<JoinHandle<()>>,
    start: Instant,
    /// `None` for the Go toolchain, which testscript runs with no per-command limit.
    limit: Option<Duration>,
}

/// Starts `cmd` (stdout and stderr captured), writing `stdin` to it if given; otherwise the
/// process reads the stdin set on `cmd`.
pub(crate) fn spawn(cmd: &mut Command, stdin: Option<&str>) -> Result<Running, String> {
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let (Some(s), Some(mut i)) = (stdin, child.stdin.take()) {
        let s = s.to_owned();
        std::thread::spawn(move || {
            let _ = i.write_all(s.as_bytes());
        });
    }
    let (stdout, stderr) = (Arc::new(Stream::default()), Arc::new(Stream::default()));
    let mut pumps = Vec::new();
    if let Some(r) = child.stdout.take() {
        let s = stdout.clone();
        pumps.push(std::thread::spawn(move || s.pump(r)));
    }
    if let Some(r) = child.stderr.take() {
        let s = stderr.clone();
        pumps.push(std::thread::spawn(move || s.pump(r)));
    }
    Ok(Running {
        child,
        stdout,
        stderr,
        pumps,
        start: Instant::now(),
        limit: Some(LIMIT),
    })
}

impl Running {
    /// Drops the per-invocation limit: `go build` compiles into a cold cache and testscript
    /// gives the Go toolchain no per-command limit (the test's own timeout still applies).
    #[allow(dead_code)] // `export_corpus` never runs the Go toolchain
    pub(crate) fn unlimited(mut self) -> Self {
        self.limit = None;
        self
    }

    /// Waits for the process to exit, killing it [`LIMIT`] after it started.
    pub(crate) fn wait(mut self) -> Result<Output, String> {
        let status = loop {
            if let Some(s) = self.child.try_wait().map_err(|e| e.to_string())? {
                break s;
            }
            if self.limit.is_some_and(|l| self.start.elapsed() > l) {
                self.stop();
                return Err(format!("timed out after {}s", LIMIT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        // What the process left running would also hold the output pipes open.
        kill_group(&self.child);
        for p in self.pumps.drain(..) {
            let _ = p.join();
        }
        Ok(Output {
            status,
            stdout: self.stdout.bytes(),
            stderr: self.stderr.bytes(),
        })
    }

    /// Stops the process; its status no longer matters.
    #[allow(dead_code)] // `export_corpus` only collects output
    pub(crate) fn kill(mut self) {
        self.stop();
        for p in self.pumps.drain(..) {
            let _ = p.join();
        }
    }

    /// Kills the process and its group, and reaps the process.
    fn stop(&mut self) {
        kill_group(&self.child);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Kills the process group `child` leads (`kill -KILL -pgid`).
// ponytail: after `child` is reaped its id could in principle be reused as a new group's id;
// use `waitid(WNOWAIT)` through libc if that ever matters.
fn kill_group(child: &Child) {
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stderr(Stdio::null())
        .status();
    #[cfg(not(unix))]
    let _ = child;
}

#[cfg(all(test, unix))]
// `script` runs without libtest's harness, which drops `#[test]` functions; `export_corpus`
// runs this test.
#[allow(unused_imports)]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A process the child started in the background is gone once the child has exited.
    #[test]
    fn grandchild_is_killed() {
        let o = super::output(
            Command::new("sh").args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"]),
            None,
        )
        .expect("sh runs");
        let pid = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        let alive = || {
            Command::new("kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        // Orphaned, it is reaped by init shortly after it dies.
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "grandchild {pid} survived");
    }
}
