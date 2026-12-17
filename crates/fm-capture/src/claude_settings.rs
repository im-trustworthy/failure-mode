//! Editing Claude Code's `settings.json` without disturbing anything else in it.
//!
//! Three promises are kept here, for `failuremode connect claude`, `failuremode disconnect
//! claude` and the setup tools alike:
//!
//! - **The hook command is safe to hand to a shell.** Every part is quoted, and the address
//!   has to be a plain http or https address.
//! - **Only the hooks change.** The file is edited as text: key order, number text, spacing
//!   and line endings stay as they were, and what is written differs from the original bytes
//!   only where a hook was added, repaired or removed. A file that cannot be edited that way
//!   is refused, with the reason.
//! - **The write is all or nothing.** The new text goes to a temporary file in the same
//!   folder, which then takes the place of the old one, and the result is read back.
//!
//! Nothing in this file may stop the program, whatever the settings file holds. So no text
//! or list is cut or indexed directly: every position goes through [`part`] or a checked
//! lookup, and the two lints below refuse anything else.

#![deny(clippy::indexing_slicing, clippy::string_slice)]

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

/// The three Claude Code events FailureMode listens to, with the name each has on the
/// `failuremode hook --event` command line.
pub const CLAUDE_HOOK_EVENTS: [(&str, &str); 3] = [
    ("PostToolUse", "post-tool-use"),
    ("PostToolUseFailure", "post-tool-use-failure"),
    ("Stop", "stop"),
];

/// The address `failuremode hook` sends to when its command line names none.
pub const DEFAULT_HOOK_SERVER: &str = "http://127.0.0.1:4318";

/// Why a settings file, an address or a program path was refused. The words are plain and
/// hold no path, so a caller can put its own name for the file in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectRefusal {
    /// Words that finish the sentence "<the settings file> ...".
    File(String),
    /// A whole sentence about the address or the program path.
    Other(String),
}

impl fmt::Display for ConnectRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectRefusal::File(reason) => write!(f, "the settings file {reason}"),
            ConnectRefusal::Other(sentence) => f.write_str(sentence),
        }
    }
}

impl std::error::Error for ConnectRefusal {}

fn file_refusal(reason: impl Into<String>) -> ConnectRefusal {
    ConnectRefusal::File(reason.into())
}

// ---------------------------------------------------------------------------------------
// The hook command line
// ---------------------------------------------------------------------------------------

/// Quotes one word for a POSIX shell. A word made only of letters, digits and `_@%+=:,./-`
/// is left as it is. Anything else goes inside single quotes, where the shell reads every
/// character literally.
pub fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Splits a command line into words the way a POSIX shell does, when it is nothing but
/// plain and quoted words. Returns `None` for anything a shell would treat specially:
/// variables, command substitution, pipes, redirects, several commands, patterns.
pub fn shell_words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => word.push(other),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            escaped @ ('"' | '\\' | '$' | '`') => word.push(escaped),
                            '\n' => return None,
                            other => {
                                word.push('\\');
                                word.push(other);
                            }
                        },
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next()? {
                    '\n' => return None,
                    escaped => word.push(escaped),
                }
            }
            '~' if !in_word && matches!(chars.peek(), None | Some('/' | ' ' | '\t')) => {
                // A leading `~` is the home folder to a shell.
                let home = std::env::var("HOME").ok().filter(|home| !home.is_empty())?;
                word.push_str(home.trim_end_matches('/'));
                in_word = true;
            }
            ';' | '|' | '&' | '<' | '>' | '(' | ')' | '$' | '`' | '{' | '}' | '*' | '?' | '['
            | ']' | '#' | '!' | '\n' | '\r' => return None,
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

/// Checks that `raw` is a plain http or https address: a host, an optional port and an
/// optional path. A user name, a password, a query, spaces and shell characters are all
/// refused. Returns the address without a trailing slash.
pub fn plain_http_address(raw: &str) -> Result<String, String> {
    let address = raw.trim();
    let rest = address
        .strip_prefix("http://")
        .or_else(|| address.strip_prefix("https://"))
        .ok_or("it does not start with http:// or https://")?;
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err("it has a user name or a password in it".to_string());
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or("its host is not complete")?;
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return Err("its host has characters that do not belong in an address".to_string());
        }
        match after.strip_prefix(':') {
            Some(port) => (host, Some(port)),
            None if after.is_empty() => (host, None),
            None => return Err("its host is not complete".to_string()),
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err("it has no host".to_string());
    }
    if !authority.starts_with('[')
        && !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err("its host has characters that do not belong in an address".to_string());
    }
    if let Some(port) = port {
        let known = !port.is_empty()
            && port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n));
        if !known {
            return Err("its port is not a number from 1 to 65535".to_string());
        }
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-._~%".contains(&b))
    {
        return Err(
            "the part after the host has characters that do not belong in a plain address"
                .to_string(),
        );
    }
    Ok(address.trim_end_matches('/').to_string())
}

/// The command line of one FailureMode hook, with every part quoted for the shell.
pub fn hook_command(binary_path: &str, event_flag: &str, server_url: &str) -> String {
    format!(
        "{} hook --event {} --server {}",
        shell_quote(binary_path),
        shell_quote(event_flag),
        shell_quote(server_url)
    )
}

/// A hook command recognised as FailureMode's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHook {
    /// The program the shell would run, or the program this command was meant to run when
    /// `unquoted` is set.
    pub program: String,
    /// The value of `--event`.
    pub event: String,
    /// The value of `--server`, when the command names one.
    pub server: Option<String>,
    /// True for a command written without quotes around a path that needs them. A shell
    /// does not run it as it was meant.
    pub unquoted: bool,
}

fn file_name_of(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn is_failuremode_file_name(name: &str) -> bool {
    name == "failuremode" || name == "failuremode.exe"
}

fn flag_value<'a>(words: &'a [String], flag: &str) -> Option<&'a str> {
    let with_equals = format!("{flag}=");
    words.iter().enumerate().find_map(|(at, word)| {
        if word == flag {
            words.get(at + 1).map(String::as_str)
        } else {
            word.strip_prefix(&with_equals)
        }
    })
}

/// Reads a hook command and says whether it is FailureMode's: the program is this program
/// (`binary_path`) or a file named exactly `failuremode`, and its arguments are `hook
/// --event <name>`. A command that only looks alike, such as `not-failuremode-wrapper hook
/// --event stop`, is somebody else's and is never counted, repaired or removed.
pub fn parse_failuremode_hook(command: &str, binary_path: &str) -> Option<ParsedHook> {
    if let Some(words) = shell_words(command) {
        if let [program, verb, rest @ ..] = words.as_slice() {
            if verb == "hook"
                && !rest.is_empty()
                && (program == binary_path || is_failuremode_file_name(file_name_of(program)))
            {
                let event = flag_value(rest, "--event")?;
                return Some(ParsedHook {
                    program: program.clone(),
                    event: event.to_string(),
                    server: flag_value(rest, "--server").map(str::to_string),
                    unquoted: false,
                });
            }
        }
    }

    // A command FailureMode wrote before it quoted the program path: the path is everything
    // in front of ` hook --event `. It counts only when that path really is this program or
    // a program file named `failuremode`.
    let (program, rest) = command.split_once(" hook --event ")?;
    let program = program.trim();
    let is_program = program == binary_path
        || (program.starts_with('/')
            && is_failuremode_file_name(file_name_of(program))
            && Path::new(program).is_file());
    if !is_program {
        return None;
    }
    // Everything after the program still has to be plain words: a command that goes on to
    // run something else is not one FailureMode wrote.
    let rest_words = shell_words(rest)?;
    let event = rest_words.first()?.clone();
    let server = flag_value(&rest_words, "--server").map(str::to_string);
    Some(ParsedHook {
        program: program.to_string(),
        event,
        server,
        unquoted: true,
    })
}

fn same_address(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

fn on_the_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| is_runnable_file(&dir.join(name)).is_ok())
    })
}

fn is_runnable_file(path: &Path) -> Result<(), &'static str> {
    let Ok(metadata) = fs::metadata(path) else {
        return Err("is not there");
    };
    if !metadata.is_file() {
        return Err("is not a program file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err("is not marked as a program that can be run");
        }
    }
    Ok(())
}

