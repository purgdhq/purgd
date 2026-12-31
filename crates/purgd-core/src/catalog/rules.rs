//! The user's own rules, from their file.

use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::Spanned;

use super::{Catalog, Clean, Entry, Pattern, Verdict, protected};
use crate::failure::{BAD_RULES, Failure};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    #[serde(default)]
    entry: Vec<Spanned<Entry>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RulesError {
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    pub line: Option<usize>,
    /// That line, and which bytes of it are wrong.
    pub text: String,
    pub wrong: Range<usize>,
    pub message: String,
}

impl std::fmt::Display for RulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl From<&RulesError> for Failure {
    fn from(error: &RulesError) -> Self {
        let line = error.line.map(|line| format!(", line {line}"));
        let (path, line) = (error.path.display(), line.unwrap_or_default());
        Self::new(BAD_RULES, format!("{path}{line}: {}.", error.message))
    }
}

impl Catalog {
    /// If there is an error, no rules are used: see [`rules_error`](Self::rules_error).
    pub fn load_rules(&mut self, path: &Path) {
        self.rules_path = Some(path.to_owned());
        let result = self.read_rules(path);
        (self.rules, self.rules_error) = match result {
            Ok(rules) => (rules, None),
            Err(error) => (Vec::new(), Some(error)),
        };
    }

    pub(crate) fn reloaded(&self) -> Self {
        let mut catalog = self.clone();
        if let Some(path) = &self.rules_path {
            catalog.load_rules(path);
        }
        catalog
    }

    /// While there is one, nothing may be cleaned: the rules that aren't used could protect it.
    pub fn rules_error(&self) -> Option<&RulesError> {
        self.rules_error.as_ref()
    }

    fn read_rules(&self, path: &Path) -> Result<Vec<Entry>, RulesError> {
        let unreadable = |e: std::io::Error| RulesError {
            path: path.to_owned(),
            line: None,
            text: String::new(),
            wrong: 0..0,
            message: e.to_string(),
        };
        let text = match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            result => result.map_err(unreadable)?,
        };
        let line = |at: usize| text[..at].matches('\n').count() + 1;
        let error = |span: Range<usize>, message: &str| {
            let start = text[..span.start].rfind('\n').map_or(0, |at| at + 1);
            let shown = text[start..].lines().next().unwrap_or_default();
            let end = |at: usize| (at - start).min(shown.len());
            RulesError {
                path: path.to_owned(),
                line: Some(line(span.start)),
                text: shown.to_owned(),
                wrong: end(span.start)..end(span.end),
                message: message.to_owned(),
            }
        };
        let rules: Rules = toml::from_str(&text)
            .map_err(|e| error(e.span().unwrap_or(text.len()..text.len()), e.message()))?;
        let checked = rules.entry.into_iter().map(|rule| {
            let span = rule.span();
            let mut rule = self.check(rule.into_inner());
            if let Ok(rule) = &mut rule
                && rule.name.is_empty()
            {
                rule.name = format!("Your rule on line {}", line(span.start));
            }
            rule.map_err(|message| error(span, &message))
        });
        checked.collect()
    }

    fn check(&self, mut rule: Entry) -> Result<Entry, String> {
        rule.path = rule.path.resolve(&self.home);
        if !rule.path.is_inside(&Pattern::exactly(&self.home)) {
            return Err("the path must be inside your home folder".into());
        }
        let is_built_in = rule.user_dir.is_some()
            || !rule.known.is_empty()
            || rule.variable.is_some()
            || rule.families.is_some()
            || rule.in_parts
            || rule.of_desktop
            || rule.kind.is_some();
        if matches!(rule.clean, Clean::Tool | Clean::System(_))
            || rule.tool_command.is_some()
            || is_built_in
        {
            return Err(
                "a rule can't have clean, tool-command, user-dir, known, variable, families, \
                 in-parts, of-desktop or kind"
                    .into(),
            );
        }
        if rule.protect == rule.verdict.is_some() {
            return Err("a rule needs either a verdict or protect = true".into());
        }
        if rule.verdict == Some(Verdict::SafeIf) {
            if rule.condition.is_none() {
                return Err("a rule with the verdict safe-if needs a condition".into());
            }
            // purgd can't check what the user wrote there.
            rule.verdict = Some(Verdict::Review);
        }
        let clash = protected(&self.built_in)
            .find(|entry| rule.path.is_inside(&entry.path) || rule.path.can_hold(&entry.path));
        match clash.filter(|_| rule.verdict() != Verdict::Protected) {
            Some(entry) => Err(format!(
                "this is or includes “{}”, which is always protected",
                entry.name
            )),
            None => Ok(rule),
        }
    }
}
