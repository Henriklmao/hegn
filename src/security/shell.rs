//! Quote-aware scanning of shell command lines.
//!
//! hegn inspects commands typed into the terminal *before* they are written to
//! the guest serial port. A flat split on `;`, `&` and `|` is not enough:
//! payloads hide in `$(…)`, backticks, subshells and `sh -c '…'`, while
//! separators inside quotes are literal text rather than command boundaries.
//!
//! This module is a small, dependency-free scanner that walks the input once,
//! tracking single quotes, double quotes, backslash escapes and `$'…'`. It
//! exposes two things to the caller:
//!
//! - [`ShellScan::segments`] — the simple commands at this nesting level, with
//!   quoting and escapes preserved verbatim so a later tokenizer can see them
//! - [`ShellScan::payloads`] — nested command text (`$(…)`, backtick and
//!   substitution-bearing `${…}` bodies) that the caller may scan again under
//!   its own depth and work budget
//!
//! The scanner never executes anything and never allocates more than linear
//! memory in the input: each payload is a disjoint substring of one scan.
//!
//! ```
//! use hegn::security::{scan_shell, shell_words};
//!
//! let scan = scan_shell("cd / && rm -rf '/projects/parser'");
//! assert_eq!(scan.segments, ["cd /", "rm -rf '/projects/parser'"]);
//! assert_eq!(
//!     shell_words("rm -rf '/projects/parser'"),
//!     ["rm", "-rf", "/projects/parser"],
//! );
//! ```

/// Result of scanning one command line at one nesting level.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShellScan {
    /// Simple commands, as written. Quotes, escapes and separators that were
    /// inside quotes are preserved verbatim.
    pub segments: Vec<String>,
    /// Subshell scope metadata `(depth, pop_to)` aligned with [`Self::segments`]
    /// so `cd` inside `(...)` does not leak out to outer or sibling scopes.
    pub segment_scopes: Vec<(usize, usize)>,
    /// Nested command text: `$(…)` bodies, backtick bodies and `${…}` bodies
    /// that contain a command substitution.
    pub payloads: Vec<String>,
    /// Index into [`Self::segments`] where each payload expands, aligned with
    /// [`Self::payloads`]. A payload runs before the segment it is anchored to,
    /// so `cd` state from earlier segments is visible but the payload cannot
    /// leak its own working directory into that segment or its siblings.
    pub payload_segments: Vec<usize>,
}

/// Split a shell command line into simple commands and nested payloads.
pub fn scan(input: &str) -> ShellScan {
    Scanner::new(input).run()
}

