//! Streaming OSC filter and strict wire schema for the Herdr sideband bridge.
//!
//! Guest hooks write agent state changes to their terminal as
//! `\x1b]7337;hegn-herdr;v1;<json>\x07` (or with an ST terminator,
//! `\x1b\\`). [`OscFilter`] removes exactly those sequences from the terminal
//! stream and parses their JSON payload into a strictly typed
//! [`BridgeMessage`]. Everything else, including unrelated OSC sequences, is
//! passed through byte-for-byte.
//!
//! The filter is a streaming state machine, so prefixes and terminators may be
//! split across any number of input chunks. A matching sequence is capped at
//! [`MAX_SEQUENCE_BYTES`] bytes; an overlong sequence is discarded (prefix and
//! buffered payload never reach the output) and the filter resumes normal
//! passthrough for subsequent bytes. [`OscFilter::finish`] flushes an incomplete
//! non-matching prefix and drops an unterminated matching sequence.

use serde::{Deserialize, Serialize};

/// Exact OSC introducer for the host-side Herdr bridge.
pub const OSC_PREFIX: &[u8] = b"\x1b]7337;hegn-herdr;v1;";

/// Hard cap for the buffered payload of a matching OSC sequence.
pub const MAX_SEQUENCE_BYTES: usize = 512;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// Herdr agent identifiers accepted from the guest.
///
/// This is a hard allowlist: arbitrary strings are rejected at deserialization
/// and can therefore never reach the `herdr` command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KnownHerdrAgent {
    Opencode,
    Claude,
    Codex,
    Pi,
    Gemini,
    Copilot,
    Cursor,
    Devin,
    Droid,
    Kimi,
    Kilo,
    Hermes,
    Qwen,
    Grok,
    Amp,
    Cline,
    Kiro,
    Agy,
}

impl KnownHerdrAgent {
    /// All allowed agent identifiers.
    pub const ALL: [Self; 18] = [
        Self::Opencode,
        Self::Claude,
        Self::Codex,
        Self::Pi,
        Self::Gemini,
        Self::Copilot,
        Self::Cursor,
        Self::Devin,
        Self::Droid,
        Self::Kimi,
        Self::Kilo,
        Self::Hermes,
        Self::Qwen,
        Self::Grok,
        Self::Amp,
        Self::Cline,
        Self::Kiro,
        Self::Agy,
    ];

    /// Parse a lowercase Herdr agent label from the allowlist.
    pub fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.as_str() == label)
    }

    /// Lowercase label passed to `herdr pane report-agent --agent`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
            Self::Cursor => "cursor",
            Self::Devin => "devin",
            Self::Droid => "droid",
            Self::Kimi => "kimi",
            Self::Kilo => "kilo",
            Self::Hermes => "hermes",
            Self::Qwen => "qwen",
            Self::Grok => "grok",
            Self::Amp => "amp",
            Self::Cline => "cline",
            Self::Kiro => "kiro",
            Self::Agy => "agy",
        }
    }
}

/// Agent state reported over the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    Done,
}

impl AgentState {
    /// State value accepted by `herdr pane report-agent --state`.
    ///
    /// Herdr derives `done` from `idle` plus an unseen result and rejects
    /// `--state done`, so [`AgentState::Done`] maps to `idle`.
    pub fn herdr_state(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "idle",
        }
    }
}