/// What is wrong with a FailureMode hook, or `None` when it would do its job: the program
/// has to exist and be runnable, and when `expected_server` is given the hook has to send
/// its runs there. The words finish the sentence "FailureMode's hooks are in the file but".
pub fn hook_problem(hook: &ParsedHook, expected_server: Option<&str>) -> Option<String> {
    if hook.unquoted && shell_quote(&hook.program) != hook.program {
        return Some(format!(
            "will not run: the path to the program, {}, is written without quotes, so the shell cannot run it",
            hook.program
        ));
    }
    if hook.program.contains('/') {
        if let Err(why) = is_runnable_file(Path::new(&hook.program)) {
            return Some(format!("will not run: the program {} {why}", hook.program));
        }
    } else if !on_the_path(&hook.program) {
        return Some(format!(
            "will not run: the program `{}` was not found on the PATH",
            hook.program
        ));
    }
    if let Some(expected) = expected_server {
        let actual = hook.server.as_deref().unwrap_or(DEFAULT_HOOK_SERVER);
        if !same_address(actual, expected) {
            return Some(format!(
                "send their runs somewhere else: to {actual}, and this FailureMode is at {expected}"
            ));
        }
    }
    None
}

/// What a settings file says in one place: nothing, something that is not text, or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen<'a> {
    Missing,
    NotText,
    Text(&'a str),
}

impl<'a> Seen<'a> {
    fn of_value(value: Option<&'a Value>) -> Self {
        match value {
            None => Seen::Missing,
            Some(Value::String(text)) => Seen::Text(text),
            Some(_) => Seen::NotText,
        }
    }

    fn of_node(node: Option<&'a Node>) -> Self {
        match node.map(|node| &node.kind) {
            None => Seen::Missing,
            Some(Kind::Text(text)) => Seen::Text(text),
            Some(_) => Seen::NotText,
        }
    }

    fn shown(self) -> String {
        match self {
            Seen::Missing => "nothing".to_string(),
            Seen::NotText => "something that is not text".to_string(),
            Seen::Text(text) => {
                let short: String = text.chars().take(40).collect();
                format!("\"{short}\"")
            }
        }
    }
}

/// True for a matcher that lets a hook run for every tool: `*`, empty, or none at all.
fn matches_every_tool(matcher: Seen<'_>) -> bool {
    matches!(matcher, Seen::Missing | Seen::Text("") | Seen::Text("*"))
}

/// What is wrong with the way a FailureMode hook is set in the file, when it is not the way
/// `connect` writes it: a `type` other than `command`, so Claude Code does not run it as a
/// program, or a matcher that keeps it from running for every tool. Claude Code takes no
/// notice of a matcher on `Stop`, so none is wrong there. The words finish the sentence
/// "FailureMode's hooks are in the file but".
pub fn altered_problem(event: &str, matcher: Seen<'_>, kind: Seen<'_>) -> Option<String> {
    if kind != Seen::Text("command") {
        return Some(match kind {
            Seen::Missing => format!(
                "have been altered: the hook for {event} has no `type`, and Claude Code runs a program only for `\"type\": \"command\"`"
            ),
            other => format!(
                "have been altered: the hook for {event} has the type {}, and Claude Code runs a program only for `\"type\": \"command\"`",
                other.shown()
            ),
        });
    }
    if event != "Stop" && !matches_every_tool(matcher) {
        return Some(format!(
            "have been altered: the hook for {event} has the matcher {}, so it runs for some tools only, or for none",
            matcher.shown()
        ));
    }
    None
}

// ---------------------------------------------------------------------------------------
// Reading the file as text: where each part starts and ends
// ---------------------------------------------------------------------------------------

#[derive(Debug)]
enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    Text(String),
    Other,
}

#[derive(Debug)]
struct Member {
    key: String,
    key_start: usize,
    value: Node,
}

/// One JSON value and the bytes it occupies: `start..end`.
#[derive(Debug)]
struct Node {
    start: usize,
    end: usize,
    kind: Kind,
}

impl Node {
    fn member(&self, key: &str) -> Option<&Node> {
        match &self.kind {
            Kind::Object(members) => members.iter().find(|m| m.key == key).map(|m| &m.value),
            _ => None,
        }
    }

    /// The bytes of each child: a member from its key to the end of its value, or an item.
    fn children(&self) -> Vec<(usize, usize)> {
        match &self.kind {
            Kind::Object(members) => members.iter().map(|m| (m.key_start, m.value.end)).collect(),
            Kind::Array(items) => items.iter().map(|item| (item.start, item.end)).collect(),
            _ => Vec::new(),
        }
    }
}

struct Scanner<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
    duplicate: Option<String>,
}

impl<'a> Scanner<'a> {
    fn skip_space(&mut self) {
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn string(&mut self) -> Option<(usize, usize, String)> {
        let start = self.at;
        if self.bytes.get(self.at) != Some(&b'"') {
            return None;
        }
        self.at += 1;
        loop {
            match self.bytes.get(self.at)? {
                b'"' => {
                    self.at += 1;
                    break;
                }
                b'\\' => self.at += 2,
                _ => self.at += 1,
            }
        }
        let decoded = serde_json::from_str::<String>(self.text.get(start..self.at)?).ok()?;
        Some((start, self.at, decoded))
    }

    fn value(&mut self, depth: usize) -> Option<Node> {
        if depth > 200 {
            return None;
        }
        self.skip_space();
        let start = self.at;
        let kind = match self.bytes.get(self.at)? {
            b'{' => {
                self.at += 1;
                let mut members: Vec<Member> = Vec::new();
                loop {
                    self.skip_space();
                    match self.bytes.get(self.at)? {
                        b'}' => {
                            self.at += 1;
                            break;
                        }
                        b',' => self.at += 1,
                        _ => {
                            let (key_start, _, key) = self.string()?;
                            self.skip_space();
                            if self.bytes.get(self.at) != Some(&b':') {
                                return None;
                            }
                            self.at += 1;
                            let value = self.value(depth + 1)?;
                            if self.duplicate.is_none() && members.iter().any(|m| m.key == key) {
                                self.duplicate = Some(key.clone());
                            }
                            members.push(Member { key, key_start, value });
                        }
                    }
                }
                Kind::Object(members)
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    match self.bytes.get(self.at)? {
                        b']' => {
                            self.at += 1;
                            break;
                        }
                        b',' => self.at += 1,
                        _ => items.push(self.value(depth + 1)?),
                    }
                }
                Kind::Array(items)
            }
            b'"' => Kind::Text(self.string()?.2),
            _ => {
                while self
                    .bytes
                    .get(self.at)
                    .is_some_and(|byte| !matches!(byte, b',' | b'}' | b']') && !byte.is_ascii_whitespace())
                {
                    self.at += 1;
                }
                Kind::Other
            }
        };
        Some(Node { start, end: self.at, kind })
    }
}

/// Why a settings file with this text cannot be edited safely, when it cannot: it is not
/// valid JSON, or it says a key twice. `None` for an empty file and for one that reads well.
pub fn settings_text_problem(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim().is_empty() {
        return None;
    }
    match scan(text) {
        Ok(_) => None,
        Err(ConnectRefusal::File(reason)) => Some(reason),
        Err(ConnectRefusal::Other(sentence)) => Some(sentence),
    }
}

/// Reads valid JSON text into a tree of positions. Refuses a file that says the same key
/// twice in one object: programs disagree about which one counts, so no edit is safe.
fn scan(text: &str) -> Result<Node, ConnectRefusal> {
    let mut scanner = Scanner { bytes: text.as_bytes(), text, at: 0, duplicate: None };
    let root = scanner
        .value(0)
        .ok_or_else(|| file_refusal("is laid out in a way FailureMode cannot edit safely"))?;
    if let Some(key) = scanner.duplicate {
        return Err(file_refusal(format!(
            "has the key \"{key}\" twice in one place, and programs disagree about which one counts"
        )));
    }
    Ok(root)
}

// ---------------------------------------------------------------------------------------
// Writing new text into the file
// ---------------------------------------------------------------------------------------

/// One change to the text: `remove` bytes at `at` give way to `insert`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub at: usize,
    pub remove: usize,
    pub insert: String,
}

