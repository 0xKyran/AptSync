// src/debconf.rs
//! Answers to the questions packages ask while they are installed.
use crate::error::{AptSyncError, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

/// Type and value of each answer, by package and question.
pub type Answers = BTreeMap<(String, String), (String, String)>;

/// Parses what follows `@debconf`: `<package> <question> <type> <value>`.
pub fn parse(args: &str) -> std::result::Result<((String, String), (String, String)), String> {
    let mut rest = args;
    let mut next = || {
        rest = rest.trim_start();
        let (word, tail) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
        rest = tail;
        word.to_string()
    };
    let (package, question, kind) = (next(), next(), next());
    let value = rest.trim().to_string();
    match kind.as_str() {
        "boolean" | "select" | "multiselect" | "string" => Ok(((package, question), (kind, value))),
        "password" => Err("Passwords do not belong in the configuration, answer this question by hand".to_string()),
        _ => Err("Invalid @debconf, expected '@debconf <package> <question> <boolean|select|multiselect|string> <value>'".to_string()),
    }
}

/// Stores the answers, so that debconf does not ask these questions.
pub fn apply(answers: &[String]) -> Result<()> {
    let error = |e: std::io::Error| {
        AptSyncError::Custom(format!("Failed to execute 'debconf-set-selections': {}", e))
    };
    let mut child = Command::new("debconf-set-selections")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(error)?;
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all((answers.join("\n") + "\n").as_bytes()));
    if !child.wait().map_err(error)?.success() {
        return Err(AptSyncError::Custom("'debconf-set-selections' rejected the @debconf answers".to_string()));
    }
    written.map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_answers() {
        let ((package, question), (kind, value)) = parse(" a  a/b string two  words ").unwrap();
        assert_eq!([package, question, kind, value], ["a", "a/b", "string", "two  words"]);
        assert_eq!(parse("a a/b string").unwrap().1 .1, "");
        for bad in ["", "a a/b", "a a/b number 1", "a a/b password x"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
