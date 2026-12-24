//! POSIX/GNU-style CLI argument parser for `glossa`.

use std::fmt;

/// Parsed top-level command action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    /// Internal framing mode used by the platform clipboard watcher subprocess.
    FrameStdin,
    /// Launch or activate the single-instance floating window.
    Run(LaunchRequest),
}

/// Request delivered either on first launch or via single-instance handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchRequest {
    /// Open or focus the window without triggering an immediate translation.
    Open,
    /// One-Shot Trigger: read the highlighted selection and translate it.
    FromSelection,
    /// One-Shot Trigger: read the desktop clipboard and translate it.
    FromClipboard,
    /// One-Shot Trigger: translate the supplied text directly.
    Text(String),
}

/// CLI parsing failure (maps to standard POSIX exit code 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingValue(&'static str),
    UnknownOption(String),
    ConflictingTriggers,
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingValue(opt) => write!(f, "option '{opt}' requires an argument"),
            Self::UnknownOption(opt) => write!(f, "unknown option '{opt}' (try --help)"),
            Self::ConflictingTriggers => write!(
                f,
                "cannot combine multiple trigger options (--from-selection, --from-clipboard, --text)"
            ),
        }
    }
}

impl std::error::Error for CliError {}

/// Usage text printed for `-h` / `--help`.
pub fn help_text() -> &'static str {
    "\
glossa — minimal zero-config floating translator

USAGE:
  glossa [OPTIONS] [TEXT...]

OPTIONS:
  --from-selection    Translate current highlighted selection (One-Shot Trigger)
  --from-clipboard    Translate current clipboard text (One-Shot Trigger)
  --text <TEXT>       Translate supplied text directly (One-Shot Trigger)
  -h, --help          Show this help message and exit
  -V, --version       Show version information and exit

ENVIRONMENT:
  GLOSSA_DEBUG=1      Emit diagnostic logs to stderr
  GLOSSA_NO_WATCH=1   Disable live clipboard watching while the window is open
"
}

/// Parses raw command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, CliError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter().map(|s| s.as_ref().to_owned());
    let mut trigger: Option<LaunchRequest> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut after_double_dash = false;

    while let Some(arg) = iter.next() {
        if after_double_dash {
            positional.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => {
                after_double_dash = true;
            }
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--frame-stdin" => return Ok(CliAction::FrameStdin),
            "--from-selection" => set_trigger(&mut trigger, LaunchRequest::FromSelection)?,
            "--from-clipboard" => set_trigger(&mut trigger, LaunchRequest::FromClipboard)?,
            "--text" => {
                let value = iter.next().ok_or(CliError::MissingValue("--text"))?;
                set_trigger(&mut trigger, LaunchRequest::Text(value))?;
            }
            other if other.starts_with("--text=") => {
                let value = other
                    .strip_prefix("--text=")
                    .expect("prefix matched")
                    .to_owned();
                set_trigger(&mut trigger, LaunchRequest::Text(value))?;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(CliError::UnknownOption(other.to_owned()));
            }
            _ => positional.push(arg),
        }
    }

    if !positional.is_empty() {
        if trigger.is_some() {
            return Err(CliError::ConflictingTriggers);
        }
        return Ok(CliAction::Run(LaunchRequest::Text(positional.join(" "))));
    }

    Ok(CliAction::Run(trigger.unwrap_or(LaunchRequest::Open)))
}

fn set_trigger(slot: &mut Option<LaunchRequest>, next: LaunchRequest) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::ConflictingTriggers);
    }
    *slot = Some(next);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_flags_and_triggers() {
        assert_eq!(
            parse_args::<[&str; 0], _>([]),
            Ok(CliAction::Run(LaunchRequest::Open))
        );
        assert_eq!(parse_args(["-h"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["--help"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["-V"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["--version"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["--frame-stdin"]), Ok(CliAction::FrameStdin));
        assert_eq!(
            parse_args(["--from-selection"]),
            Ok(CliAction::Run(LaunchRequest::FromSelection))
        );
        assert_eq!(
            parse_args(["--from-clipboard"]),
            Ok(CliAction::Run(LaunchRequest::FromClipboard))
        );
        assert_eq!(
            parse_args(["--text", "hello world"]),
            Ok(CliAction::Run(LaunchRequest::Text("hello world".into())))
        );
        assert_eq!(
            parse_args(["--text=conserve"]),
            Ok(CliAction::Run(LaunchRequest::Text("conserve".into())))
        );
        assert_eq!(
            parse_args(["--text=--text=abc"]),
            Ok(CliAction::Run(LaunchRequest::Text("--text=abc".into())))
        );
    }

    #[test]
    fn supports_double_dash_and_positional_text() {
        assert_eq!(
            parse_args(["--", "--not-a-flag"]),
            Ok(CliAction::Run(LaunchRequest::Text("--not-a-flag".into())))
        );
        assert_eq!(
            parse_args(["hello", "world"]),
            Ok(CliAction::Run(LaunchRequest::Text("hello world".into())))
        );
    }

    #[test]
    fn rejects_unknown_options_and_conflicts() {
        assert_eq!(
            parse_args(["--bogus"]),
            Err(CliError::UnknownOption("--bogus".into()))
        );
        assert_eq!(
            parse_args(["--text"]),
            Err(CliError::MissingValue("--text"))
        );
        assert_eq!(
            parse_args(["--from-primary"]),
            Err(CliError::UnknownOption("--from-primary".into()))
        );
        assert_eq!(
            parse_args(["--from-selection", "--from-clipboard"]),
            Err(CliError::ConflictingTriggers)
        );
        assert_eq!(
            parse_args(["--from-selection", "hello"]),
            Err(CliError::ConflictingTriggers)
        );
        assert!(help_text().contains("--from-selection"));
        assert!(!help_text().contains("--from-primary"));
    }
}