/// A small JSON value whose keys keep the order they are given in.
enum Piece {
    Object(Vec<(&'static str, Piece)>),
    Array(Vec<Piece>),
    Text(String),
}

struct Layout {
    unit: String,
    newline: &'static str,
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
}

/// Writes `piece` over several lines. The first line carries no indent: the caller has
/// already written it. Every later line starts with `indent`.
fn render(piece: &Piece, layout: &Layout, indent: &str) -> String {
    let inner = format!("{indent}{}", layout.unit);
    let nl = layout.newline;
    match piece {
        Piece::Text(text) => json_string(text),
        Piece::Object(members) => {
            let body: Vec<String> = members
                .iter()
                .map(|(key, value)| format!("{inner}{}: {}", json_string(key), render(value, layout, &inner)))
                .collect();
            format!("{{{nl}{}{nl}{indent}}}", body.join(&format!(",{nl}")))
        }
        Piece::Array(items) => {
            let body: Vec<String> = items
                .iter()
                .map(|item| format!("{inner}{}", render(item, layout, &inner)))
                .collect();
            format!("[{nl}{}{nl}{indent}]", body.join(&format!(",{nl}")))
        }
    }
}

fn render_compact(piece: &Piece) -> String {
    match piece {
        Piece::Text(text) => json_string(text),
        Piece::Object(members) => format!(
            "{{{}}}",
            members
                .iter()
                .map(|(key, value)| format!("{}:{}", json_string(key), render_compact(value)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Piece::Array(items) => format!(
            "[{}]",
            items.iter().map(render_compact).collect::<Vec<_>>().join(",")
        ),
    }
}

/// One thing to add to an object (with its key) or to a list (without).
struct NewChild {
    key: Option<&'static str>,
    value: Piece,
}

impl NewChild {
    fn render(&self, layout: &Layout, indent: &str) -> String {
        match self.key {
            Some(key) => format!("{}: {}", json_string(key), render(&self.value, layout, indent)),
            None => render(&self.value, layout, indent),
        }
    }

    fn render_compact(&self) -> String {
        match self.key {
            Some(key) => format!("{}:{}", json_string(key), render_compact(&self.value)),
            None => render_compact(&self.value),
        }
    }
}

/// A position in `text` that is safe to cut at: one past the end becomes the end, and one
/// inside a character moves back to where that character starts.
fn settle(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at = at.saturating_sub(1);
    }
    at
}

/// The text from `from` to `to`. It never fails, whatever the positions are: they are
/// settled first, and an end that comes before the start gives no text.
fn part(text: &str, from: usize, to: usize) -> &str {
    text.get(settle(text, from)..settle(text, to)).unwrap_or("")
}

fn line_start(text: &str, at: usize) -> usize {
    part(text, 0, at).rfind('\n').map(|n| n + 1).unwrap_or(0)
}

fn leading_space(text: &str, from: usize) -> &str {
    let rest = part(text, from, text.len());
    let len = rest.len().saturating_sub(rest.trim_start_matches([' ', '\t']).len());
    part(rest, 0, len)
}

/// Works out the text that adds `children` at the end of `container`, laid out like what is
/// already there. Nothing that exists is moved or rewritten.
fn insertion(text: &str, container: &Node, layout: &Layout, children: &[NewChild]) -> Edit {
    let existing = container.children();
    if let Some(&(last_start, last_end)) = existing.last() {
        let start = line_start(text, last_start);
        let lead = part(text, start, last_start);
        if start > 0 && lead.chars().all(|c| c == ' ' || c == '\t') {
            let nl = layout.newline;
            let added: Vec<String> = children
                .iter()
                .map(|child| format!("{lead}{}", child.render(layout, lead)))
                .collect();
            return Edit {
                at: last_end,
                remove: 0,
                insert: format!(",{nl}{}", added.join(&format!(",{nl}"))),
            };
        }
        let added: Vec<String> = children.iter().map(NewChild::render_compact).collect();
        return Edit { at: last_end, remove: 0, insert: format!(",{}", added.join(",")) };
    }

    // An empty object or list.
    let inside = part(text, container.start + 1, container.end.saturating_sub(1));
    let own_line = line_start(text, container.start);
    let whole_file_on_one_line = !text.trim_end().contains('\n') && text.trim().len() > 2;
    if whole_file_on_one_line {
        let added: Vec<String> = children.iter().map(NewChild::render_compact).collect();
        return Edit { at: container.start + 1, remove: 0, insert: added.join(",") };
    }
    let nl = layout.newline;
    let container_indent = leading_space(text, own_line).to_string();
    let indent = format!("{container_indent}{}", layout.unit);
    let added: Vec<String> = children
        .iter()
        .map(|child| format!("{indent}{}", child.render(layout, &indent)))
        .collect();
    let mut insert = format!("{nl}{}", added.join(&format!(",{nl}")));
    if !inside.contains('\n') {
        insert.push_str(nl);
        insert.push_str(&container_indent);
    }
    Edit { at: container.start + 1, remove: 0, insert }
}

fn apply_edits(text: &str, edits: &[Edit]) -> String {
    let mut ordered: Vec<&Edit> = edits.iter().collect();
    ordered.sort_by_key(|edit| edit.at);
    let mut out = String::with_capacity(text.len() + edits.iter().map(|e| e.insert.len()).sum::<usize>());
    let mut at = 0;
    for edit in ordered {
        out.push_str(part(text, at, edit.at));
        out.push_str(&edit.insert);
        at = edit.at.saturating_add(edit.remove).max(at);
    }
    out.push_str(part(text, at, text.len()));
    out
}

fn hook_entry(command: String) -> Piece {
    Piece::Object(vec![
        ("matcher", Piece::Text("*".to_string())),
        (
            "hooks",
            Piece::Array(vec![Piece::Object(vec![
                ("type", Piece::Text("command".to_string())),
                ("command", Piece::Text(command)),
            ])]),
        ),
    ])
}

fn detect_layout(text: &str, root: &Node) -> Layout {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let unit = root
        .children()
        .first()
        .map(|&(first, _)| {
            let start = line_start(text, first);
            part(text, start, first)
        })
        .filter(|lead| !lead.is_empty() && lead.chars().all(|c| c == ' ' || c == '\t'))
        .unwrap_or("  ")
        .to_string();
    Layout { unit, newline }
}

// ---------------------------------------------------------------------------------------
// Where the settings file really is
// ---------------------------------------------------------------------------------------

/// The file a settings path leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsTarget {
    /// The file that is read and written. The same as the path asked for unless that is a
    /// link.
    pub write_path: PathBuf,
    /// Set when the path asked for is a symbolic link: the file it points to.
    pub link_to: Option<PathBuf>,
    /// False when there is no file yet.
    pub exists: bool,
}

fn is_link_loop(err: &std::io::Error) -> bool {
    // ELOOP: 62 on macOS and the BSDs, 40 on Linux.
    matches!(err.raw_os_error(), Some(62) | Some(40))
        || err.to_string().to_ascii_lowercase().contains("symbolic links")
}

/// Follows a settings path to the file behind it. A link to a regular file is followed. A
/// link that leads nowhere, to a folder, or round in a circle is refused.
pub fn resolve_settings_target(path: &Path) -> Result<SettingsTarget, ConnectRefusal> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SettingsTarget { write_path: path.to_path_buf(), link_to: None, exists: false });
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(file_refusal("is inside something that is not a folder"));
        }
        Err(_) => return Err(file_refusal("could not be read")),
    };
    if metadata.file_type().is_symlink() {
        let real = match fs::canonicalize(path) {
            Ok(real) => real,
            Err(err) if is_link_loop(&err) => {
                return Err(file_refusal("is a link that leads back to itself"));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(file_refusal("is a link to a file that is not there"));
            }
            Err(_) => return Err(file_refusal("is a link that could not be followed")),
        };
        let real_metadata =
            fs::metadata(&real).map_err(|_| file_refusal("is a link that could not be followed"))?;
        if real_metadata.is_dir() {
            return Err(file_refusal("is a link to a folder, not to a file"));
        }
        if !real_metadata.is_file() {
            return Err(file_refusal("is a link to something that is not an ordinary file"));
        }
        return Ok(SettingsTarget { write_path: real.clone(), link_to: Some(real), exists: true });
    }
    if metadata.is_dir() {
        return Err(file_refusal("is a folder, not a file"));
    }
    if !metadata.is_file() {
        return Err(file_refusal("is not an ordinary file"));
    }
    Ok(SettingsTarget { write_path: path.to_path_buf(), link_to: None, exists: true })
}

/// The newest backup `failuremode connect claude` left beside `path` that holds something,
/// with its size. Worth pointing at when the file itself is empty or broken.
pub fn newest_connect_backup(path: &Path) -> Option<(PathBuf, u64)> {
    let parent = path.parent()?;
    let prefix = format!("{}.failuremode.", path.file_name()?.to_string_lossy());
    let mut backups: Vec<PathBuf> = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|candidate| {
            candidate
                .file_name()
                .map(|name| name.to_string_lossy())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bak"))
        })
        .collect();
    backups.sort();
    backups.into_iter().rev().find_map(|backup| {
        let size = fs::metadata(&backup).ok()?.len();
        let holds_text = fs::read(&backup)
            .ok()
            .is_some_and(|bytes| !bytes.iter().all(u8::is_ascii_whitespace));
        holds_text.then_some((backup, size))
    })
}

// ---------------------------------------------------------------------------------------
// The plan
// ---------------------------------------------------------------------------------------

/// A hook of ours that is in the file and would not work, with what it says now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairedHook {
    pub event: &'static str,
    pub was: String,
    pub why: String,
}

