//! Parsing for leading `/skill` invocations.
//!
//! This module knows how to *find* a skill invocation in prompt text. It
//! deliberately knows nothing about which skills exist or what they expand to
//! — discovery, documentation, and expansion all belong to the host (see
//! [`TuiExtensions::with_skill_completions`](crate::TuiExtensions::with_skill_completions),
//! [`TuiExtensions::with_skill_details`](crate::TuiExtensions::with_skill_details)
//! and
//! [`TuiExtensions::with_skill_resolver`](crate::TuiExtensions::with_skill_resolver)).
//!
//! Unlike `@path` mentions, at most **one** invocation exists per prompt and it
//! must be *leading*: a `/` that is the first non-whitespace character of the
//! text, matching the single-leading-sigil model of the command table. A
//! mid-sentence `/` (a path, a fraction, an "either/or") is not an invocation.

/// A `/skill` invocation located at the start of prompt text.
///
/// `start`/`end` are byte offsets into the text the invocation was parsed
/// from, covering the leading `/name` token only — `args` (everything after
/// the name, trimmed) stays in place, so a resolver can splice a replacement
/// for `&text[invocation.start..invocation.end]` without touching the
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkillInvocation {
    /// The invoked skill's bare name, without the leading `/`. Interpreted by
    /// the host — the TUI never resolves it against a skill index of its own.
    pub name: String,
    /// Everything after the name token, trimmed. Empty when no arguments were
    /// given.
    pub args: String,
    /// Byte offset of the `/`.
    pub start: usize,
    /// Byte offset one past the end of the name token.
    pub end: usize,
}

/// Find the leading `/skill` invocation in `text`, if there is one.
///
/// # Example
/// ```rust
/// # use swink_agent_tui::parse_skill_invocation;
/// let invocation = parse_skill_invocation("/deploy prod --fast").unwrap();
/// assert_eq!(invocation.name, "deploy");
/// assert_eq!(invocation.args, "prod --fast");
/// assert_eq!(
///     &"/deploy prod --fast"[invocation.start..invocation.end],
///     "/deploy"
/// );
///
/// // A mid-sentence slash is not an invocation.
/// assert!(parse_skill_invocation("either/or").is_none());
/// assert!(parse_skill_invocation("see /etc for details").is_none());
/// ```
#[must_use]
pub fn parse_skill_invocation(text: &str) -> Option<SkillInvocation> {
    let start = text.len() - text.trim_start().len();
    let rest = text[start..].strip_prefix('/')?;

    let name_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..name_len];

    // A bare `/`, or `//foo`, is not an invocation.
    if name.is_empty() || name.starts_with('/') {
        return None;
    }

    Some(SkillInvocation {
        name: name.to_string(),
        args: rest[name_len..].trim().to_string(),
        start,
        end: start + '/'.len_utf8() + name_len,
    })
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;
