//! Console commands, line tokenization, aliases and built-in cvar commands.
//!
//! A line is tokenized with double-quoted strings and escapes, `#` full-line
//! comments and blank lines. Aliases expand the first token (with recursion
//! bounded by [`MAX_ALIAS_DEPTH`]); the first token then selects, in order:
//!
//! 1. the built-in `cvar` command (`cvar <name>` queries, `cvar <name> <value>`
//!    sets through [`CvarRegistry::set_from_text`], honouring cheat access);
//! 2. the built-in `cvarlist` command (one `name = value` line per cvar, sorted);
//! 3. a registered [`ConsoleCommand`];
//! 4. an implicit `cvar`: if the token is a registered cvar name, it behaves
//!    like `cvar <name> [value]` (so `gravity 800` works directly).
//!
//! A single command is atomic: argument parsing, permission checks and value
//! validation all happen before the command runs, and `cvar` only mutates the
//! registry through its all-or-nothing setter.

use std::collections::BTreeMap;
use std::fmt;

use crate::registry::{CvarError, CvarRegistry};
use crate::value::{unescape_char, valid_name, CvarAccess, CvarValueError};

/// Largest number of console commands (including the two built-ins).
pub const MAX_CONSOLE_COMMANDS: usize = 256;

/// Largest number of aliases.
pub const MAX_ALIASES: usize = 256;

/// Largest alias expansion depth before [`ConsoleError::AliasCycle`] is returned.
pub const MAX_ALIAS_DEPTH: usize = 8;

/// Largest alias expansion string in bytes.
pub const MAX_ALIAS_EXPANSION_BYTES: usize = 512;

/// Largest number of tokens in one command line or expanded alias.
pub const MAX_COMMAND_TOKENS: usize = 64;

/// Errors from [`Console`] operations and line execution.
#[derive(Clone, Debug, PartialEq)]
pub enum ConsoleError {
    /// The line named a command that is neither built-in, registered, an
    /// alias nor a registered cvar.
    UnknownCommand {
        /// The unknown command name.
        name: String,
    },
    /// A command or alias name violates `[a-z0-9_.-]`, 1..=64 bytes.
    InvalidName {
        /// The rejected name.
        name: String,
    },
    /// A command or alias with this name already exists.
    DuplicateName {
        /// The conflicting name.
        name: String,
    },
    /// A command or alias table is full.
    LimitReached {
        /// What reached its limit (`"commands"`, `"aliases"` or `"command tokens"`).
        what: &'static str,
        /// The limit value.
        limit: usize,
    },
    /// The line could not be tokenized (unterminated quote, bad escape,
    /// unexpected quote, control character).
    BadSyntax {
        /// What was wrong.
        what: &'static str,
    },
    /// Alias expansion exceeded [`MAX_ALIAS_DEPTH`].
    AliasCycle {
        /// The alias name that was being expanded.
        name: String,
    },
    /// A command rejected its arguments or failed.
    CommandFailed {
        /// Command name.
        command: String,
        /// Error message returned by the command.
        message: String,
    },
    /// The built-in `cvar` command failed with a registry error.
    Cvar(CvarError),
}

impl fmt::Display for ConsoleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand { name } => write!(f, "unknown command {name:?}"),
            Self::InvalidName { name } => write!(
                f,
                "invalid command or alias name {name:?}: expected 1..=64 characters from [a-z0-9_.-]"
            ),
            Self::DuplicateName { name } => {
                write!(f, "command or alias {name:?} already exists")
            }
            Self::LimitReached { what, limit } => {
                write!(f, "{what} limit reached ({limit})")
            }
            Self::BadSyntax { what } => write!(f, "syntax error: {what}"),
            Self::AliasCycle { name } => {
                write!(f, "alias expansion of {name:?} is cyclic or too deep")
            }
            Self::CommandFailed { command, message } => {
                write!(f, "{command}: {message}")
            }
            Self::Cvar(error) => write!(f, "cvar: {error}"),
        }
    }
}

impl std::error::Error for ConsoleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cvar(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CvarError> for ConsoleError {
    fn from(error: CvarError) -> Self {
        Self::Cvar(error)
    }
}

/// Lines produced by one console command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsoleOutput {
    /// Output lines in order; empty for blank/comment lines.
    pub lines: Vec<String>,
}

impl ConsoleOutput {
    /// An empty output.
    pub fn new() -> Self {
        Self::default()
    }