/// What connecting Claude Code would do to one settings file, worked out without writing
/// anything. [`apply_claude_connect`] carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeConnectPlan {
    /// The path asked for. It may be a link.
    pub settings_path: PathBuf,
    /// The file that is read and written.
    pub write_path: PathBuf,
    /// Set when `settings_path` is a symbolic link: the file it points to.
    pub link_to: Option<PathBuf>,
    /// The file as it is now, byte for byte. `None` when there is no file yet.
    pub before: Option<Vec<u8>>,
    /// The text the file would hold afterwards. It differs from `before` only by `edits`.
    pub after: String,
    /// The events a FailureMode hook would be added for.
    pub added_events: Vec<&'static str>,
    /// The FailureMode hooks that are there, would not work, and would be rewritten.
    pub repaired: Vec<RepairedHook>,
    /// Every change to the text of `before`, in order.
    pub edits: Vec<Edit>,
    /// True when the file has other names (hard links). They stop following it once it is
    /// replaced.
    pub has_other_names: bool,
}

impl ClaudeConnectPlan {
    /// True when the file would change.
    pub fn changes_hooks(&self) -> bool {
        !self.edits.is_empty()
    }

    fn before_text(&self) -> &str {
        self.before
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }

    /// Every changed line of the file, with `context` unchanged lines around each change:
    /// `-` for a line as it is now, `+` for a line as it would be. The length of the file
    /// makes no difference, because only the changed places are shown.
    pub fn difference(&self, context: usize) -> String {
        // A byte order mark at the start of the file is kept and is not a line to show.
        const BOM: &str = "\u{feff}";
        let before = self.before_text();
        match (before.strip_prefix(BOM), self.after.strip_prefix(BOM)) {
            (Some(before), Some(after)) => {
                let edits: Vec<Edit> = self
                    .edits
                    .iter()
                    .map(|edit| Edit {
                        at: edit.at.saturating_sub(BOM.len()),
                        remove: edit.remove,
                        insert: edit.insert.clone(),
                    })
                    .collect();
                text_difference(before, after, &edits, context)
            }
            _ => text_difference(before, &self.after, &self.edits, context),
        }
    }
}

const LONG_LINE: usize = 2000;

fn line_end(text: &str, at: usize) -> usize {
    let at = settle(text, at);
    part(text, at, text.len()).find('\n').map(|n| at + n).unwrap_or(text.len())
}

fn display_lines(block: &str) -> Vec<&str> {
    block.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

/// `at` moved by `by`, never below zero.
fn moved(at: usize, by: i64) -> usize {
    let at = i64::try_from(at).unwrap_or(i64::MAX);
    usize::try_from(at.saturating_add(by)).unwrap_or(0)
}

/// Shows what `edits` do to `before`, a few lines around each change. Any text and any
/// edits give an answer: positions that make no sense show less, and never stop the program.
pub fn text_difference(before: &str, after: &str, edits: &[Edit], context: usize) -> String {
    if edits.is_empty() {
        return String::new();
    }
    let mut ordered: Vec<&Edit> = edits.iter().collect();
    ordered.sort_by_key(|edit| edit.at);

    // Each change as the whole lines it touches, before and after.
    struct Hunk {
        old: (usize, usize),
        new: (usize, usize),
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut shift: i64 = 0;
    for edit in ordered {
        let old_start = line_start(before, edit.at.saturating_sub(1));
        let old_end = line_end(before, edit.at.saturating_add(edit.remove));
        let grown = i64::try_from(edit.insert.len())
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(edit.remove).unwrap_or(i64::MAX));
        let new_start = moved(old_start, shift);
        let new_end = moved(old_end, shift.saturating_add(grown));
        shift = shift.saturating_add(grown);
        match hunks.last_mut() {
            Some(last) if old_start <= last.old.1.saturating_add(1) => {
                last.old.1 = old_end;
                last.new.1 = new_end;
            }
            _ => hunks.push(Hunk { old: (old_start, old_end), new: (new_start, new_end) }),
        }
    }

    let mut out = String::new();
    let mut shown_to = 0usize;
    for hunk in &hunks {
        let mut old_lines = display_lines(part(before, hunk.old.0, hunk.old.1));
        let mut new_lines = display_lines(part(after, hunk.new.0, hunk.new.1));
        if before.is_empty() {
            old_lines.clear();
        }

        // Lines before the change, never repeating one already shown.
        let mut lead: Vec<&str> = Vec::new();
        let mut at = hunk.old.0;
        while lead.len() < context && at > shown_to {
            let start = line_start(before, at.saturating_sub(1));
            if start < shown_to {
                break;
            }
            let line = part(before, start, at.saturating_sub(1));
            lead.push(line.strip_suffix('\r').unwrap_or(line));
            at = start;
        }
        if at > shown_to {
            out.push_str("  ...\n");
        }
        for line in lead.iter().rev() {
            out.push_str(&format!("  {}\n", clip(line)));
        }

        // Whole lines that are the same on both sides are shown once, unmarked.
        let same_head = old_lines
            .iter()
            .zip(new_lines.iter())
            .take_while(|(old, new)| old == new)
            .count();
        for line in old_lines.drain(..same_head) {
            out.push_str(&format!("  {}\n", clip(line)));
        }
        new_lines.drain(..same_head);
        let same_tail = old_lines
            .iter()
            .rev()
            .zip(new_lines.iter().rev())
            .take_while(|(old, new)| old == new)
            .count();
        let tail: Vec<&str> = old_lines.split_off(old_lines.len().saturating_sub(same_tail));
        new_lines.truncate(new_lines.len().saturating_sub(same_tail));

        if old_lines.iter().chain(new_lines.iter()).any(|line| line.len() > LONG_LINE) {
            // A file written on one line: show the characters that change, not the line.
            out.push_str("  (this line is very long, so only the text that changes is shown)\n");
            for edit in edits.iter().filter(|e| e.at >= hunk.old.0 && e.at <= hunk.old.1) {
                if edit.remove > 0 {
                    out.push_str(&format!(
                        "- {}\n",
                        part(before, edit.at, edit.at.saturating_add(edit.remove))
                    ));
                }
                for line in display_lines(&edit.insert) {
                    out.push_str(&format!("+ {line}\n"));
                }
            }
        } else {
            for line in &old_lines {
                out.push_str(&format!("- {line}\n"));
            }
            for line in &new_lines {
                out.push_str(&format!("+ {line}\n"));
            }
        }
        for line in &tail {
            out.push_str(&format!("  {}\n", clip(line)));
        }

        // Lines after the change.
        let mut at = hunk.old.1;
        let mut trailing = 0;
        while trailing < context && at < before.len() {
            let start = at + 1;
            if start > before.len() {
                break;
            }
            let end = line_end(before, start);
            let line = part(before, start, end);
            if start == before.len() && line.is_empty() {
                break;
            }
            out.push_str(&format!("  {}\n", clip(line.strip_suffix('\r').unwrap_or(line))));
            at = end.max(start);
            trailing += 1;
        }
        shown_to = at.min(before.len());
    }
    if shown_to < before.trim_end().len() {
        out.push_str("  ...\n");
    }
    out
}

/// An unchanged line shown for context, cut short when it is very long.
fn clip(line: &str) -> String {
    if line.len() <= 300 {
        return line.to_string();
    }
    let head: String = line.chars().take(120).collect();
    format!("{head} ... (line cut short)")
}

/// Why text could not be read as JSON, in words that are true of it. A number too large to
/// hold and nesting deeper than this program follows are both valid JSON, so they are not
/// called invalid.
pub fn json_problem(err: &serde_json::Error) -> &'static str {
    let said = err.to_string();
    if said.contains("number out of range") || said.contains("recursion limit") {
        "has a number or a depth this tool does not handle"
    } else {
        "is not valid JSON"
    }
}

fn bom_and_text(bytes: &[u8]) -> Result<(&str, &str), ConnectRefusal> {
    let text = std::str::from_utf8(bytes).map_err(|_| file_refusal("is not UTF-8 text"))?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    })
}

fn command_of(hook: &Node) -> Option<(&Node, &str)> {
    let command = hook.member("command")?;
    match &command.kind {
        Kind::Text(text) => Some((command, text.as_str())),
        _ => None,
    }
}

