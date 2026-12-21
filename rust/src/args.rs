//! Command-line flags.
use std::path::PathBuf;

pub const USAGE: &str = "usage: ssd-cache-shim [--env PATH] [--reconcile] [--status] [--flush]

  --env PATH    config file (default: .env next to this executable)
  --reconcile   run one cleanup sweep and exit (via the running shim if up, else directly)
  --status      print the running shim's slot table and exit
  --flush       ask the running shim to save every dirty idle slot to SSD and exit";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub env: Option<PathBuf>,
    pub reconcile: bool,
    pub status: bool,
    pub flush: bool,
    pub help: bool,
}

impl Args {
    /// True for the flags that talk to a running shim and exit.
    pub fn is_admin(&self) -> bool {
        self.status || self.flush || self.reconcile
    }

    pub fn env_path(&self) -> PathBuf {
        self.env.clone().unwrap_or_else(|| {
            let exe = std::env::current_exe().unwrap_or_default();
            exe.parent().map(|dir| dir.join(".env")).unwrap_or_else(|| PathBuf::from(".env"))
        })
    }
}

/// `argv` excludes the program name.
pub fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--env" => args.env = Some(argv.next().ok_or("--env needs a path")?.into()),
            "--reconcile" => args.reconcile = true,
            "--status" => args.status = true,
            "--flush" => args.flush = true,
            "-h" | "--help" => args.help = true,
            other => match other.strip_prefix("--env=") {
                Some(path) => args.env = Some(path.into()),
                None => return Err(format!("unknown argument: {other}")),
            },
        }
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(argv: &[&str]) -> Result<Args, String> {
        parse(argv.iter().map(|s| s.to_string()))
    }

    #[test]
    fn flags() {
        assert_eq!(parsed(&[]).unwrap(), Args::default());
        let a = parsed(&["--env", "/x/.env", "--status"]).unwrap();
        assert_eq!((a.env.clone(), a.status, a.is_admin()), (Some("/x/.env".into()), true, true));
        assert_eq!(parsed(&["--env=/y"]).unwrap().env_path(), PathBuf::from("/y"));
        assert!(parsed(&["--flush"]).unwrap().flush && parsed(&["--reconcile"]).unwrap().reconcile);
        assert!(parsed(&["-h"]).unwrap().help);
        assert!(!parsed(&[]).unwrap().is_admin());
    }

    #[test]
    fn bad_flags() {
        assert!(parsed(&["--env"]).is_err());
        assert!(parsed(&["--nope"]).is_err());
    }

    #[test]
    fn default_env_is_next_to_the_executable() {
        assert_eq!(parsed(&[]).unwrap().env_path().file_name().unwrap(), ".env");
    }
}
