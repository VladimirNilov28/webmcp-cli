//! Start a Chromium-family browser with remote debugging and WebMCP enabled, using a
//! dedicated profile. Chrome 136+ ignores --remote-debugging-port on the default
//! profile, so a separate --user-data-dir is always used.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{Error, Result};

pub struct LaunchOpts {
    /// `chrome`, `edge`, or a path to an executable.
    pub browser: String,
    pub port: u16,
    pub profile: Option<PathBuf>,
    pub headless: bool,
    /// Pass --disable-gpu; works around GPU/network-service crashes seen in some sessions.
    pub disable_gpu: bool,
    pub url: Option<String>,
}

/// Feature switches that enable the WebMCP DevTools domain in Chromium 158+/Edge 159+.
pub const WEBMCP_ARGS: [&str; 2] = ["--enable-features=WebMCP", "--enable-webmcp-testing"];

/// Spawn the browser detached and return (executable, profile dir).
pub fn launch(opts: &LaunchOpts) -> Result<(PathBuf, PathBuf)> {
    let exe = find_browser(&opts.browser)?;
    let profile = match &opts.profile {
        Some(p) => p.clone(),
        None => default_profile()?,
    };
    let mut cmd = Command::new(&exe);
    cmd.arg(format!("--remote-debugging-port={}", opts.port))
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(WEBMCP_ARGS)
        .args(["--no-first-run", "--no-default-browser-check"]);
    if opts.headless {
        cmd.arg("--headless=new");
    }
    if opts.disable_gpu {
        cmd.arg("--disable-gpu");
    }
    if let Some(url) = &opts.url {
        cmd.arg(url);
    }
    // Browser output goes to `<profile>.log` beside the profile dir (not inside it: the browser
    // owns the profile layout). Keeps stdio explicit and gives a record when a launch misbehaves.
    let log_path = profile.with_extension("log");
    let log = std::fs::File::create(&log_path)?;
    let log_err = log.try_clone()?;
    cmd.stdin(Stdio::null()).stdout(log).stderr(log_err);
    detach(&mut cmd);
    cmd.spawn()
        .map_err(|e| Error::Io(format!("cannot start {}: {e}", exe.display())))?;
    Ok((exe, profile))
}

/// Make the browser outlive this process and not share its console.
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(not(windows))]
fn detach(_cmd: &mut Command) {}

/// Resolve `chrome` / `edge` to an installed executable, or accept an explicit path.
pub fn find_browser(name: &str) -> Result<PathBuf> {
    let explicit = name.contains(['/', '\\']) || name.ends_with(".exe");
    if explicit {
        let p = PathBuf::from(name);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(Error::Usage(format!("no such browser: {name}")))
        };
    }
    let candidates = candidates(name)?;
    candidates
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .ok_or_else(|| Error::Usage(format!("'{name}' not found; pass --browser <path>")))
}

fn candidates(name: &str) -> Result<Vec<PathBuf>> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let is_chrome = match name {
        "chrome" => true,
        "edge" => false,
        other => {
            return Err(Error::Usage(format!(
                "unknown browser '{other}'; use chrome, edge, or a path"
            )));
        }
    };
    if cfg!(windows) {
        let rel = if is_chrome {
            r"Google\Chrome\Application\chrome.exe"
        } else {
            r"Microsoft\Edge\Application\msedge.exe"
        };
        let mut v = Vec::new();
        for base in [
            env("ProgramFiles"),
            env("ProgramFiles(x86)"),
            env("LOCALAPPDATA"),
        ]
        .into_iter()
        .flatten()
        {
            v.push(base.join(rel));
        }
        Ok(v)
    } else if cfg!(target_os = "macos") {
        let app = if is_chrome {
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        } else {
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
        };
        Ok(vec![PathBuf::from(app)])
    } else {
        let names: &[&str] = if is_chrome {
            &["google-chrome", "chromium"]
        } else {
            &["microsoft-edge"]
        };
        Ok(names.iter().map(PathBuf::from).collect())
    }
}

/// Dedicated profile directory for brower-launched browsers.
pub fn default_profile() -> Result<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
    }
    .ok_or_else(|| Error::Io("cannot determine a data directory; pass --profile".into()))?;
    Ok(base.join("brower").join("profile"))
}

/// Whether `p` looks like a path we should treat as an explicit file.
pub fn is_path(p: &Path) -> bool {
    p.components().count() > 1
}