/// Reads a Claude Code `settings.json` and works out the file connecting Claude Code would
/// leave: the same bytes, with a FailureMode hook added for `PostToolUse`,
/// `PostToolUseFailure` and `Stop` where none works, and a FailureMode hook that is there
/// and would not work rewritten. Nothing is written and no backup is made.
pub fn plan_claude_connect(
    settings_path: &Path,
    binary_path: &str,
    server_url: &str,
) -> anyhow::Result<ClaudeConnectPlan> {
    if binary_path.trim().is_empty() || binary_path.chars().any(char::is_control) {
        return Err(ConnectRefusal::Other(
            "The path to the failuremode program has a line break or another control character in it, so no hook can be written for it. Move the program to a folder with a plain name.".to_string(),
        )
        .into());
    }
    let server = plain_http_address(server_url).map_err(|why| {
        ConnectRefusal::Other(format!(
            "The FailureMode address is not a plain http or https address: {why}. A hook would hand it to a shell, so it has to be a host, an optional port and nothing else."
        ))
    })?;

    let target = resolve_settings_target(settings_path)?;
    let before = if target.exists {
        Some(fs::read(&target.write_path).map_err(|_| file_refusal("could not be read"))?)
    } else {
        None
    };
    let has_other_names = other_names(&target.write_path);

    let (bom, text) = match &before {
        Some(bytes) => bom_and_text(bytes)?,
        None => ("", ""),
    };
    let wanted = |flag: &str| hook_command(binary_path, flag, &server);
    let mut added_events = Vec::new();
    let mut repaired = Vec::new();
    let mut edits: Vec<Edit> = Vec::new();

    if text.trim().is_empty() {
        let layout = Layout { unit: "  ".to_string(), newline: "\n" };
        let events: Vec<(&'static str, Piece)> = CLAUDE_HOOK_EVENTS
            .iter()
            .map(|(event, flag)| (*event, Piece::Array(vec![hook_entry(wanted(flag))])))
            .collect();
        let whole = render(&Piece::Object(vec![("hooks", Piece::Object(events))]), &layout, "");
        // A file of blank lines keeps them: the settings go in front, and no line is removed.
        edits.push(Edit { at: 0, remove: 0, insert: format!("{whole}\n") });
        added_events.extend(CLAUDE_HOOK_EVENTS.iter().map(|(event, _)| *event));
    } else {
        let parsed: Value = serde_json::from_str(text).map_err(|err| file_refusal(json_problem(&err)))?;
        if !parsed.is_object() {
            return Err(file_refusal("does not hold a JSON object, which is what Claude Code settings are").into());
        }
        let root = scan(text)?;
        let layout = detect_layout(text, &root);
        match root.member("hooks") {
            None => {
                let events: Vec<(&'static str, Piece)> = CLAUDE_HOOK_EVENTS
                    .iter()
                    .map(|(event, flag)| (*event, Piece::Array(vec![hook_entry(wanted(flag))])))
                    .collect();
                edits.push(insertion(
                    text,
                    &root,
                    &layout,
                    &[NewChild { key: Some("hooks"), value: Piece::Object(events) }],
                ));
                added_events.extend(CLAUDE_HOOK_EVENTS.iter().map(|(event, _)| *event));
            }
            Some(hooks) => {
                if !matches!(hooks.kind, Kind::Object(_)) {
                    return Err(file_refusal("has a `hooks` setting that is not an object").into());
                }
                let mut missing: Vec<NewChild> = Vec::new();
                for (event, flag) in CLAUDE_HOOK_EVENTS {
                    let Some(list) = hooks.member(event) else {
                        missing.push(NewChild {
                            key: Some(event),
                            value: Piece::Array(vec![hook_entry(wanted(flag))]),
                        });
                        added_events.push(event);
                        continue;
                    };
                    let Kind::Array(entries) = &list.kind else {
                        return Err(file_refusal(format!("has a `hooks.{event}` setting that is not a list")).into());
                    };
                    // Every FailureMode hook for this event: the entry it is in, its place
                    // in that entry, and what it says.
                    struct Ours<'a> {
                        entry: &'a Node,
                        inner: &'a Node,
                        index: usize,
                        hook: &'a Node,
                        command_node: &'a Node,
                        command: &'a str,
                        parsed: ParsedHook,
                        alone: bool,
                    }
                    let mut ours: Vec<Ours> = Vec::new();
                    for entry in entries {
                        if !matches!(entry.kind, Kind::Object(_)) {
                            return Err(file_refusal(format!(
                                "has an entry under `hooks.{event}` that is not an object"
                            ))
                            .into());
                        }
                        let Some(inner) = entry.member("hooks") else {
                            continue;
                        };
                        let Kind::Array(list) = &inner.kind else {
                            continue;
                        };
                        let is_ours = |hook: &Node| {
                            command_of(hook)
                                .is_some_and(|(_, command)| parse_failuremode_hook(command, binary_path).is_some())
                        };
                        let alone = list.iter().all(is_ours);
                        for (index, hook) in list.iter().enumerate() {
                            if let Some((command_node, command)) = command_of(hook) {
                                if let Some(parsed) = parse_failuremode_hook(command, binary_path) {
                                    if parsed.event == flag {
                                        ours.push(Ours { entry, inner, index, hook, command_node, command, parsed, alone });
                                    }
                                }
                            }
                        }
                    }
                    let command_works = |one: &Ours| {
                        one.command == wanted(flag) || hook_problem(&one.parsed, Some(&server)).is_none()
                    };
                    let altered = |one: &Ours| {
                        altered_problem(
                            event,
                            Seen::of_node(one.entry.member("matcher")),
                            Seen::of_node(one.hook.member("type")),
                        )
                    };
                    if ours.iter().any(|one| command_works(one) && altered(one).is_none()) {
                        continue;
                    }
                    let Some(one) = ours.first() else {
                        edits.push(insertion(
                            text,
                            list,
                            &layout,
                            &[NewChild { key: None, value: hook_entry(wanted(flag)) }],
                        ));
                        added_events.push(event);
                        continue;
                    };
                    let why = if command_works(one) {
                        altered(one).unwrap_or_default()
                    } else {
                        hook_problem(&one.parsed, Some(&server)).unwrap_or_default()
                    };
                    let matcher = Seen::of_node(one.entry.member("matcher"));
                    let matcher_wrong = event != "Stop" && !matches_every_tool(matcher);
                    let before_edits = edits.len();
                    if matcher_wrong && !one.alone {
                        // The entry holds somebody else's hook too, and its matcher is theirs
                        // to set. Our hook moves out of it into an entry of its own.
                        let gone: Vec<bool> =
                            (0..one.inner.children().len()).map(|at| at == one.index).collect();
                        edits.extend(removal(&one.inner.children(), &gone));
                        edits.push(insertion(
                            text,
                            list,
                            &layout,
                            &[NewChild { key: None, value: hook_entry(wanted(flag)) }],
                        ));
                    } else {
                        let replacement = json_string(&wanted(flag));
                        if !command_works(one)
                            && part(text, one.command_node.start, one.command_node.end) != replacement
                        {
                            edits.push(Edit {
                                at: one.command_node.start,
                                remove: one.command_node.end.saturating_sub(one.command_node.start),
                                insert: replacement,
                            });
                        }
                        match one.hook.member("type") {
                            Some(kind) if !matches!(&kind.kind, Kind::Text(text) if text == "command") => {
                                edits.push(Edit {
                                    at: kind.start,
                                    remove: kind.end.saturating_sub(kind.start),
                                    insert: json_string("command"),
                                });
                            }
                            Some(_) => {}
                            None => edits.push(insertion(
                                text,
                                one.hook,
                                &layout,
                                &[NewChild { key: Some("type"), value: Piece::Text("command".to_string()) }],
                            )),
                        }
                        if matcher_wrong {
                            if let Some(node) = one.entry.member("matcher") {
                                edits.push(Edit {
                                    at: node.start,
                                    remove: node.end.saturating_sub(node.start),
                                    insert: json_string("*"),
                                });
                            }
                        }
                    }
                    if edits.len() > before_edits {
                        repaired.push(RepairedHook { event, was: one.command.to_string(), why });
                    }
                }
                if !missing.is_empty() {
                    edits.push(insertion(text, hooks, &layout, &missing));
                }
            }
        }
    }

    edits.sort_by_key(|edit| edit.at);
    let after_text = apply_edits(text, &edits);
    if !edits.is_empty() {
        let rewritten: Vec<String> = repaired.iter().map(|hook| hook.was.clone()).collect();
        check_only_hooks_changed(text, &after_text, &rewritten, binary_path, &server)?;
    }

    // The edits are positions in the whole file, so they move past a byte order mark.
    for edit in &mut edits {
        edit.at += bom.len();
    }
    let after = format!("{bom}{after_text}");
    Ok(ClaudeConnectPlan {
        settings_path: settings_path.to_path_buf(),
        write_path: target.write_path,
        link_to: target.link_to,
        before,
        after,
        added_events,
        repaired,
        edits,
        has_other_names,
    })
}

#[cfg(unix)]
fn other_names(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).is_ok_and(|metadata| metadata.nlink() > 1)
}

#[cfg(not(unix))]
fn other_names(_path: &Path) -> bool {
    false
}

fn commands_in(hooks: Option<&Value>) -> Vec<String> {
    let mut commands = Vec::new();
    let Some(events) = hooks.and_then(Value::as_object) else {
        return commands;
    };
    for entries in events.values().filter_map(Value::as_array) {
        for entry in entries {
            for hook in entry.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                if let Some(command) = hook.get("command").and_then(Value::as_str) {
                    commands.push(command.to_string());
                }
            }
        }
    }
    commands.sort();
    commands
}