    /// Splits `text` into lines: an empty string yields no lines, otherwise
    /// `text.lines()` (a trailing newline does not add an empty line).
    pub fn from_text(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    /// Whether the command produced no output.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Joins the lines with `\n` (no trailing newline).
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// Mutable state handed to a [`ConsoleCommand`] while it runs.
pub struct ConsoleContext<'a> {
    /// The console's cvar registry.
    pub registry: &'a mut CvarRegistry,
    /// Access level of the current console line.
    pub access: CvarAccess,
}

/// A console command.
///
/// `run` receives the arguments after the command name (already unquoted and
/// unescaped). Returning `Ok(text)` yields [`ConsoleOutput`] split on newlines;
/// returning `Err(message)` becomes [`ConsoleError::CommandFailed`].
pub trait ConsoleCommand {
    /// Command name, matched exactly against the first token.
    fn name(&self) -> &str;
    /// One-line usage text shown by [`Console::usage`].
    fn usage(&self) -> &str;
    /// Runs the command with its arguments.
    fn run(&self, ctx: &mut ConsoleContext<'_>, args: &[String]) -> Result<String, String>;
}

/// Built-in `cvar <name> [value]` command (also reachable implicitly by cvar name).
struct CvarCommand;

impl ConsoleCommand for CvarCommand {
    fn name(&self) -> &str {
        "cvar"
    }

    fn usage(&self) -> &str {
        "cvar <name> [value]"
    }

    fn run(&self, ctx: &mut ConsoleContext<'_>, args: &[String]) -> Result<String, String> {
        if args.is_empty() || args.len() > 2 {
            return Err("usage: cvar <name> [value]".to_string());
        }
        let name = &args[0];
        if args.len() == 1 {
            let def = ctx
                .registry
                .get(name)
                .ok_or_else(|| CvarError::UnknownCvar { name: name.clone() }.to_string())?;
            Ok(format!("{name} = {}", def.value.to_text()))
        } else {
            let outcome = ctx
                .registry
                .set_from_text(name, &args[1], ctx.access)
                .map_err(|error| error.to_string())?;
            Ok(format!("{name} = {}", outcome.new.to_text()))
        }
    }
}

/// Built-in `cvarlist` command: lists every cvar as `name = value`, sorted by name.
struct CvarlistCommand;

impl ConsoleCommand for CvarlistCommand {
    fn name(&self) -> &str {
        "cvarlist"
    }

    fn usage(&self) -> &str {
        "cvarlist"
    }

    fn run(&self, ctx: &mut ConsoleContext<'_>, args: &[String]) -> Result<String, String> {
        if !args.is_empty() {
            return Err("usage: cvarlist".to_string());
        }
        let lines: Vec<String> = ctx
            .registry
            .iter()
            .map(|def| format!("{} = {}", def.name, def.value.to_text()))
            .collect();
        Ok(lines.join("\n"))
    }
}

struct Alias {
    expansion: String,
    tokens: Vec<String>,
}

/// Command interpreter owning a [`CvarRegistry`], registered commands and aliases.
pub struct Console {
    registry: CvarRegistry,
    commands: BTreeMap<String, Box<dyn ConsoleCommand>>,
    aliases: BTreeMap<String, Alias>,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    /// Creates an empty console with the built-in `cvar` and `cvarlist` commands.
    pub fn new() -> Self {
        Self::with_registry(CvarRegistry::new())
    }

    /// Creates a console around an existing registry.
    pub fn with_registry(registry: CvarRegistry) -> Self {
        let mut commands: BTreeMap<String, Box<dyn ConsoleCommand>> = BTreeMap::new();
        commands.insert("cvar".to_string(), Box::new(CvarCommand));
        commands.insert("cvarlist".to_string(), Box::new(CvarlistCommand));
        Self {
            registry,
            commands,
            aliases: BTreeMap::new(),
        }
    }

    /// Borrows the registry.
    pub fn registry(&self) -> &CvarRegistry {
        &self.registry
    }

    /// Mutably borrows the registry (for registering cvars).
    pub fn registry_mut(&mut self) -> &mut CvarRegistry {
        &mut self.registry
    }

    /// Consumes the console and returns its registry.
    pub fn into_registry(self) -> CvarRegistry {
        self.registry
    }

    /// Registers a custom command.
    ///
    /// The name must satisfy `[a-z0-9_.-]`, 1..=64 bytes, and must not collide
    /// with a built-in, registered command or alias. At most
    /// [`MAX_CONSOLE_COMMANDS`] commands (including built-ins) are allowed.
    ///
    /// # Errors
    ///
    /// [`ConsoleError::InvalidName`], [`ConsoleError::DuplicateName`] or
    /// [`ConsoleError::LimitReached`].
    pub fn register_command(
        &mut self,
        command: Box<dyn ConsoleCommand>,
    ) -> Result<(), ConsoleError> {
        let name = command.name().to_string();
        if !valid_name(&name) {
            return Err(ConsoleError::InvalidName { name });
        }
        if self.commands.contains_key(&name) || self.aliases.contains_key(&name) {
            return Err(ConsoleError::DuplicateName { name });
        }
        if self.commands.len() >= MAX_CONSOLE_COMMANDS {
            return Err(ConsoleError::LimitReached {
                what: "commands",
                limit: MAX_CONSOLE_COMMANDS,
            });
        }
        self.commands.insert(name, command);
        Ok(())
    }

