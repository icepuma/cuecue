use std::io::{self, Write as _};
use std::process::{Command, Output, Stdio};

pub(super) fn run_with_experiment(
    bin: &str,
    args: &[&str],
    input: &(impl AsRef<[u8]> + ?Sized),
    experiment: &str,
) -> io::Result<Output> {
    let mut child = Command::new(bin)
        .env("CUE_EXPERIMENT", experiment)
        .args(args)
        .env("CUE_REGISTRY", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Help and flag errors can close stdin before the write.
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(input.as_ref())
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e);
    }
    child.wait_with_output()
}