/// The last word before anything is offered or written: the new text is valid JSON, every
/// setting outside `hooks` reads the same, no hook of anybody else's is gone or added, the
/// only commands that are gone are the FailureMode ones being rewritten, and each of the
/// three events has a hook that works. A plan that fails this is refused.
fn check_only_hooks_changed(
    before: &str,
    after: &str,
    rewritten: &[String],
    binary_path: &str,
    server: &str,
) -> Result<(), ConnectRefusal> {
    let unsafe_edit = || {
        file_refusal("could not be changed in a way that is sure to leave everything else as it is")
    };
    let old: Value = if before.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(before).map_err(|_| unsafe_edit())?
    };
    let new: Value = serde_json::from_str(after).map_err(|_| unsafe_edit())?;

    let without_hooks = |value: &Value| {
        let mut copy = value.clone();
        if let Some(object) = copy.as_object_mut() {
            object.remove("hooks");
        }
        copy
    };
    if without_hooks(&old) != without_hooks(&new) {
        return Err(unsafe_edit());
    }

    // Every command that was there is still there, but for the ones being rewritten.
    let mut still_there = commands_in(new.get("hooks"));
    let mut may_go: Vec<&String> = rewritten.iter().collect();
    for command in commands_in(old.get("hooks")) {
        if let Some(at) = still_there.iter().position(|kept| *kept == command) {
            still_there.swap_remove(at);
        } else if let Some(at) = may_go.iter().position(|gone| **gone == command) {
            may_go.swap_remove(at);
        } else {
            return Err(unsafe_edit());
        }
    }

    let was = report_hooks(&old, binary_path, None);
    let is = report_hooks(&new, binary_path, None);
    if was.other_hooks != is.other_hooks {
        return Err(unsafe_edit());
    }
    // Each event has the hook that was asked for, or one that works, set the way `connect`
    // sets it.
    for (event, flag) in CLAUDE_HOOK_EVENTS {
        let wanted = hook_command(binary_path, flag, server);
        let entries = new
            .get("hooks")
            .and_then(|hooks| hooks.get(event))
            .and_then(Value::as_array);
        let found = entries.into_iter().flatten().any(|entry| {
            entry.get("hooks").and_then(Value::as_array).into_iter().flatten().any(|hook| {
                let Some(command) = hook.get("command").and_then(Value::as_str) else {
                    return false;
                };
                let runs = command == wanted
                    || parse_failuremode_hook(command, binary_path).is_some_and(|parsed| {
                        parsed.event == flag && hook_problem(&parsed, Some(server)).is_none()
                    });
                runs && altered_problem(
                    event,
                    Seen::of_value(entry.get("matcher")),
                    Seen::of_value(hook.get("type")),
                )
                .is_none()
            })
        });
        if !found {
            return Err(unsafe_edit());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------------------

/// Why carrying out a plan did not end with the planned file in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyFailure {
    /// The file is no longer what the plan was made from. Nothing was written.
    Stale,
    /// Writing failed before the file was touched. The file is as it was.
    NotWritten(String),
    /// The new file was put in place, and something else changed it straight afterwards.
    ChangedAfterWrite,
    /// The new file was put in place, and reading it back to check it failed.
    UnreadableAfterWrite(String),
}

impl fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyFailure::Stale => f.write_str(
                "the settings file changed after the change was worked out, so nothing was written",
            ),
            ApplyFailure::NotWritten(why) => write!(f, "the settings file could not be written ({why}); it is as it was"),
            ApplyFailure::ChangedAfterWrite => f.write_str(
                "the settings file was changed by something else while FailureMode was writing it",
            ),
            ApplyFailure::UnreadableAfterWrite(why) => write!(
                f,
                "the settings file was written and could not be read back to check it ({why})"
            ),
        }
    }
}

impl std::error::Error for ApplyFailure {}

fn read_if_there(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn temporary_beside(path: &Path) -> PathBuf {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    path.with_file_name(format!(
        ".{name}.failuremode-tmp-{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Puts `bytes` in place of `path` in one step. The bytes go to a temporary file in the
/// same folder, which is flushed to disk, given the old file's permissions, and renamed
/// over it, so a reader sees the old file or the new one and never half of either. Just
/// before the rename, `still_expected` has to say the old file is what the caller thinks.
pub fn replace_file(
    path: &Path,
    bytes: &[u8],
    still_expected: impl FnOnce() -> bool,
) -> Result<(), ApplyFailure> {
    let not_written = |err: std::io::Error| ApplyFailure::NotWritten(err.to_string());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(not_written)?;
    }
    let permissions = fs::metadata(path).ok().map(|metadata| metadata.permissions());
    let tmp = temporary_beside(path);
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        if let Some(permissions) = permissions {
            fs::set_permissions(&tmp, permissions)?;
        }
        Ok(())
    })();
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(not_written(err));
    }
    if !still_expected() {
        let _ = fs::remove_file(&tmp);
        return Err(ApplyFailure::Stale);
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        not_written(err)
    })
}

/// Summary returned by `failuremode connect claude` / `failuremode connect mcp`.
#[derive(Debug, Clone)]
pub struct ConnectResult {
    pub config_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub changed: bool,
    pub summary: String,
    /// Older backups of FailureMode's own that were deleted to keep the newest few.
    pub backups_removed: usize,
}

/// How many of its own backups FailureMode keeps beside a settings file.
pub const BACKUPS_KEPT: usize = 5;

/// When a backup was made, read from its name, if the name is one FailureMode gives:
/// `<file>.failuremode.<time>.bak` or `<file>.failuremode-disconnect.<time>.bak`, with a
/// counter after the time when two fell in one second.
fn own_backup_order(file_name: &str, backup_name: &str) -> Option<(String, u32)> {
    let rest = backup_name.strip_prefix(file_name)?.strip_prefix('.')?;
    let rest = rest
        .strip_prefix("failuremode-disconnect.")
        .or_else(|| rest.strip_prefix("failuremode."))?;
    let stamp = rest.strip_suffix(".bak")?;
    let (time, count) = match stamp.split_once('-') {
        Some((time, count)) => (time, count.parse::<u32>().ok()?),
        None => (stamp, 1),
    };
    let shape_ok = time.len() == 16
        && time.chars().enumerate().all(|(at, c)| match at {
            8 => c == 'T',
            15 => c == 'Z',
            _ => c.is_ascii_digit(),
        });
    shape_ok.then(|| (time.to_string(), count))
}

/// Deletes FailureMode's own backups beside `path`, all but the newest [`BACKUPS_KEPT`], and
/// says how many went. A file is deleted only when it is an ordinary file whose name is
/// exactly one FailureMode gives a backup. Any other file, a backup made by a person or by
/// another program included, is never touched.
pub fn prune_backups(path: &Path) -> usize {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return 0;
    };
    let file_name = file_name.to_string_lossy();
    let Ok(listing) = fs::read_dir(parent) else {
        return 0;
    };
    let mut own: Vec<((String, u32), PathBuf)> = listing
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let order = own_backup_order(&file_name, &entry.file_name().to_string_lossy())?;
            let ordinary = fs::symlink_metadata(entry.path()).is_ok_and(|metadata| metadata.is_file());
            ordinary.then(|| (order, entry.path()))
        })
        .collect();
    own.sort();
    let extra = own.len().saturating_sub(BACKUPS_KEPT);
    own.iter()
        .take(extra)
        .filter(|(_, backup)| fs::remove_file(backup).is_ok())
        .count()
}

/// The sentence that says older backups were deleted, or nothing when none were.
pub fn backups_removed_words(removed: usize) -> String {
    match removed {
        0 => String::new(),
        1 => format!(" FailureMode keeps the newest {BACKUPS_KEPT} backups it made beside the file, so its oldest one was deleted."),
        n => format!(" FailureMode keeps the newest {BACKUPS_KEPT} backups it made beside the file, so its {n} oldest were deleted."),
    }
}

/// `<path>.<tag>.<timestamp>.bak`, with a counter added when two backups fall in the same
/// second, so a backup never overwrites an earlier one.
pub(crate) fn unused_backup_path(path: &Path, tag: &str) -> PathBuf {
    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let first = PathBuf::from(format!("{}.{tag}.{ts}.bak", path.display()));
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| PathBuf::from(format!("{}.{tag}.{ts}-{n}.bak", path.display())))
        .find(|candidate| !candidate.exists())
        .unwrap_or(first)
}

/// Writes a copy of the file as it was, beside the path the person knows it by, with the
/// same permissions.
pub(crate) fn write_backup(beside: &Path, real: &Path, bytes: &[u8], tag: &str) -> std::io::Result<PathBuf> {
    let backup = unused_backup_path(beside, tag);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&backup)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    if let Ok(metadata) = fs::metadata(real) {
        let _ = fs::set_permissions(&backup, metadata.permissions());
    }
    Ok(backup)
}