    /// Defines alias `name` that expands to `expansion` plus the invocation's
    /// remaining arguments.
    ///
    /// `expansion` is tokenized immediately with the console tokenizer and must
    /// be non-empty and at most [`MAX_ALIAS_EXPANSION_BYTES`] bytes. The name
    /// must satisfy the command name rule and must not collide with a command
    /// or existing alias. Self-referential aliases may be defined; expansion
    /// stops with [`ConsoleError::AliasCycle`] after [`MAX_ALIAS_DEPTH`] steps.
    ///
    /// # Errors
    ///
    /// [`ConsoleError::InvalidName`], [`ConsoleError::DuplicateName`],
    /// [`ConsoleError::BadSyntax`] or [`ConsoleError::LimitReached`].
    pub fn alias(&mut self, name: &str, expansion: &str) -> Result<(), ConsoleError> {
        if !valid_name(name) {
            return Err(ConsoleError::InvalidName {
                name: name.to_string(),
            });
        }
        if self.commands.contains_key(name) || self.aliases.contains_key(name) {
            return Err(ConsoleError::DuplicateName {
                name: name.to_string(),
            });
        }
        if expansion.len() > MAX_ALIAS_EXPANSION_BYTES {
            return Err(ConsoleError::LimitReached {
                what: "alias bytes",
                limit: MAX_ALIAS_EXPANSION_BYTES,
            });
        }
        if self.aliases.len() >= MAX_ALIASES {
            return Err(ConsoleError::LimitReached {
                what: "aliases",
                limit: MAX_ALIASES,
            });
        }
        let tokens = tokenize(expansion)?;
        if tokens.is_empty() {
            return Err(ConsoleError::BadSyntax {
                what: "alias expansion is empty",
            });
        }
        self.aliases.insert(
            name.to_string(),
            Alias {
                expansion: expansion.to_string(),
                tokens,
            },
        );
        Ok(())
    }

    /// Removes an alias, returning whether it existed.
    pub fn remove_alias(&mut self, name: &str) -> bool {
        self.aliases.remove(name).is_some()
    }

    /// The raw expansion text of an alias.
    pub fn alias_expansion(&self, name: &str) -> Option<&str> {
        self.aliases.get(name).map(|alias| alias.expansion.as_str())
    }

    /// All command names (built-ins and custom), sorted.
    pub fn command_names(&self) -> Vec<&str> {
        self.commands.keys().map(String::as_str).collect()
    }

    /// All alias names, sorted.
    pub fn alias_names(&self) -> Vec<&str> {
        self.aliases.keys().map(String::as_str).collect()
    }

    /// Usage text of a command, if it exists.
    pub fn usage(&self, name: &str) -> Option<&str> {
        self.commands.get(name).map(|command| command.usage())
    }

    /// Executes one console line at `access` level.
    ///
    /// Blank lines and lines whose first non-whitespace character is `#`
    /// succeed with an empty output. Aliases expand the first token; the final
    /// command is resolved as documented at the module level. A single command
    /// is atomic: on error nothing is partially applied.
    ///
    /// # Errors
    ///
    /// See [`ConsoleError`]: syntax errors, unknown commands, alias cycles,
    /// command failures and cvar errors (cheat access, read-only, range, type).
    pub fn execute(
        &mut self,
        line: &str,
        access: CvarAccess,
    ) -> Result<ConsoleOutput, ConsoleError> {
        let mut tokens = tokenize(line)?;
        if tokens.is_empty() {
            return Ok(ConsoleOutput::default());
        }
        let mut depth = 0usize;
        while let Some(alias) = self.aliases.get(&tokens[0]) {
            depth += 1;
            if depth > MAX_ALIAS_DEPTH {
                return Err(ConsoleError::AliasCycle {
                    name: tokens[0].clone(),
                });
            }
            let mut expanded = Vec::with_capacity(alias.tokens.len() + tokens.len() - 1);
            expanded.extend(alias.tokens.iter().cloned());
            expanded.extend(tokens[1..].iter().cloned());
            if expanded.len() > MAX_COMMAND_TOKENS {
                return Err(ConsoleError::LimitReached {
                    what: "command tokens",
                    limit: MAX_COMMAND_TOKENS,
                });
            }
            tokens = expanded;
        }
        let name = tokens[0].clone();
        let args = &tokens[1..];
        if name == "cvar" {
            return self.run_cvar(args, access);
        }
        if name == "cvarlist" {
            if !args.is_empty() {
                return Err(usage_error("cvarlist", "usage: cvarlist"));
            }
            let lines = self
                .registry
                .iter()
                .map(|def| format!("{} = {}", def.name, def.value.to_text()))
                .collect();
            return Ok(ConsoleOutput { lines });
        }
        if let Some(command) = self.commands.get(&name) {
            let mut ctx = ConsoleContext {
                registry: &mut self.registry,
                access,
            };
            return match command.run(&mut ctx, args) {
                Ok(text) => Ok(ConsoleOutput::from_text(&text)),
                Err(message) => Err(ConsoleError::CommandFailed {
                    command: name,
                    message,
                }),
            };
        }
        if self.registry.get(&name).is_some() {
            let mut cvar_args = Vec::with_capacity(args.len() + 1);
            cvar_args.push(name);
            cvar_args.extend(args.iter().cloned());
            return self.run_cvar(&cvar_args, access);
        }
        Err(ConsoleError::UnknownCommand { name })
    }