/// Strictly typed payload of a Herdr sideband OSC sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BridgeMessage {
    State {
        agent: KnownHerdrAgent,
        state: AgentState,
    },
    Release {
        agent: KnownHerdrAgent,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FilterState {
    #[default]
    Ground,
    Prefix,
    Payload,
}

/// Streaming filter that strips matching Herdr sideband sequences.
#[derive(Debug, Default)]
pub struct OscFilter {
    state: FilterState,
    prefix: Vec<u8>,
    payload: Vec<u8>,
}

impl OscFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed an arbitrary chunk of terminal output.
    ///
    /// Filtered bytes are appended to `out`; parsed messages are returned in
    /// order. Invalid or overlong sequences are consumed without emitting
    /// anything and without affecting later bytes.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Vec<BridgeMessage> {
        let mut messages = Vec::new();
        for &byte in input {
            match self.state {
                FilterState::Ground => {
                    if byte == ESC {
                        self.prefix.clear();
                        self.prefix.push(ESC);
                        self.state = FilterState::Prefix;
                    } else {
                        out.push(byte);
                    }
                }
                FilterState::Prefix => {
                    self.prefix.push(byte);
                    if self.prefix == OSC_PREFIX {
                        self.prefix.clear();
                        self.payload.clear();
                        self.state = FilterState::Payload;
                    } else if OSC_PREFIX.starts_with(&self.prefix) {
                        // Still matching the introducer.
                    } else if byte == ESC {
                        // `OSC_PREFIX` contains no ESC beyond its first byte, so
                        // only the newly read byte can begin a fresh candidate.
                        let keep = self.prefix.len() - 1;
                        out.extend_from_slice(&self.prefix[..keep]);
                        self.prefix.clear();
                        self.prefix.push(ESC);
                    } else {
                        out.extend_from_slice(&self.prefix);
                        self.prefix.clear();
                        self.state = FilterState::Ground;
                    }
                }
                FilterState::Payload => {
                    self.payload.push(byte);
                    if byte == BEL {
                        let len = self.payload.len() - 1;
                        deliver(&self.payload[..len], &mut messages);
                        self.payload.clear();
                        self.state = FilterState::Ground;
                    } else if byte == b'\\'
                        && self.payload.len() >= 2
                        && self.payload[self.payload.len() - 2] == ESC
                    {
                        let len = self.payload.len() - 2;
                        deliver(&self.payload[..len], &mut messages);
                        self.payload.clear();
                        self.state = FilterState::Ground;
                    } else if self.payload.len() >= MAX_SEQUENCE_BYTES {
                        // Overlong or unterminated sequence: drop the buffered
                        // bytes and resume passthrough for subsequent input.
                        self.payload.clear();
                        self.state = FilterState::Ground;
                    }
                }
            }
        }
        messages
    }

    /// Flush at end of stream.
    ///
    /// An incomplete introducer attempt is ordinary output and is flushed
    /// byte-for-byte. A matching sequence without a terminator is discarded so
    /// raw escape bytes are never leaked to the terminal.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        match self.state {
            FilterState::Ground => {}
            FilterState::Prefix => {
                out.extend_from_slice(&self.prefix);
                self.prefix.clear();
            }
            FilterState::Payload => {
                self.payload.clear();
            }
        }
        self.state = FilterState::Ground;
    }
}