/// What reading a just-written file back says: nothing when it holds exactly what was
/// written, that something else changed it when it holds anything else, and that it could
/// not be read when reading failed.
fn read_back_failure(read: std::io::Result<Vec<u8>>, written: &[u8]) -> Option<ApplyFailure> {
    match read {
        Ok(now) if now == written => None,
        Ok(_) => Some(ApplyFailure::ChangedAfterWrite),
        Err(err) => Some(ApplyFailure::UnreadableAfterWrite(err.to_string())),
    }
}

/// Carries out a [`ClaudeConnectPlan`]. It writes a timestamped backup of the file as it
/// was, puts the planned text in place in one step, and reads the file back. It answers
/// `Ok` only when the file on disk is exactly the planned text. It refuses, and writes
/// nothing, when the file is no longer what the plan was made from.
pub fn apply_claude_connect(plan: &ClaudeConnectPlan) -> anyhow::Result<ConnectResult> {
    let real = plan.write_path.as_path();
    let unchanged = || matches!(read_if_there(real), Ok(now) if now == plan.before);
    if !unchanged() {
        return Err(ApplyFailure::Stale.into());
    }
    if !plan.changes_hooks() {
        return Ok(ConnectResult {
            config_path: plan.settings_path.clone(),
            backup_path: None,
            changed: false,
            summary: format!(
                "FailureMode Claude hooks were already installed in {}. Nothing changed. A Claude Code session that was open before they were installed picks them up when it is restarted.",
                plan.settings_path.display()
            ),
            backups_removed: 0,
        });
    }

    let backup_path = match &plan.before {
        Some(bytes) => Some(
            write_backup(&plan.settings_path, real, bytes, "failuremode")
                .map_err(|err| ApplyFailure::NotWritten(err.to_string()))?,
        ),
        None => None,
    };
    let forget_backup = || {
        if let Some(backup) = &backup_path {
            let _ = fs::remove_file(backup);
        }
    };

    if let Err(failure) = replace_file(real, plan.after.as_bytes(), unchanged) {
        forget_backup();
        return Err(failure.into());
    }
    // The backup stays on either failure: it is the last copy FailureMode knows to be whole.
    if let Some(failure) = read_back_failure(fs::read(real), plan.after.as_bytes()) {
        return Err(failure.into());
    }

    let backups_removed = prune_backups(&plan.settings_path);
    Ok(ConnectResult {
        config_path: plan.settings_path.clone(),
        backup_path,
        changed: true,
        summary: format!(
            "Installed FailureMode Claude hooks (PostToolUse, PostToolUseFailure, Stop) in {}.{}",
            plan.settings_path.display(),
            backups_removed_words(backups_removed)
        ),
        backups_removed,
    })
}

/// Puts a settings file back to what it was before [`apply_claude_connect`] changed it: the
/// exact earlier bytes, or no file when there was none. Used when a later step of the same
/// change fails. It refuses when the file is no longer what the plan wrote, so it never
/// undoes somebody else's change.
pub fn undo_claude_connect(plan: &ClaudeConnectPlan) -> anyhow::Result<()> {
    let real = plan.write_path.as_path();
    let ours = || matches!(fs::read(real), Ok(now) if now == plan.after.as_bytes());
    if !ours() {
        return Err(ApplyFailure::Stale.into());
    }
    match &plan.before {
        Some(bytes) => replace_file(real, bytes, ours).map_err(Into::into),
        None => fs::remove_file(real).map_err(|err| ApplyFailure::NotWritten(err.to_string()).into()),
    }
}

// ---------------------------------------------------------------------------------------
// Looking at what is there
// ---------------------------------------------------------------------------------------

/// The FailureMode hooks for one Claude Code event in one settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventHooks {
    pub event: &'static str,
    /// How many FailureMode hooks are listed for the event.
    pub ours: usize,
    /// How many of them would work.
    pub working: usize,
    /// Why the first one that would not work would not.
    pub problem: Option<String>,
}

/// What one Claude Code settings file says about FailureMode's hooks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClaudeHooksReport {
    /// True when Claude Code is told to run no hooks at all (`disableAllHooks`).
    pub hooks_off: bool,
    /// What this file says for `disableAllHooks`, when it says anything. Claude Code takes
    /// the value from the settings file that ranks highest among those that set one, so a
    /// project's file can switch hooks off, or back on, whatever this file says.
    pub hooks_setting: Option<bool>,
    pub events: Vec<EventHooks>,
    /// FailureMode hooks listed under an event they do not belong to. They are in the file
    /// and record nothing useful.
    pub stray: usize,
    /// Hooks in the file that are not FailureMode's.
    pub other_hooks: usize,
}

impl ClaudeHooksReport {
    /// Every FailureMode hook in the file, working or not.
    pub fn failuremode_hooks(&self) -> usize {
        self.events.iter().map(|event| event.ours).sum::<usize>() + self.stray
    }

    /// True when each of the three events has a FailureMode hook that would work and hooks
    /// are not switched off. Nothing less records a whole run.
    pub fn records_runs(&self) -> bool {
        !self.hooks_off && self.complete()
    }

    /// True when each of the three events has a FailureMode hook that would work, leaving
    /// aside whether hooks are switched off.
    pub fn complete(&self) -> bool {
        self.events.len() == 3 && self.events.iter().all(|e| e.working > 0)
    }

    /// What is wrong, when the hooks that are there do not add up to a working connection.
    /// The words finish the sentence "FailureMode's hooks are in the file but".
    pub fn why_not(&self) -> Option<String> {
        if self.failuremode_hooks() == 0 {
            return None;
        }
        if self.hooks_off {
            return Some("will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in this file)".to_string());
        }
        self.why_incomplete()
    }

    /// What is wrong with the hooks themselves, leaving aside whether hooks are switched off.
    pub fn why_incomplete(&self) -> Option<String> {
        if self.failuremode_hooks() == 0 {
            return None;
        }
        if let Some(problem) = self.events.iter().find_map(|event| event.problem.clone().filter(|_| event.working == 0)) {
            return Some(problem);
        }
        let missing: Vec<&str> = self.events.iter().filter(|e| e.ours == 0).map(|e| e.event).collect();
        if !missing.is_empty() {
            return Some(format!("are not complete: there is no FailureMode hook for {}", missing.join(" or ")));
        }
        None
    }
}

/// Reads the hooks out of settings text that is already known to be a JSON object.
pub fn report_hooks(root: &Value, binary_path: &str, expected_server: Option<&str>) -> ClaudeHooksReport {
    let mut report = ClaudeHooksReport {
        hooks_off: root.get("disableAllHooks").and_then(Value::as_bool) == Some(true),
        hooks_setting: root.get("disableAllHooks").and_then(Value::as_bool),
        events: CLAUDE_HOOK_EVENTS
            .iter()
            .map(|(event, _)| EventHooks { event, ours: 0, working: 0, problem: None })
            .collect(),
        stray: 0,
        other_hooks: 0,
    };
    let Some(events) = root.get("hooks").and_then(Value::as_object) else {
        return report;
    };
    for (event_name, entries) in events {
        for entry in entries.as_array().into_iter().flatten() {
            for hook in entry.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                let parsed = hook
                    .get("command")
                    .and_then(Value::as_str)
                    .and_then(|command| parse_failuremode_hook(command, binary_path));
                let Some(parsed) = parsed else {
                    report.other_hooks += 1;
                    continue;
                };
                let slot = CLAUDE_HOOK_EVENTS
                    .iter()
                    .position(|(event, flag)| event == event_name && *flag == parsed.event);
                let Some(slot) = slot.and_then(|slot| report.events.get_mut(slot)) else {
                    report.stray += 1;
                    continue;
                };
                slot.ours += 1;
                let problem = hook_problem(&parsed, expected_server).or_else(|| {
                    altered_problem(
                        slot.event,
                        Seen::of_value(entry.get("matcher")),
                        Seen::of_value(hook.get("type")),
                    )
                });
                match problem {
                    None => slot.working += 1,
                    Some(problem) => {
                        slot.problem.get_or_insert(problem);
                    }
                }
            }
        }
    }
    report
}

// ---------------------------------------------------------------------------------------
// Taking the hooks out again
// ---------------------------------------------------------------------------------------

