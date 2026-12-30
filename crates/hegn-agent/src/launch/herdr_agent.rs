//! Map harnesses and launch commands to Herdr agent identifiers.
//!
//! Herdr recognizes agents through the `HERDR_AGENT` environment hint. Only
//! identifiers Herdr knows about are emitted; unknown commands map to `None`
//! so a launch behaves exactly as it did before.

use hegn_config::Harness;

use crate::provision::HERDR_AGENT_IDS;

/// Whether `agent` is one of the Herdr agent ids hegn may emit.
pub fn is_known_herdr_agent(agent: &str) -> bool {
    HERDR_AGENT_IDS.contains(&agent)
}

/// Herdr agent identifier for a harness.
///
/// Harnesses without an officially recognized Herdr agent id return `None`.
pub fn herdr_agent_for_harness(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::Opencode => Some("opencode"),
        Harness::ClaudeCode => Some("claude"),
        Harness::Codex => Some("codex"),
        Harness::Pi => Some("pi"),
        Harness::GeminiCli => Some("gemini"),
        Harness::Shell | Harness::PrimeAgent | Harness::Aider => None,
    }
}

/// Herdr agent identifier for the executable at the start of a shell command.
///
/// Leading `KEY=VALUE` assignments, `env` (including its assignments and
/// simple flags) and `exec` are skipped before the basename of the command is
/// lowercased and matched against the known agent ids.
pub fn herdr_agent_for_command(command: &str) -> Option<&'static str> {
    let words = first_command_words(command);
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if is_assignment(word) {
            index += 1;
            continue;
        }
        let basename = word.rsplit('/').next().unwrap_or(word);
        if basename.is_empty() {
            return None;
        }
        let executable = basename.to_ascii_lowercase();
        match executable.as_str() {
            "env" => index = skip_env_args(&words, index + 1),
            "exec" => index = skip_exec_args(&words, index + 1),
            _ => return herdr_agent_for_executable(&executable),
        }
    }
    None
}

fn herdr_agent_for_executable(executable: &str) -> Option<&'static str> {
    match executable {
        "opencode" => Some("opencode"),
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        "pi" => Some("pi"),
        "gemini" => Some("gemini"),
        "copilot" => Some("copilot"),
        "cursor" => Some("cursor"),
        "devin" => Some("devin"),
        "droid" => Some("droid"),
        "kimi" => Some("kimi"),
        "kilo" => Some("kilo"),
        "hermes" => Some("hermes"),
        "qwen" => Some("qwen"),
        "grok" => Some("grok"),
        "amp" => Some("amp"),
        "cline" => Some("cline"),
        "kiro" => Some("kiro"),
        "agy" => Some("agy"),
        _ => None,
    }
}

/// Split the first simple shell command into words.
///
/// Quotes and escapes are honoured so wrapped executables are still found.
/// Control operators end the first command: only the command that actually
/// starts the line is inspected.
fn first_command_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut has_word = false;
    let mut chars = command.chars();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        if let Some(delimiter) = quote {
            match ch {
                '\\' if delimiter == '"' => {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                }
                ch if ch == delimiter => quote = None,
                ch => current.push(ch),
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_word = true;
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                    has_word = true;
                }
            }
            ch if ch.is_whitespace() => {
                if has_word {
                    words.push(std::mem::take(&mut current));
                    has_word = false;
                }
            }
            ';' | '|' | '&' => {
                if has_word {
                    words.push(std::mem::take(&mut current));
                    has_word = false;
                }
                break;
            }
            ch => {
                current.push(ch);
                has_word = true;
            }
        }
    }
    if has_word {
        words.push(current);
    }
    words
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn skip_env_args(words: &[String], mut index: usize) -> usize {
    while index < words.len() {
        let word = &words[index];
        if word == "--" {
            return index + 1;
        }
        if is_assignment(word) {
            index += 1;
            continue;
        }
        if word.starts_with('-') && word != "-" {
            let takes_value = matches!(
                word.as_str(),
                "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
            );
            index += if takes_value { 2 } else { 1 };
            continue;
        }
        break;
    }
    index
}