fn deliver(payload: &[u8], messages: &mut Vec<BridgeMessage>) {
    if let Ok(message) = serde_json::from_slice::<BridgeMessage>(payload) {
        messages.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> (Vec<u8>, Vec<BridgeMessage>) {
        let mut filter = OscFilter::new();
        let mut out = Vec::new();
        let mut messages = Vec::new();
        for chunk in chunks {
            messages.extend(filter.push(chunk, &mut out));
        }
        filter.finish(&mut out);
        (out, messages)
    }

    fn state_sequence(payload: &str, terminator: &[u8]) -> Vec<u8> {
        let mut sequence = OSC_PREFIX.to_vec();
        sequence.extend_from_slice(payload.as_bytes());
        sequence.extend_from_slice(terminator);
        sequence
    }

    fn working_sequence() -> Vec<u8> {
        state_sequence(
            r#"{"op":"state","agent":"claude","state":"working"}"#,
            &[BEL],
        )
    }

    #[test]
    fn plain_output_passes_through() {
        assert_eq!(
            run(&[b"hello world\n"]),
            (b"hello world\n".to_vec(), vec![])
        );
    }

    #[test]
    fn strips_bel_terminated_sequence_and_emits_message() {
        let input = [b"before".as_slice(), &working_sequence(), b"after"].concat();
        let (out, messages) = run(&[&input]);
        assert_eq!(out, b"beforeafter");
        assert_eq!(
            messages,
            vec![BridgeMessage::State {
                agent: KnownHerdrAgent::Claude,
                state: AgentState::Working,
            }]
        );
    }

    #[test]
    fn strips_st_terminated_sequence_and_emits_message() {
        let sequence = state_sequence(
            r#"{"op":"state","agent":"opencode","state":"done"}"#,
            b"\x1b\\",
        );
        let input = [b"a".as_slice(), &sequence, b"b"].concat();
        let (out, messages) = run(&[&input]);
        assert_eq!(out, b"ab");
        assert_eq!(
            messages,
            vec![BridgeMessage::State {
                agent: KnownHerdrAgent::Opencode,
                state: AgentState::Done,
            }]
        );
    }

    #[test]
    fn parses_release_message() {
        let sequence = state_sequence(r#"{"op":"release","agent":"codex"}"#, &[BEL]);
        let (out, messages) = run(&[&sequence]);
        assert!(out.is_empty());
        assert_eq!(
            messages,
            vec![BridgeMessage::Release {
                agent: KnownHerdrAgent::Codex,
            }]
        );
    }

    #[test]
    fn handles_split_prefix_payload_and_terminator() {
        let input = [
            b"pre".as_slice(),
            &working_sequence(),
            b"mid".as_slice(),
            &state_sequence(r#"{"op":"release","agent":"gemini"}"#, b"\x1b\\"),
            b"post".as_slice(),
        ]
        .concat();
        let expected_out = b"premidpost".to_vec();
        let expected_messages = vec![
            BridgeMessage::State {
                agent: KnownHerdrAgent::Claude,
                state: AgentState::Working,
            },
            BridgeMessage::Release {
                agent: KnownHerdrAgent::Gemini,
            },
        ];
        // Feed one byte at a time to exercise every possible split point.
        for split in 1..input.len() {
            let (out, messages) = run(&[&input[..split], &input[split..]]);
            assert_eq!(out, expected_out, "split at {split}");
            assert_eq!(messages, expected_messages, "split at {split}");
        }
        let (out, messages) = run(&[&input]);
        assert_eq!(out, expected_out);
        assert_eq!(messages, expected_messages);

        let mut filter = OscFilter::new();
        let mut out = Vec::new();
        let mut messages = Vec::new();
        for byte in &input {
            messages.extend(filter.push(std::slice::from_ref(byte), &mut out));
        }
        filter.finish(&mut out);
        assert_eq!(out, expected_out);
        assert_eq!(messages, expected_messages);
    }

    #[test]
    fn handles_multiple_sequences_in_one_chunk() {
        let mut input = working_sequence();
        input.extend(state_sequence(
            r#"{"op":"state","agent":"pi","state":"blocked"}"#,
            &[BEL],
        ));
        input.extend(state_sequence(
            r#"{"op":"release","agent":"pi"}"#,
            b"\x1b\\",
        ));
        let (out, messages) = run(&[&input]);
        assert!(out.is_empty());
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn non_matching_osc_passes_through_byte_for_byte() {
        let input = b"\x1b]0;window title\x07text\x1b]52;c;abc\x1b\\end";
        let (out, messages) = run(&[input]);
        assert_eq!(out, input);
        assert!(messages.is_empty());
    }

    #[test]
    fn mismatched_prefix_is_flushed_and_new_escape_is_recognised() {
        // A stray ESC immediately before a valid sequence must be preserved.
        let mut input = vec![b'x', ESC, ESC];
        input.extend_from_slice(
            &working_sequence()[1..], // skip the second ESC we already pushed
        );
        let (out, messages) = run(&[&input]);
        assert_eq!(out, b"x\x1b");
        assert_eq!(messages.len(), 1);

        // A sequence that diverges late is flushed completely.
        let (out, messages) = run(&[b"\x1b]7337;hegn-herdr;v2;nope\x07"]);
        assert_eq!(out, b"\x1b]7337;hegn-herdr;v2;nope\x07");
        assert!(messages.is_empty());
    }

    #[test]
    fn invalid_json_is_stripped_and_ignored() {
        for payload in [
            "not json",
            r#"{"op":"state","agent":"claude"}"#,
            r#"{"op":"state","agent":"claude","state":"working""#,
            r#"{"op":"nope","agent":"claude"}"#,
            r#"{"op":"state","agent":"claude","state":"unknown"}"#,
        ] {
            let sequence = state_sequence(payload, &[BEL]);
            let (out, messages) = run(&[&sequence]);
            assert!(out.is_empty(), "payload {payload:?} leaked bytes");
            assert!(messages.is_empty(), "payload {payload:?} parsed");
        }
    }

    #[test]
    fn unknown_agent_and_unknown_fields_are_rejected() {
        for payload in [
            r#"{"op":"state","agent":"rm -rf","state":"idle"}"#,
            r#"{"op":"state","agent":"claude","state":"working","extra":true}"#,
            r#"{"op":"release","agent":"unknown"}"#,
            r#"{"op":"release","agent":"claude","extra":1}"#,
            r#"{"op":"state","agent":"CLAUDE","state":"idle"}"#,
        ] {
            let sequence = state_sequence(payload, &[BEL]);
            let (out, messages) = run(&[&sequence]);
            assert!(out.is_empty(), "payload {payload:?} leaked bytes");
            assert!(messages.is_empty(), "payload {payload:?} parsed");
        }
    }

    #[test]
    fn all_allowed_agents_round_trip() {
        for agent in KnownHerdrAgent::ALL {
            assert_eq!(KnownHerdrAgent::parse(agent.as_str()), Some(agent));
            let payload = format!(
                r#"{{"op":"state","agent":"{}","state":"idle"}}"#,
                agent.as_str()
            );
            let (out, messages) = run(&[&state_sequence(&payload, &[BEL])]);
            assert!(out.is_empty());
            assert_eq!(
                messages,
                vec![BridgeMessage::State {
                    agent,
                    state: AgentState::Idle,
                }]
            );
        }
    }

    #[test]
    fn overlong_sequence_is_bounded_and_recovers() {
        let mut input = OSC_PREFIX.to_vec();
        input.extend(std::iter::repeat_n(b'a', MAX_SEQUENCE_BYTES * 4));
        input.push(BEL);
        input.extend_from_slice(b"tail");
        input.extend_from_slice(&working_sequence());
        let (out, messages) = run(&[&input]);
        assert!(!out.windows(OSC_PREFIX.len()).any(|w| w == OSC_PREFIX));
        assert!(out.ends_with(b"tail"));
        assert_eq!(
            messages,
            vec![BridgeMessage::State {
                agent: KnownHerdrAgent::Claude,
                state: AgentState::Working,
            }]
        );
    }

    #[test]
    fn unterminated_sequence_is_bounded_across_chunks() {
        let mut filter = OscFilter::new();
        let mut out = Vec::new();
        let mut messages = Vec::new();
        let mut chunk = OSC_PREFIX.to_vec();
        chunk.extend(std::iter::repeat_n(b'b', 128));
        for _ in 0..16 {
            messages.extend(filter.push(&chunk, &mut out));
            assert!(filter.payload.len() < MAX_SEQUENCE_BYTES);
        }
        filter.finish(&mut out);
        assert!(messages.is_empty());
        // Bytes after an overlong sequence resume ordinary passthrough, but
        // the partial introducer and buffered payload never leak as escapes.
        assert!(!out.contains(&ESC));
        assert!(!out.windows(OSC_PREFIX.len()).any(|w| w == OSC_PREFIX));
    }

    #[test]
    fn finish_flushes_incomplete_prefix_and_discards_unterminated_payload() {
        let (out, messages) = run(&[b"abc\x1b]733"]);
        assert_eq!(out, b"abc\x1b]733");
        assert!(messages.is_empty());

        let mut filter = OscFilter::new();
        let mut out = Vec::new();
        let mut partial = OSC_PREFIX.to_vec();
        partial.extend_from_slice(br#"{"op":"state""#);
        let messages = filter.push(&partial, &mut out);
        assert!(messages.is_empty());
        filter.finish(&mut out);
        assert!(out.is_empty());

        // The filter is reusable after finish.
        let mut filter = OscFilter::new();
        let mut out = Vec::new();
        let mut messages = filter.push(&partial, &mut out);
        filter.finish(&mut out);
        assert!(messages.is_empty());
        assert!(out.is_empty());
        messages.extend(filter.push(b"next", &mut out));
        messages.extend(filter.push(&working_sequence(), &mut out));
        filter.finish(&mut out);
        assert_eq!(out, b"next");
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn agent_state_maps_done_to_idle_for_herdr_cli() {
        assert_eq!(AgentState::Idle.herdr_state(), "idle");
        assert_eq!(AgentState::Working.herdr_state(), "working");
        assert_eq!(AgentState::Blocked.herdr_state(), "blocked");
        assert_eq!(AgentState::Done.herdr_state(), "idle");
    }
}
