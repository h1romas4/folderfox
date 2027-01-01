//! Exchange one AV1 picture with an isolated --av1 subprocess.
//! The parent keeps the child handle available for cancellation while the
//! helper thread does blocking pipe I/O.
use std::io::{self, Read, Write};
use std::process::Child;
use std::time::{Duration, Instant};

const MAX_INPUT: usize = 512 << 20;
const MAX_OUTPUT: u64 = 20 + 100_000_000 * 3 * 2;

fn exchange(mut stdin: impl Write, stdout: impl Read, obu: &[u8], limit: u64) -> io::Result<Vec<u8>> {
    if obu.is_empty() || obu.len() > MAX_INPUT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    stdin.write_all(obu)?;
    drop(stdin);
    let mut out = Vec::new();
    stdout.take(limit + 1).read_to_end(&mut out)?;
    if out.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if out.len() < 21 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(out)
}

pub fn decode(mut child: Child, obu: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + timeout;
    std::thread::scope(|scope| {
        let mut run = || -> io::Result<Vec<u8>> {
            let stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
            let stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new().name("av1-pipes".into()).spawn_scoped(scope, move || {
                let _ = tx.send(exchange(stdin, stdout, obu, MAX_OUTPUT));
            })?;
            let out = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|e| match e {
                std::sync::mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                std::sync::mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe,
            })??;
            loop {
                if let Some(status) = child.try_wait()? {
                    return if status.success() { Ok(out) } else { Err(io::ErrorKind::InvalidData.into()) };
                }
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let result = run();
        if result.is_err() {
            // Close the other ends of both pipes before joining the I/O thread.
            let _ = child.kill();
            let _ = child.wait();
        }
        result.map_err(|e| format!("AV1: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn rejects_failed_decoder_and_timeout() {
        use std::process::{Command, Stdio};
        let child = |command: &str| {
            Command::new("sh").args(["-c", command]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap()
        };
        let start = Instant::now();
        assert!(decode(child("exec sleep 20"), &[1], Duration::from_millis(100)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(decode(child("cat >/dev/null && printf 123456789012345678901 && exit 1"), &[1], Duration::from_secs(5)).is_err());
    }

    #[test]
    fn refuses_short_oversized_and_unwritten_data() {
        let output = [0; 21];
        assert_eq!(exchange(io::sink(), &output[..], &[1], 21).unwrap(), output);
        assert_eq!(exchange(io::sink(), &output[..], &[1], 20).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(exchange(io::sink(), &output[..20], &[1], 21).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(exchange(&mut [][..], &output[..], &[1], 21).unwrap_err().kind(), io::ErrorKind::WriteZero);
    }
}