fn skip_exec_args(words: &[String], mut index: usize) -> usize {
    while index < words.len() {
        let word = &words[index];
        if word == "--" {
            return index + 1;
        }
        if word == "-a" {
            index += 2;
            continue;
        }
        if word.starts_with('-') && word != "-" {
            index += 1;
            continue;
        }
        break;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harnesses_map_only_to_known_herdr_agent_ids() {
        assert_eq!(herdr_agent_for_harness(Harness::Opencode), Some("opencode"));
        assert_eq!(herdr_agent_for_harness(Harness::ClaudeCode), Some("claude"));
        assert_eq!(herdr_agent_for_harness(Harness::Codex), Some("codex"));
        assert_eq!(herdr_agent_for_harness(Harness::Pi), Some("pi"));
        assert_eq!(herdr_agent_for_harness(Harness::GeminiCli), Some("gemini"));
        assert_eq!(herdr_agent_for_harness(Harness::Shell), None);
        assert_eq!(herdr_agent_for_harness(Harness::PrimeAgent), None);
        assert_eq!(herdr_agent_for_harness(Harness::Aider), None);
    }

    #[test]
    fn commands_skip_assignments_env_and_exec() {
        assert_eq!(
            herdr_agent_for_command("FOO=1 opencode --model x"),
            Some("opencode")
        );
        assert_eq!(
            herdr_agent_for_command("env FOO=bar /usr/local/bin/claude -p"),
            Some("claude")
        );
        assert_eq!(herdr_agent_for_command("exec codex"), Some("codex"));
        assert_eq!(
            herdr_agent_for_command("FOO=1 env -u BAR -- claude"),
            Some("claude")
        );
        assert_eq!(
            herdr_agent_for_command("exec -a agent env BAR=2 /usr/bin/gemini"),
            Some("gemini")
        );
    }

    #[test]
    fn commands_without_an_agent_return_none() {
        for command in ["shell", "", "   ", "unknown-tool --flag", "env FOO=1"] {
            assert_eq!(herdr_agent_for_command(command), None, "{command:?}");
        }
    }

    #[test]
    fn commands_map_all_known_herdr_agents() {
        let cases = [
            ("opencode", "opencode"),
            ("claude", "claude"),
            ("codex", "codex"),
            ("pi", "pi"),
            ("gemini", "gemini"),
            ("copilot", "copilot"),
            ("cursor", "cursor"),
            ("devin", "devin"),
            ("droid", "droid"),
            ("kimi", "kimi"),
            ("kilo", "kilo"),
            ("hermes", "hermes"),
            ("qwen", "qwen"),
            ("grok", "grok"),
            ("amp", "amp"),
            ("cline", "cline"),
            ("kiro", "kiro"),
            ("agy", "agy"),
        ];
        for (command, agent) in cases {
            assert_eq!(
                herdr_agent_for_command(&format!("/usr/local/bin/{command} --flag")),
                Some(agent),
                "{command}"
            );
        }
    }

    #[test]
    fn commands_lowercase_the_basename() {
        assert_eq!(
            herdr_agent_for_command("/opt/Claude-Code/CLAUDE"),
            Some("claude")
        );
        assert_eq!(
            herdr_agent_for_command("/opt/bin/OPENCODE"),
            Some("opencode")
        );
        assert_eq!(herdr_agent_for_command("Pi"), Some("pi"));
    }

    #[test]
    fn quotes_and_metacharacters_do_not_crash() {
        assert_eq!(
            herdr_agent_for_command("'/usr/local/bin/claude' -p"),
            Some("claude")
        );
        assert_eq!(
            herdr_agent_for_command("FOO='a b' \"opencode\" --model 'x;y'"),
            Some("opencode")
        );
        assert_eq!(
            herdr_agent_for_command("claude 'unterminated"),
            Some("claude")
        );
        assert_eq!(herdr_agent_for_command("echo $(claude)"), None);
        assert_eq!(herdr_agent_for_command("FOO=1; opencode"), None);
        assert_eq!(
            herdr_agent_for_command("opencode; rm -rf /"),
            Some("opencode")
        );
        assert_eq!(herdr_agent_for_command("| opencode"), None);
        assert_eq!(herdr_agent_for_command("''"), None);
    }
}