/// The text changes that take `gone` children out of a container and leave the rest, with
/// their commas, exactly as they were.
fn removal(children: &[(usize, usize)], gone: &[bool]) -> Vec<Edit> {
    let mut edits = Vec::new();
    let cut = |from: usize, to: usize| Edit { at: from, remove: to.saturating_sub(from), insert: String::new() };
    let (Some(&first), Some(&last)) = (children.first(), children.last()) else {
        return edits;
    };
    let kept: Vec<(usize, (usize, usize))> = children
        .iter()
        .copied()
        .enumerate()
        .filter(|(at, _)| gone.get(*at) != Some(&true))
        .collect();
    let (Some(&(first_kept, first_child)), Some(&(last_kept, last_child))) = (kept.first(), kept.last())
    else {
        edits.push(cut(first.0, last.1));
        return edits;
    };
    if first_kept > 0 {
        edits.push(cut(first.0, first_child.0));
    }
    for pair in kept.windows(2) {
        if let [(at, child), (next_at, _)] = pair {
            // Everything between two kept children goes, up to the end of the last one
            // taken out, so the comma in front of the next kept child stays.
            if next_at.saturating_sub(*at) > 1 {
                if let Some(last_gone) = children.get(next_at.saturating_sub(1)) {
                    edits.push(cut(child.1, last_gone.1));
                }
            }
        }
    }
    if last_kept + 1 < children.len() {
        edits.push(cut(last_child.1, last.1));
    }
    edits
}

/// Works out the text of a settings file with every FailureMode hook taken out, along with
/// any list or object that leaves empty. Returns the new text and how many hooks went.
/// Everything else in the file keeps its bytes.
pub fn text_without_failuremode_hooks(
    text: &str,
    binary_path: &str,
) -> Result<(String, usize), ConnectRefusal> {
    let root = scan(text)?;
    let Some(hooks) = root.member("hooks") else {
        return Ok((text.to_string(), 0));
    };
    let Kind::Object(events) = &hooks.kind else {
        return Ok((text.to_string(), 0));
    };

    let mut removed = 0;
    let mut edits: Vec<Edit> = Vec::new();
    let mut event_gone = vec![false; events.len()];
    for (event_at, event) in events.iter().enumerate() {
        let Kind::Array(entries) = &event.value.kind else {
            continue;
        };
        let mut entry_gone = vec![false; entries.len()];
        let mut entry_edits: Vec<Edit> = Vec::new();
        for (entry_at, entry) in entries.iter().enumerate() {
            let Some(inner) = entry.member("hooks") else {
                continue;
            };
            let Kind::Array(list) = &inner.kind else {
                continue;
            };
            let gone: Vec<bool> = list
                .iter()
                .map(|hook| {
                    command_of(hook)
                        .is_some_and(|(_, command)| parse_failuremode_hook(command, binary_path).is_some())
                })
                .collect();
            let taken = gone.iter().filter(|g| **g).count();
            if taken == 0 {
                continue;
            }
            removed += taken;
            if taken == list.len() {
                if let Some(flag) = entry_gone.get_mut(entry_at) {
                    *flag = true;
                }
            } else {
                entry_edits.extend(removal(&inner.children(), &gone));
            }
        }
        let entries_taken = entry_gone.iter().filter(|g| **g).count();
        if entries_taken > 0 && entries_taken == entries.len() {
            if let Some(flag) = event_gone.get_mut(event_at) {
                *flag = true;
            }
        } else {
            edits.extend(entry_edits);
            edits.extend(removal(&event.value.children(), &entry_gone));
        }
    }
    if removed == 0 {
        return Ok((text.to_string(), 0));
    }
    if event_gone.iter().all(|gone| *gone) {
        let root_children = root.children();
        let Kind::Object(members) = &root.kind else {
            return Ok((text.to_string(), 0));
        };
        if members.len() == 1 {
            // Nothing else is in the file: what is left is an empty object.
            edits = vec![Edit {
                at: root.start + 1,
                remove: root.end.saturating_sub(root.start).saturating_sub(2),
                insert: String::new(),
            }];
        } else {
            let gone: Vec<bool> = members.iter().map(|member| member.key == "hooks").collect();
            edits = removal(&root_children, &gone);
        }
    } else {
        edits.extend(removal(&hooks.children(), &event_gone));
    }
    Ok((apply_edits(text, &edits), removed))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::string_slice)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_read_back_is_called_unreadable_not_changed() {
        assert_eq!(read_back_failure(Ok(b"{}".to_vec()), b"{}"), None);
        assert_eq!(
            read_back_failure(Ok(b"{\"other\":1}".to_vec()), b"{}"),
            Some(ApplyFailure::ChangedAfterWrite)
        );
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Permission denied");
        let failure = read_back_failure(Err(denied), b"{}").expect("a failure");
        assert_eq!(failure, ApplyFailure::UnreadableAfterWrite("Permission denied".to_string()));
        assert!(!failure.to_string().contains("changed by something else"), "{failure}");
        assert!(failure.to_string().contains("could not be read back"), "{failure}");
    }

    #[test]
    fn a_word_is_quoted_whenever_a_shell_would_read_it_differently() {
        assert_eq!(shell_quote("/usr/local/bin/failuremode"), "/usr/local/bin/failuremode");
        assert_eq!(shell_quote("http://127.0.0.1:4731"), "http://127.0.0.1:4731");
        assert_eq!(shell_quote("/Users/you/My Tools/fm"), "'/Users/you/My Tools/fm'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("a;b"), "'a;b'");
        assert_eq!(shell_quote("$(x)"), "'$(x)'");
        assert_eq!(shell_quote(""), "''");
        for word in ["plain", "two words", "it's", "a\"b", "x; rm -rf y #", "$(touch z)", "`id`", "a\\b", "tab\there", "~/x", "*?[]"] {
            assert_eq!(shell_words(&shell_quote(word)), Some(vec![word.to_string()]), "{word}");
        }
    }

    #[test]
    fn only_plain_and_quoted_words_are_read_as_a_command() {
        assert_eq!(
            shell_words("'/a b/failuremode' hook --event stop"),
            Some(vec!["/a b/failuremode".into(), "hook".into(), "--event".into(), "stop".into()])
        );
        assert_eq!(shell_words("\"/a b/fm\" x"), Some(vec!["/a b/fm".into(), "x".into()]));
        for command in ["a; b", "a | b", "a && b", "a $(b)", "a `b`", "a > b", "a \"$HOME\"", "a 'unclosed", "a\nb", "a #b"] {
            assert_eq!(shell_words(command), None, "{command}");
        }
    }

    #[test]
    fn only_a_plain_http_address_is_taken() {
        for good in ["http://127.0.0.1:4731", "http://localhost:4731/", "https://fm.example.com", "http://[::1]:4731", "https://fm.example.com/team-a"] {
            assert!(plain_http_address(good).is_ok(), "{good}");
        }
        assert_eq!(plain_http_address(" http://localhost:4731/ \n").unwrap(), "http://localhost:4731");
        for (bad, why) in [
            ("http://bob:secret@127.0.0.1:4731", "user name"),
            ("http://$(touch${IFS}x)@127.0.0.1:4731", "user name"),
            ("http://127.0.0.1:4731;touch x", "port"),
            ("http://127.0.0.1:4731 --agent-id x", "port"),
            ("http://127.0.0.1:4731/a b", "after the host"),
            ("http://127.0.0.1:4731/?x=$(id)", "after the host"),
            ("http://exa`id`mple.com", "host"),
            ("http://127.0.0.1:99999", "port"),
            ("ftp://127.0.0.1", "http://"),
            ("127.0.0.1:4731", "http://"),
            ("http://", "no host"),
            ("http://127.0.0.1:47\n31", "port"),
        ] {
            let err = plain_http_address(bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn a_long_file_shows_only_the_lines_around_the_change() {
        let mut before = String::from("{\n");
        for n in 0..3000 {
            before.push_str(&format!("  \"k{n}\": {n},\n"));
        }
        before.push_str("  \"last\": true\n}\n");
        let at = before.find("\n}").unwrap();
        let edits = vec![Edit { at, remove: 0, insert: ",\n  \"added\": 1".to_string() }];
        let after = apply_edits(&before, &edits);
        let shown = text_difference(&before, &after, &edits, 2);
        assert!(shown.lines().count() < 12, "{shown}");
        assert!(shown.contains("-   \"last\": true\n+   \"last\": true,\n+   \"added\": 1\n"), "{shown}");
        assert!(shown.starts_with("  ...\n"));
    }

    #[test]
    fn taking_children_out_keeps_the_commas_right() {
        let text = "[1, 2, 3, 4]";
        let children = vec![(1, 2), (4, 5), (7, 8), (10, 11)];
        let cases: [(&[bool], &str); 6] = [
            (&[true, false, false, false], "[2, 3, 4]"),
            (&[false, false, false, true], "[1, 2, 3]"),
            (&[false, true, true, false], "[1, 4]"),
            (&[true, false, true, true], "[2]"),
            (&[true, true, true, true], "[]"),
            (&[false, false, false, false], "[1, 2, 3, 4]"),
        ];
        for (gone, expected) in cases {
            assert_eq!(apply_edits(text, &removal(&children, gone)), expected);
        }
    }
}