    fn run_cvar(
        &mut self,
        args: &[String],
        access: CvarAccess,
    ) -> Result<ConsoleOutput, ConsoleError> {
        if args.is_empty() || args.len() > 2 {
            return Err(usage_error("cvar", "usage: cvar <name> [value]"));
        }
        let name = args[0].clone();
        if args.len() == 1 {
            let def = self
                .registry
                .get(&name)
                .ok_or_else(|| CvarError::UnknownCvar { name: name.clone() })?;
            let line = format!("{name} = {}", def.value.to_text());
            return Ok(ConsoleOutput { lines: vec![line] });
        }
        let outcome = self
            .registry
            .set_from_text(&name, &args[1], access)
            .map_err(ConsoleError::Cvar)?;
        Ok(ConsoleOutput {
            lines: vec![format!("{name} = {}", outcome.new.to_text())],
        })
    }
}

fn usage_error(command: &str, message: &str) -> ConsoleError {
    ConsoleError::CommandFailed {
        command: command.to_string(),
        message: message.to_string(),
    }
}

/// Splits a console line into tokens.
///
/// Whitespace separates tokens. A token starting with `"` runs to the matching
/// unescaped `"` and may contain spaces; supported escapes are `\\`, `\"`,
/// `\n`, `\r`, `\t` and `\u{HEX}`. The closing quote must be followed by
/// whitespace or end of line. Quotes inside an unquoted token and raw control
/// characters are syntax errors. A line whose first non-whitespace character is
/// `#` is a comment and yields no tokens.
pub(crate) fn tokenize(line: &str) -> Result<Vec<String>, ConsoleError> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(Vec::new());
    }
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else {
            break;
        };
        if tokens.len() >= MAX_COMMAND_TOKENS {
            return Err(ConsoleError::LimitReached {
                what: "command tokens",
                limit: MAX_COMMAND_TOKENS,
            });
        }
        if first == '"' {
            chars.next();
            let mut token = String::new();
            let mut closed = false;
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => {
                        closed = true;
                        break;
                    }
                    '\\' => {
                        let next = chars.next().ok_or(ConsoleError::BadSyntax {
                            what: "dangling escape in quoted string",
                        })?;
                        let decoded = unescape_char(next, &mut chars).map_err(|error| {
                            ConsoleError::BadSyntax {
                                what: match error {
                                    CvarValueError::BadEscape => "invalid escape in quoted string",
                                    _ => "invalid unicode escape in quoted string",
                                },
                            }
                        })?;
                        token.push(decoded);
                    }
                    other if other.is_control() => {
                        return Err(ConsoleError::BadSyntax {
                            what: "control character in quoted string",
                        });
                    }
                    other => token.push(other),
                }
            }
            if !closed {
                return Err(ConsoleError::BadSyntax {
                    what: "unterminated quoted string",
                });
            }
            if let Some(&next) = chars.peek() {
                if !next.is_whitespace() {
                    return Err(ConsoleError::BadSyntax {
                        what: "quoted string must end at whitespace",
                    });
                }
            }
            tokens.push(token);
        } else {
            let mut token = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                if ch == '"' {
                    return Err(ConsoleError::BadSyntax {
                        what: "unexpected quote inside token",
                    });
                }
                if ch.is_control() {
                    return Err(ConsoleError::BadSyntax {
                        what: "control character in token",
                    });
                }
                token.push(ch);
                chars.next();
            }
            tokens.push(token);
        }
    }
    Ok(tokens)
}
