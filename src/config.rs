//! Settings: `~/.config/focal/config.toml`, with one environment override.
//! A bad file is an error at startup, never a silent fallback to defaults.

use serde::Deserialize;
use std::path::Path;

/// Written by `focal config --init`. Every value shown is the default.
pub const TEMPLATE: &str = r#"# Focal settings. Every value below is the default; change what you need.

[cards]
# AI handoff cards (What / State / Next). A card costs tokens (about 11,000 input tokens with
# Claude), so one is written only when you ask: `s` in the screen, or `focal card SESSION`.
# Set to false to never call a model.
enabled = true
# true: also write a card when a session's details are opened and it has none (or it is out of date).
on_open = false
# true: also write a card when a session is parked.
on_park = false
# Model passed to `claude --model`, e.g. "haiku", "sonnet", or a full model id.
model = "haiku"
# Use any other program instead of Claude. It receives the instructions and the session digest on
# standard input and must print the card on standard output. Runs through `sh -c`. Examples:
#   command = "ollama run qwen2.5"
#   command = "ssh my-server llama-cli -m ~/models/model.gguf -f /dev/stdin"
# command = ""
# Give up on a card after this many seconds.
timeout_secs = 120
# How many cards may be written at the same time.
max_parallel = 1

[park]
# A running session idle for this long is suggested for parking (m, h or d).
suggest_after = "4h"

[terminal]
# Where resumed sessions open and how panes are found: "auto" (tmux if focal runs inside tmux,
# else Rex inside Rex, else plain), or force "tmux", "rex" or "plain" (print the command to run).
kind = "auto"
"#;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cards {
    pub enabled: bool,
    pub on_open: bool,
    pub on_park: bool,
    pub model: String,
    pub command: Option<String>,
    pub timeout_secs: u64,
    pub max_parallel: usize,
}

impl Default for Cards {
    fn default() -> Self {
        Cards { enabled: true, on_open: false, on_park: false, model: "haiku".into(), command: None, timeout_secs: 120, max_parallel: 1 }
    }
}

impl Cards {
    /// The custom command, if one is set (an empty string means "not set").
    pub fn custom(&self) -> Option<&str> {
        self.command.as_deref().map(str::trim).filter(|c| !c.is_empty())
    }

