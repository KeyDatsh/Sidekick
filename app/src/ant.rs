//! Signing in to Claude through the `ant` CLI: `ant` on Windows, else the one in WSL.
//! The login runs `ant auth login --no-browser`: it prints the authorize link to stderr and reads the
//! code the page shows from stdin, so the app opens the link and passes the code the user pastes.

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// WSL may have to start first.
const LINK_TIMEOUT: Duration = Duration::from_secs(60);
const CODE_TIMEOUT: Duration = Duration::from_secs(60);

fn command(windows: bool, args: &[&str]) -> Command {
    let mut cmd = if windows {
        Command::new("ant")
    } else {
        let mut c = Command::new("wsl.exe");
        c.args(["-e", "ant"]);
        c
    };
    cmd.args(args)
        // A key in the environment would shadow the profile.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Runs `ant` with `args`, on Windows if it is there, else in WSL. None: no `ant` anywhere.
fn run(args: &[&str]) -> Option<std::process::Output> {
    [true, false].into_iter().find_map(|windows| {
        let out = command(windows, args).output().ok()?;
        // wsl.exe runs even without `ant` inside, and then fails.
        (windows || out.status.success() || !out.stdout.is_empty()).then_some(out)
    })
}

/// Whether `ant` is installed on Windows (true) or only in WSL (false).
fn where_installed() -> Option<bool> {
    [true, false].into_iter().find(|&windows| {
        command(windows, &["--version"]).output().is_ok_and(|o| o.status.success())
    })
}

pub fn installed() -> bool {
    where_installed().is_some()
}

/// The active profile's token. `print-credentials` refreshes it when it is about to expire;
/// None also when the login itself has expired.
pub fn token() -> Option<String> {
    let out = run(&["auth", "print-credentials", "--access-token"])?;
    let token = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && token.starts_with("sk-ant-")).then_some(token)
}

/// A login waiting for the code from the browser.
pub struct Login {
    child: Child,
    /// Everything `ant` printed, for the result and errors.
    log: Arc<Mutex<String>>,
}

impl Drop for Login {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect(stream: impl Read + Send + 'static, log: Arc<Mutex<String>>, link: Option<mpsc::Sender<String>>) {
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if let Some(tx) = &link {
                if let Some(url) = line.split_whitespace().find(|w| w.starts_with("https://") && w.contains("/oauth/authorize")) {
                    let _ = tx.send(url.to_owned());
                }
            }
            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
            log.push_str(&line);
            log.push('\n');
        }
    });
}

fn last_line(log: &Mutex<String>) -> String {
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    log.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned()
}

/// Starts the login and opens the authorize link in the browser. Returns the link too, in case
/// the browser did not open.
pub fn start() -> Result<(Login, String), String> {
    let (login, url) = spawn()?;
    // rundll32 takes the link as is: through cmd, `&` would split it.
    let _ = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", &url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    Ok((login, url))
}

/// Starts `ant auth login` and waits for its authorize link.
fn spawn() -> Result<(Login, String), String> {
    let windows = where_installed().ok_or("ant is not installed in Windows or in WSL.")?;
    let mut child = command(windows, &["auth", "login", "--no-browser"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start ant: {e}"))?;
    let log = Arc::new(Mutex::new(String::new()));
    let (tx, rx) = mpsc::channel();
    collect(child.stdout.take().unwrap(), log.clone(), Some(tx.clone()));
    collect(child.stderr.take().unwrap(), log.clone(), Some(tx));
    let login = Login { child, log };
    let url = rx.recv_timeout(LINK_TIMEOUT).map_err(|_| match last_line(&login.log) {
        line if line.is_empty() => "ant gave no sign-in link.".to_owned(),
        line => format!("ant gave no sign-in link: {line}"),
    })?;
    Ok((login, url))
}

impl Login {
    /// Passes the code from the browser page. Returns the line saying who is logged in.
    pub fn finish(mut self, code: &str) -> Result<String, String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("Paste the code from the sign-in page.".into());
        }
        let mut stdin = self.child.stdin.take().ok_or("Sign-in is already finished.")?;
        writeln!(stdin, "{code}").map_err(|e| format!("ant did not accept the code: {e}"))?;
        drop(stdin);
        let started = Instant::now();
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < CODE_TIMEOUT => thread::sleep(Duration::from_millis(200)),
                Ok(None) => return Err("ant did not respond to the code.".into()),
                Err(e) => return Err(e.to_string()),
            }
        };
        // Let the reader threads take the last lines.
        thread::sleep(Duration::from_millis(200));
        if !status.success() {
            let line = last_line(&self.log);
            if line.contains("invalid_grant") {
                return Err("The code did not work. Click “Sign in” again and paste a new code.".into());
            }
            return Err(format!("Sign-in failed: {}", line.trim_start_matches("Code:").trim()));
        }
        let log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let who = log.lines().find(|l| l.contains("Logged in")).unwrap_or("Signed in.");
        Ok(who.trim().trim_start_matches('✓').trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Starts a real login without opening the browser, then stops it; the profile stays as it was:
    /// `cargo test ant::tests::real_login_link -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_login_link() {
        let (login, url) = spawn().unwrap();
        assert!(url.starts_with("https://") && url.contains("code_challenge="), "{url}");
        println!("link ok, {} chars", url.len());
        // A wrong code must come back as an error, not hang.
        let error = login.finish("not-a-real-code").unwrap_err();
        println!("wrong code: {error}");
        assert!(token().is_some(), "the old login must survive a failed one");
    }
}