/// Split one command segment into shell words.
///
/// Quotes are removed, backslash escapes are resolved, and quoted whitespace
/// stays inside a single word. Nested substitutions are left as literal text:
/// [`scan`] is what collects them.
pub fn words(segment: &str) -> Vec<String> {
    let chars: Vec<char> = segment.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut index = 0;
    while let Some(c) = chars.get(index).copied() {
        match c {
            '\\' => {
                if let Some(next) = chars.get(index + 1).copied() {
                    current.push(next);
                    index += 2;
                } else {
                    index += 1;
                }
                in_word = true;
            }
            '\'' => {
                index += 1;
                while let Some(c) = chars.get(index).copied() {
                    index += 1;
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
                in_word = true;
            }
            '"' => {
                index += 1;
                while let Some(c) = chars.get(index).copied() {
                    match c {
                        '\\' if matches!(
                            chars.get(index + 1).copied(),
                            Some('"' | '\\' | '$' | '`')
                        ) =>
                        {
                            if let Some(next) = chars.get(index + 1).copied() {
                                current.push(next);
                            }
                            index += 2;
                        }
                        '"' => {
                            index += 1;
                            break;
                        }
                        other => {
                            current.push(other);
                            index += 1;
                        }
                    }
                }
                in_word = true;
            }
            '$' if chars.get(index + 1).copied() == Some('\'') => {
                // `$'…'` is ANSI-C quoting: decode escape sequences including
                // `\xHH`, octal `\NNN`, and Unicode `\uHHHH`/`\UHHHHHHHH` so
                // obfuscated commands or paths cannot bypass inspection.
                index += 2;
                while let Some(c) = chars.get(index).copied() {
                    match c {
                        '\\' => {
                            index += 1;
                            if let Some(decoded) = decode_ansi_c_escape(&chars, &mut index) {
                                current.push(decoded);
                            }
                        }
                        '\'' => {
                            index += 1;
                            break;
                        }
                        other => {
                            current.push(other);
                            index += 1;
                        }
                    }
                }
                in_word = true;
            }
            '$' if chars.get(index + 1).copied() == Some('"') => {
                // `$"…"` is locale-translated double quoting; drop the sigil and
                // let the quote arm handle the body.
                index += 1;
                in_word = true;
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
                index += 1;
            }
            c => {
                current.push(c);
                index += 1;
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// Decode one backslash escape inside `$'...'` starting at the character right
/// after `\\`, advancing `index` past the consumed sequence.
fn decode_ansi_c_escape(chars: &[char], index: &mut usize) -> Option<char> {
    let next = chars.get(*index).copied()?;
    *index += 1;
    match next {
        'a' => Some('\x07'),
        'b' => Some('\x08'),
        'e' | 'E' => Some('\x1b'),
        'f' => Some('\x0c'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'v' => Some('\x0b'),
        '\\' => Some('\\'),
        '\'' => Some('\''),
        '"' => Some('"'),
        '?' => Some('?'),
        'x' => decode_radix_escape(chars, index, 16, 2),
        'u' => decode_radix_escape(chars, index, 16, 4),
        'U' => decode_radix_escape(chars, index, 16, 8),
        '0'..='7' => {
            *index -= 1;
            decode_radix_escape(chars, index, 8, 3)
        }
        other => Some(other),
    }
}

fn decode_radix_escape(
    chars: &[char],
    index: &mut usize,
    radix: u32,
    max_digits: usize,
) -> Option<char> {
    let mut value: u32 = 0;
    let mut digits = 0usize;
    while digits < max_digits {
        let Some(c) = chars.get(*index).copied() else {
            break;
        };
        let Some(digit) = c.to_digit(radix) else {
            break;
        };
        value = value.saturating_mul(radix).saturating_add(digit);
        *index += 1;
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    char::from_u32(value)
}

/// One nesting frame. Only `Double` carries text that belongs to the current
/// scan level, which is what keeps payload collection from amplifying deeply
/// nested substitutions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Single,
    Double,
    AnsiC,
    Paren { depth: usize, body_start: usize },
    Brace { depth: usize, body_start: usize },
    Backtick { body_start: usize },
}

struct Scanner {
    chars: Vec<char>,
    pos: usize,
    segment_start: usize,
    word_start: bool,
    subshell_depth: usize,
    min_depth_since_last: usize,
    frames: Vec<Frame>,
    segments: Vec<String>,
    segment_scopes: Vec<(usize, usize)>,
    payloads: Vec<String>,
    payload_segments: Vec<usize>,
}

impl Scanner {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
            segment_start: 0,
            word_start: true,
            subshell_depth: 0,
            min_depth_since_last: 0,
            frames: Vec::new(),
            segments: Vec::new(),
            segment_scopes: Vec::new(),
            payloads: Vec::new(),
            payload_segments: Vec::new(),
        }
    }

    fn run(mut self) -> ShellScan {
        while self.pos < self.chars.len() {
            match self.frames.last().copied() {
                None => self.step_top_level(),
                Some(Frame::Single) => self.step_single(),
                Some(Frame::AnsiC) => self.step_ansi_c(),
                Some(Frame::Double) => self.step_double(),
                Some(Frame::Paren { depth, body_start }) => self.step_paren(depth, body_start),
                Some(Frame::Brace { depth, body_start }) => self.step_brace(depth, body_start),
                Some(Frame::Backtick { body_start }) => self.step_backtick(body_start),
            }
        }
        self.flush_segment();
        ShellScan {
            segments: std::mem::take(&mut self.segments),
            segment_scopes: std::mem::take(&mut self.segment_scopes),
            payloads: std::mem::take(&mut self.payloads),
            payload_segments: std::mem::take(&mut self.payload_segments),
        }
    }

    fn current(&self) -> char {
        self.chars[self.pos]
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    /// Move the cursor forward, never past the end of the input.
    ///
    /// Several steps look one character ahead (escapes, `$'…'`, `$(`, `${`),
    /// so a trailing backslash or an unterminated opener would otherwise leave
    /// `pos` outside `chars` and make the next slice panic.
    fn advance(&mut self, count: usize) {
        self.pos = (self.pos + count).min(self.chars.len());
    }

    /// Split on unquoted `;`, `&&`, `||`, `|`, `&`, newline, `(` and `)`.
    fn separator(&mut self) {
        self.flush_segment();
        self.advance(1);
        self.segment_start = self.pos;
        self.word_start = true;
    }

    fn flush_segment(&mut self) {
        let text: String = self.chars[self.segment_start..self.pos].iter().collect();
        let text = text.trim();
        if !text.is_empty() {
            self.segments.push(text.to_string());
            self.segment_scopes
                .push((self.subshell_depth, self.min_depth_since_last));
            self.min_depth_since_last = self.subshell_depth;
        }
        self.segment_start = self.pos;
    }

    /// An unquoted `#` at the start of a word starts a comment that runs to
    /// the end of the line.
    fn skip_comment(&mut self) {
        self.flush_segment();
        while self.pos < self.chars.len() && self.current() != '\n' {
            self.advance(1);
        }
        if self.pos < self.chars.len() {
            self.advance(1);
        }
        self.segment_start = self.pos;
        self.word_start = true;
    }

    fn step_top_level(&mut self) {
        match self.current() {
            '\\' => {
                self.advance(2);
                self.word_start = false;
            }
            '\'' => {
                self.frames.push(Frame::Single);
                self.advance(1);
                self.word_start = false;
            }
            '"' => {
                self.frames.push(Frame::Double);
                self.advance(1);
                self.word_start = false;
            }
            '$' => self.step_top_level_dollar(),
            '`' => {
                self.frames.push(Frame::Backtick {
                    body_start: self.pos + 1,
                });
                self.advance(1);
                self.word_start = false;
            }
            '#' if self.word_start => self.skip_comment(),
            '(' => {
                self.separator();
                self.subshell_depth += 1;
            }
            ')' => {
                self.separator();
                self.subshell_depth = self.subshell_depth.saturating_sub(1);
                self.min_depth_since_last = self.min_depth_since_last.min(self.subshell_depth);
            }
            ';' | '&' | '|' | '\n' => self.separator(),
            c if c.is_whitespace() => {
                self.advance(1);
                self.word_start = true;
            }
            _ => {
                self.advance(1);
                self.word_start = false;
            }
        }
    }

    fn step_top_level_dollar(&mut self) {
        match self.peek() {
            Some('\'') => {
                self.frames.push(Frame::AnsiC);
                self.advance(2);
            }
            Some('"') => {
                self.frames.push(Frame::Double);
                self.advance(2);
            }
            Some('(') => {
                self.frames.push(Frame::Paren {
                    depth: 1,
                    body_start: self.pos + 2,
                });
                self.advance(2);
            }
            Some('{') => {
                self.frames.push(Frame::Brace {
                    depth: 1,
                    body_start: self.pos + 2,
                });
                self.advance(2);
            }
            _ => self.advance(1),
        }
        self.word_start = false;
    }

    fn step_single(&mut self) {
        let c = self.current();
        self.advance(1);
        if c == '\'' {
            self.frames.pop();
        }
    }

    fn step_ansi_c(&mut self) {
        let c = self.current();
        if c == '\\' {
            self.advance(2);
            return;
        }
        self.advance(1);
        if c == '\'' {
            self.frames.pop();
        }
    }

    fn step_double(&mut self) {
        match self.current() {
            '"' => {
                self.advance(1);
                self.frames.pop();
            }
            '\\' => self.advance(2),
            '$' => match self.peek() {
                Some('(') => {
                    self.frames.push(Frame::Paren {
                        depth: 1,
                        body_start: self.pos + 2,
                    });
                    self.advance(2);
                }
                Some('{') => {
                    self.frames.push(Frame::Brace {
                        depth: 1,
                        body_start: self.pos + 2,
                    });
                    self.advance(2);
                }
                _ => self.advance(1),
            },
            '`' => {
                self.frames.push(Frame::Backtick {
                    body_start: self.pos + 1,
                });
                self.advance(1);
            }
            _ => self.advance(1),
        }
    }

    fn step_paren(&mut self, depth: usize, body_start: usize) {
        match self.current() {
            '\\' => self.advance(2),
            '\'' => {
                self.frames.push(Frame::Single);
                self.advance(1);
            }
            '"' => {
                self.frames.push(Frame::Double);
                self.advance(1);
            }
            '`' => {
                self.frames.push(Frame::Backtick {
                    body_start: self.pos + 1,
                });
                self.advance(1);
            }
            '$' if self.peek() == Some('{') => {
                self.frames.push(Frame::Brace {
                    depth: 1,
                    body_start: self.pos + 2,
                });
                self.advance(2);
            }
            '$' if self.peek() == Some('\'') => {
                self.frames.push(Frame::AnsiC);
                self.advance(2);
            }
            '(' => {
                self.set_paren_depth(depth + 1);
                self.advance(1);
            }
            ')' if depth == 1 => self.close_paren(body_start),
            ')' => {
                self.set_paren_depth(depth - 1);
                self.advance(1);
            }
            _ => self.advance(1),
        }
    }

    fn step_brace(&mut self, depth: usize, body_start: usize) {
        match self.current() {
            '\\' => self.advance(2),
            '\'' => {
                self.frames.push(Frame::Single);
                self.advance(1);
            }
            '"' => {
                self.frames.push(Frame::Double);
                self.advance(1);
            }
            '`' => {
                self.frames.push(Frame::Backtick {
                    body_start: self.pos + 1,
                });
                self.advance(1);
            }
            '$' if self.peek() == Some('(') => {
                self.frames.push(Frame::Paren {
                    depth: 1,
                    body_start: self.pos + 2,
                });
                self.advance(2);
            }
            '$' if self.peek() == Some('\'') => {
                self.frames.push(Frame::AnsiC);
                self.advance(2);
            }
            '{' => {
                self.set_brace_depth(depth + 1);
                self.advance(1);
            }
            '}' if depth == 1 => self.close_brace(body_start),
            '}' => {
                self.set_brace_depth(depth - 1);
                self.advance(1);
            }
            _ => self.advance(1),
        }
    }

    fn step_backtick(&mut self, body_start: usize) {
        match self.current() {
            '\\' => self.advance(2),
            '`' => self.close_backtick(body_start),
            _ => self.advance(1),
        }
    }

    fn set_paren_depth(&mut self, depth: usize) {
        if let Some(Frame::Paren { depth: current, .. }) = self.frames.last_mut() {
            *current = depth;
        }
    }

    fn set_brace_depth(&mut self, depth: usize) {
        if let Some(Frame::Brace { depth: current, .. }) = self.frames.last_mut() {
            *current = depth;
        }
    }

    fn close_paren(&mut self, body_start: usize) {
        let close = self.pos;
        let carries = self.payload_carries_text();
        self.frames.pop();
        self.pos = close + 1;
        if carries {
            self.push_payload(self.slice(body_start, close));
        }
    }

    fn close_brace(&mut self, body_start: usize) {
        let close = self.pos;
        let carries = self.payload_carries_text();
        self.frames.pop();
        self.pos = close + 1;
        let body = self.slice(body_start, close);
        if carries && contains_command_substitution(&body) {
            self.push_payload(body);
        }
    }

    fn close_backtick(&mut self, body_start: usize) {
        let close = self.pos;
        let carries = self.payload_carries_text();
        self.frames.pop();
        self.pos = close + 1;
        if carries {
            self.push_payload(self.slice(body_start, close));
        }
    }

    /// True when the frame being closed is not nested inside a substitution
    /// frame, so its body belongs to this scan level. Nested substitutions are
    /// found again when the outer body is scanned by the caller.
    fn payload_carries_text(&self) -> bool {
        self.frames[..self.frames.len().saturating_sub(1)]
            .iter()
            .all(|frame| matches!(frame, Frame::Double))
    }

    fn push_payload(&mut self, body: String) {
        if !body.trim().is_empty() {
            // The segment currently being built has not been flushed yet, so
            // its eventual index is `segments.len()`. The payload expands
            // before that segment runs.
            self.payload_segments.push(self.segments.len());
            self.payloads.push(body);
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }
}

/// A `${…}` body only matters when it can expand to a command.
fn contains_command_substitution(body: &str) -> bool {
    body.contains("$(") || body.contains('`')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segments(input: &str) -> Vec<String> {
        scan(input).segments
    }

    fn payloads(input: &str) -> Vec<String> {
        scan(input).payloads
    }

    #[test]
    fn truncated_escapes_and_unterminated_openers_never_panic() {
        // Every step looks one character ahead; a trailing backslash or an
        // unterminated opener must clamp instead of slicing past the input.
        for input in [
            "echo foo\\",
            "\\",
            "echo \\",
            "echo 'foo",
            "echo \"foo",
            "echo $(foo",
            "echo ${foo",
            "echo `foo",
            "echo $'foo",
            "echo $\"foo",
            "rm -rf /projects/parser\\",
        ] {
            let scan = scan(input);
            assert!(
                scan.segments.len() <= 2,
                "{input:?} produced {} segments",
                scan.segments.len()
            );
        }
    }

    #[test]
    fn function_bodies_and_groups_are_kept_with_their_command() {
        assert_eq!(
            segments("f() { rm -rf /projects/parser; }"),
            ["f", "{ rm -rf /projects/parser", "}"]
        );
        assert_eq!(segments("! rm -rf x"), ["! rm -rf x"]);
    }

    #[test]
    fn splits_on_unquoted_separators() {
        assert_eq!(
            segments("a;b && c || d | e & f"),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(segments("rm -rf x\nrm -rf y"), ["rm -rf x", "rm -rf y"]);
        assert_eq!(segments("(rm -rf x)"), ["rm -rf x"]);
        assert_eq!(segments("rm -rf x &&"), ["rm -rf x"]);
    }

    #[test]
    fn keeps_separators_and_quotes_inside_quotes() {
        assert_eq!(segments("echo 'a;b && c | d'"), ["echo 'a;b && c | d'"]);
        assert_eq!(segments("echo \"a;b & c\""), ["echo \"a;b & c\""]);
        assert_eq!(segments("echo \"a\nb\""), ["echo \"a\nb\""], "newline");
        assert_eq!(segments("echo a\\;b"), ["echo a\\;b"], "escaped separator");
    }

    #[test]
    fn collects_nested_payloads() {
        assert_eq!(payloads("echo $(rm -rf x)"), ["rm -rf x"]);
        assert_eq!(payloads("echo `rm -rf x`"), ["rm -rf x"]);
        assert_eq!(payloads("echo \"$(rm -rf x)\""), ["rm -rf x"]);
        assert_eq!(payloads("echo ${x:-$(rm -rf x)}"), ["x:-$(rm -rf x)"]);
        assert_eq!(payloads("echo $(a $(b))"), ["a $(b)"]);
        assert!(payloads("echo ${x:-plain}").is_empty());
        assert!(payloads("echo '$(rm -rf x)'").is_empty());
        assert!(payloads("echo \"rm -rf x\"").is_empty());
        assert!(payloads("echo $'rm -rf x'").is_empty());
    }

    #[test]
    fn comments_are_not_commands() {
        assert_eq!(segments("rm -rf x # rm -rf /"), ["rm -rf x"]);
        assert_eq!(segments("echo foo#bar"), ["echo foo#bar"]);
        assert!(segments("# rm -rf /").is_empty());
        assert!(segments("echo hi\n# rm -rf /\nrm -rf y").contains(&"rm -rf y".into()));
    }

    #[test]
    fn words_remove_quotes_and_escapes() {
        assert_eq!(
            words("rm -rf '/projects/parser'"),
            ["rm", "-rf", "/projects/parser"]
        );
        assert_eq!(words("sh -c \"rm -rf x\""), ["sh", "-c", "rm -rf x"]);
        assert_eq!(words("echo a\\ b"), ["echo", "a b"]);
        assert_eq!(
            words("git log --grep='rm -rf'"),
            ["git", "log", "--grep=rm -rf"]
        );
        assert_eq!(words("echo \"\""), ["echo", ""]);
        assert_eq!(
            words("sh -c $'rm -rf /projects/parser'"),
            ["sh", "-c", "rm -rf /projects/parser"]
        );
        assert_eq!(words("echo $\"a b\""), ["echo", "a b"]);
    }

    #[test]
    fn unbalanced_input_terminates() {
        let unclosed = scan(&"(".repeat(10_000));
        assert!(unclosed.segments.is_empty());
        let nested = scan(&format!("echo {}", "$(".repeat(5_000)));
        assert!(nested.segments.len() <= 1);
        assert!(nested.payloads.len() <= 1);
    }
}