    /// What writes the cards, for messages: the custom command's program or the Claude model.
    pub fn writer(&self) -> String {
        match self.custom() {
            Some(c) => c.split_whitespace().next().unwrap_or("command").to_string(),
            None => self.model.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Park {
    pub suggest_after: String,
}

impl Default for Park {
    fn default() -> Self {
        Park { suggest_after: "4h".into() }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Terminal {
    pub kind: String,
}

impl Default for Terminal {
    fn default() -> Self {
        Terminal { kind: "auto".into() }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub cards: Cards,
    pub park: Park,
    pub terminal: Terminal,
}

/// "4h", "30m", "2d" -> seconds.
pub fn parse_duration(text: &str) -> Option<i64> {
    let t = text.trim();
    let (num, unit) = t.split_at(t.len().checked_sub(1)?);
    let mult = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return None,
    };
    num.parse::<i64>().ok().filter(|n| *n > 0).map(|n| n * mult)
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.to_string().trim().to_string())?;
        config.validated()
    }

    /// Missing file = defaults. Anything wrong in an existing file is reported with its path.
    pub fn load(path: &Path) -> Result<Config, String> {
        let config = match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        config.with_env(|k| std::env::var(k).ok())
    }

    fn validated(self) -> Result<Config, String> {
        if parse_duration(&self.park.suggest_after).is_none() {
            return Err(format!("park.suggest_after = \"{}\" is not a duration like 30m, 4h or 2d", self.park.suggest_after));
        }
        if self.cards.max_parallel == 0 {
            return Err("cards.max_parallel must be at least 1 (use cards.enabled = false to turn cards off)".into());
        }
        if self.cards.timeout_secs < 5 {
            return Err("cards.timeout_secs must be at least 5".into());
        }
        if self.cards.model.trim().is_empty() {
            return Err("cards.model must not be empty".into());
        }
        if !crate::term::KINDS.contains(&self.terminal.kind.as_str()) {
            return Err(format!("terminal.kind = \"{}\" must be one of: {}", self.terminal.kind, crate::term::KINDS.join(", ")));
        }
        Ok(self)
    }

    /// The environment override: FOCAL_PARK_AFTER=<duration>. An invalid value is an error, as in the file.
    pub fn with_env(mut self, get: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        if let Some(v) = get("FOCAL_PARK_AFTER") {
            parse_duration(&v).ok_or(format!("FOCAL_PARK_AFTER=\"{v}\" is not a duration like 30m, 4h or 2d"))?;
            self.park.suggest_after = v;
        }
        Ok(self)
    }

    pub fn park_after_secs(&self) -> i64 {
        parse_duration(&self.park.suggest_after).unwrap_or(4 * 3600)
    }

    /// The effective settings, as shown by `focal config`.
    pub fn describe(&self) -> String {
        let c = &self.cards;
        let writer = match c.custom() {
            Some(cmd) => format!("command: {cmd}"),
            None => format!("claude --model {}", c.model),
        };
        format!(
            "cards.enabled      = {}\ncards.on_open      = {}\ncards.on_park      = {}\ncards written by   = {writer}\ncards.timeout_secs = {}\ncards.max_parallel = {}\npark.suggest_after = {}\nterminal.kind      = {}",
            c.enabled, c.on_open, c.on_park, c.timeout_secs, c.max_parallel, self.park.suggest_after, self.terminal.kind
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("4h"), Some(14400));
        assert_eq!(parse_duration("30m"), Some(1800));
        assert_eq!(parse_duration("2d"), Some(172800));
        for bad in ["", "h", "4x", "-1h", "0h"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn template_is_the_default_and_empty_is_fine() {
        assert_eq!(Config::parse(TEMPLATE).unwrap(), Config::default());
        assert_eq!(Config::parse("").unwrap(), Config::default());
        assert_eq!(Config::default().park_after_secs(), 14400);
    }

    #[test]
    fn partial_files_keep_other_defaults() {
        let c = Config::parse("[cards]\nenabled = false\nmodel = \"sonnet\"\n[park]\nsuggest_after = \"30m\"").unwrap();
        assert!(!c.cards.enabled && !c.cards.on_park && !c.cards.on_open);
        // A new install spends no tokens unasked; both automatic triggers can be turned back on.
        let d = Config::default().cards;
        assert_eq!((d.enabled, d.on_open, d.on_park), (true, false, false));
        assert!(Config::default().describe().contains("cards.on_open      = false\ncards.on_park      = false"));
        let auto = Config::parse("[cards]\non_open = true\non_park = true").unwrap().cards;
        assert_eq!((auto.enabled, auto.on_open, auto.on_park), (true, true, true));
        assert_eq!((c.cards.model.as_str(), c.cards.writer().as_str(), c.park_after_secs()), ("sonnet", "sonnet", 1800));
        let custom = Config::parse("[cards]\ncommand = \"ollama run qwen2.5\"").unwrap();
        assert_eq!(custom.cards.custom(), Some("ollama run qwen2.5"));
        assert_eq!(custom.cards.writer(), "ollama");
        assert!(custom.describe().contains("command: ollama run qwen2.5"));
        assert_eq!(Config::parse("[cards]\ncommand = \"  \"").unwrap().cards.custom(), None);
        assert!(Config::default().describe().contains("claude --model haiku"));
        assert!(Config::default().describe().contains("terminal.kind      = auto"));
        for kind in crate::term::KINDS {
            assert_eq!(Config::parse(&format!("[terminal]\nkind = \"{kind}\"")).unwrap().terminal.kind, kind);
        }
    }

    #[test]
    fn mistakes_are_errors_not_defaults() {
        for (text, want) in [
            ("[cards]\nenabeld = false", "enabeld"),
            ("[card]\nenabled = false", "card"),
            ("[park]\nsuggest_after = \"soon\"", "not a duration"),
            ("[cards]\nmax_parallel = 0", "at least 1"),
            ("[cards]\ntimeout_secs = 1", "at least 5"),
            ("[cards]\nmodel = \"\"", "must not be empty"),
            ("[terminal]\nkind = \"screen\"", "must be one of: auto, tmux, rex, plain"),
            ("[terminal]\nkinds = \"tmux\"", "kinds"),
            ("[cards]\nenabled = \"yes\"", "enabled"),
            ("cards = [", ""),
        ] {
            let err = Config::parse(text).expect_err(text);
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn env_overrides_and_load() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(Config::default().with_env(env(&[("FOCAL_PARK_AFTER", "30m")])).unwrap().park_after_secs(), 1800);
        // FOCAL_AUTO_CARD is gone: cards.on_open in the file is the only switch.
        let auto = Config::parse("[cards]\non_open = true").unwrap();
        assert_eq!(auto.clone().with_env(env(&[("FOCAL_AUTO_CARD", "0")])), Ok(auto.clone()));
        // A value that is not a duration stops focal, like a mistake in the file: never a silent default.
        for bad in ["bogus", "", "4"] {
            let err = auto.clone().with_env(move |k| (k == "FOCAL_PARK_AFTER").then(|| bad.to_string())).unwrap_err();
            assert_eq!(err, format!("FOCAL_PARK_AFTER=\"{bad}\" is not a duration like 30m, 4h or 2d"));
        }
        let dir = std::env::temp_dir().join(format!("focal-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Config::load(&dir.join("missing.toml")).unwrap().cards.model, "haiku");
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "[cards]\nnope = 1").unwrap();
        let err = Config::load(&bad).unwrap_err();
        assert!(err.contains("bad.toml") && err.contains("nope"), "{err}");
        std::fs::remove_dir_all(dir).ok();
    }
}
