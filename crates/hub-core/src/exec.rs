use std::process::Command;
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

#[derive(Debug, Error)]
pub enum ExecError {
    #[error("host offline: {0}")]
    Offline(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub trait Exec: Send {
    /// Run a bash script on this side.
    fn sh(&self, script: &str) -> Result<Output, ExecError>;
    /// Run a bash script feeding `input` on its stdin (large payloads such as patches).
    fn sh_input(&self, script: &str, input: &[u8]) -> Result<Output, ExecError>;
    fn host(&self) -> &str;
}

/// POSIX single-quote a value.
pub fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Quote a path but let a leading `~/` expand to $HOME on the target side.
pub fn qp(p: &str) -> String {
    if p == "~" {
        "\"$HOME\"".into()
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("\"$HOME\"/{}", q(rest))
    } else {
        q(p)
    }
}

fn run_with_input(mut cmd: Command, input: &[u8]) -> std::io::Result<std::process::Output> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    // scoped writer thread borrows `input` (no copy of large payloads)
    std::thread::scope(|s| {
        s.spawn(move || {
            let _ = stdin.write_all(input);
        });
        child.wait_with_output()
    })
}

fn to_output(o: std::process::Output) -> Output {
    Output {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

#[derive(Default)]
pub struct LocalExec {
    pub prelude: Vec<String>,
}

fn with_prelude(prelude: &[String], script: &str) -> String {
    let mut full = prelude.join("\n");
    full.push('\n');
    full.push_str(script);
    full
}

impl Exec for LocalExec {
    fn sh(&self, script: &str) -> Result<Output, ExecError> {
        let script = with_prelude(&self.prelude, script);
        let script = script.as_str();
        Ok(to_output(
            Command::new("bash").arg("-c").arg(script).output()?,
        ))
    }
    fn sh_input(&self, script: &str, input: &[u8]) -> Result<Output, ExecError> {
        let mut c = Command::new("bash");
        c.arg("-c").arg(with_prelude(&self.prelude, script));
        Ok(to_output(run_with_input(c, input)?))
    }
    fn host(&self) -> &str {
        "local"
    }
}

pub struct SshExec {
    pub host: String,
    pub prelude: Vec<String>,
}

impl SshExec {
    fn cmd(&self, script: &str) -> Command {
        let full = with_prelude(&self.prelude, script);
        let mut c = Command::new("ssh");
        c.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
            &self.host,
        ])
        .arg(format!("bash -c {}", q(&full)));
        c
    }

    fn finish(o: std::process::Output) -> Result<Output, ExecError> {
        let out = to_output(o);
        // ssh reserves 255 for its own (connection/auth) failures
        if out.code == 255 {
            return Err(ExecError::Offline(out.stderr.trim().to_string()));
        }
        Ok(out)
    }
}

impl Exec for SshExec {
    fn sh(&self, script: &str) -> Result<Output, ExecError> {
        Self::finish(self.cmd(script).output()?)
    }
    fn sh_input(&self, script: &str, input: &[u8]) -> Result<Output, ExecError> {
        Self::finish(run_with_input(self.cmd(script), input)?)
    }
    fn host(&self) -> &str {
        &self.host
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_roundtrip() {
        let o = LocalExec::default()
            .sh(&format!("printf %s {}", q("it's a \"x\" $HOME")))
            .unwrap();
        assert_eq!(o.stdout, "it's a \"x\" $HOME");
    }

    #[test]
    fn tilde_expands() {
        let o = LocalExec::default()
            .sh(&format!("printf %s {}", qp("~/a b")))
            .unwrap();
        assert_eq!(o.stdout, format!("{}/a b", std::env::var("HOME").unwrap()));
    }

    #[test]
    fn stdin_payload_is_delivered() {
        let big = "x".repeat(300_000);
        let o = LocalExec::default()
            .sh_input("wc -c", big.as_bytes())
            .unwrap();
        assert_eq!(o.stdout.trim(), "300000");
    }

    #[test]
    fn local_exit_code() {
        assert_eq!(LocalExec::default().sh("exit 3").unwrap().code, 3);
    }

    #[test]
    fn unreachable_host_is_offline() {
        let s = SshExec {
            host: "hub-work-nonexistent.invalid".into(),
            prelude: vec![],
        };
        let t = std::time::Instant::now();
        assert!(matches!(s.sh("true"), Err(ExecError::Offline(_))));
        assert!(t.elapsed().as_secs() < 8);
    }
}
