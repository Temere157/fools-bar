//! Formats the prose in comments with mdslw, so each sentence goes on its own line as it does in Markdown.
//!
//! Each run of line comments that share a prefix and a column, alone on their lines, is one Markdown snippet.
//! It goes through mdslw without its prefix, and comes back with the prefix restored.
//! Trailing comments after code, and block comments, are left as they are.
//!
//! Files are rewritten in place, as treefmt expects of a formatter.
//! The `MDSLW` environment variable names the mdslw to run, defaulting to the one on `PATH`.

use std::error::Error;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, fs};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// How to find the comments in a file.
#[derive(Clone, Copy)]
enum Syntax {
    /// Parsed with a tree-sitter grammar, whose comment nodes are the comments.
    TreeSitter(fn() -> tree_sitter::Language),
    /// Every line starting with `#` is a comment, as in `.gitignore`.
    HashLines,
}

fn syntax(path: &Path) -> Option<Syntax> {
    let name = path.file_name()?.to_str()?;
    let extension = path.extension().and_then(|e| e.to_str());
    let language: fn() -> tree_sitter::Language = match (name, extension) {
        (".gitignore", _) => return Some(Syntax::HashLines),
        (".envrc", _) | (_, Some("sh" | "bash")) => || tree_sitter_bash::LANGUAGE.into(),
        (_, Some("nix")) => || tree_sitter_nix::LANGUAGE.into(),
        (_, Some("rs")) => || tree_sitter_rust::LANGUAGE.into(),
        (_, Some("toml")) => || tree_sitter_toml_ng::LANGUAGE.into(),
        (_, Some("yaml" | "yml")) => || tree_sitter_yaml::LANGUAGE.into(),
        _ => return None,
    };
    Some(Syntax::TreeSitter(language))
}

/// A comment that has its line to itself.
#[derive(Debug)]
struct Comment<'a> {
    line: usize,
    indent: &'a str,
    prefix: &'static str,
    text: &'a str,
}

/// Splits a comment into its prefix and its text, or `None` for one that isn't prose.
fn split_prefix(comment: &str) -> Option<(&'static str, &str)> {
    // `#!` is a shebang, `#[` and `#![` are Rust attributes, never comments.
    // Longer prefixes come first so `///` doesn't match as `//`.
    ["//!", "///", "//", "#"].into_iter().find_map(|prefix| {
        let text = comment.strip_prefix(prefix)?;
        (!text.starts_with(['!', '/'])).then_some((prefix, text))
    })
}

/// The byte ranges of every comment in `source`.
fn comment_ranges(syntax: Syntax, source: &str) -> Result<Vec<std::ops::Range<usize>>> {
    let language = match syntax {
        Syntax::HashLines => {
            let mut start = 0;
            return Ok(source
                .split_inclusive('\n')
                .filter_map(|line| {
                    let range = start..start + line.trim_end().len();
                    start += line.len();
                    line.starts_with('#').then_some(range)
                })
                .collect());
        }
        Syntax::TreeSitter(language) => language(),
    };
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language)?;
    let tree = parser.parse(source, None).ok_or("parsing failed")?;
    let mut ranges = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        if matches!(node.kind(), "comment" | "line_comment") {
            ranges.push(node.byte_range());
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    Ok(ranges)
}

/// The comments in `source` that are alone on their lines, in order.
fn comments(syntax: Syntax, source: &str) -> Result<Vec<Comment<'_>>> {
    let mut comments = Vec::new();
    for range in comment_ranges(syntax, source)? {
        let line_start = source[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let indent = &source[line_start..range.start];
        let text = source[range].trim_end();
        if !indent.trim().is_empty() || text.contains('\n') {
            continue;
        }
        let Some((prefix, text)) = split_prefix(text) else {
            continue;
        };
        comments.push(Comment {
            line: source[..line_start].matches('\n').count(),
            indent,
            prefix,
            text: text.strip_prefix(' ').unwrap_or(text),
        });
    }
    Ok(comments)
}

/// `source` with every run of comments passed through `reflow`.
fn format(
    syntax: Syntax,
    source: &str,
    mut reflow: impl FnMut(&str) -> Result<String>,
) -> Result<String> {
    let comments = comments(syntax, source)?;
    let mut lines: Vec<String> = source.split_inclusive('\n').map(String::from).collect();
    let mut rest = &comments[..];
    // Replaced from the end, so earlier line numbers stay put.
    let mut runs = Vec::new();
    while let Some(first) = rest.first() {
        let len = rest
            .iter()
            .enumerate()
            .take_while(|(i, c)| {
                c.line == first.line + i && c.indent == first.indent && c.prefix == first.prefix
            })
            .count();
        runs.push(&rest[..len]);
        rest = &rest[len..];
    }
    for run in runs.into_iter().rev() {
        let first = &run[0];
        let text: String = run.iter().map(|c| format!("{}\n", c.text)).collect();
        let reflowed = reflow(&text)?;
        if reflowed == text {
            continue;
        }
        let replacement = reflowed.lines().map(|line| {
            let space = if line.is_empty() { "" } else { " " };
            format!("{}{}{space}{line}\n", first.indent, first.prefix)
        });
        lines.splice(first.line..first.line + run.len(), replacement);
    }
    let mut formatted = lines.concat();
    if !source.ends_with('\n') && formatted.ends_with('\n') {
        formatted.pop();
    }
    Ok(formatted)
}

/// Runs mdslw over `text`, as if it were in a Markdown file at `path`, so `path`'s `.mdslw.toml` applies.
fn mdslw(mdslw: &str, path: &Path, text: &str) -> Result<String> {
    let mut child = Command::new(mdslw)
        .arg("--stdin-filepath")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running {mdslw}: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(text.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("{mdslw} failed on a comment in {}", path.display()).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn main() -> Result<()> {
    let program = env::var("MDSLW").unwrap_or_else(|_| "mdslw".into());
    for path in env::args_os().skip(1) {
        let path = Path::new(&path);
        let Some(syntax) = syntax(path) else {
            continue;
        };
        let source = fs::read_to_string(path)?;
        // mdslw finds no config for a path whose parent is empty, such as `flake.nix`.
        let absolute = std::path::absolute(path)?;
        let formatted = format(syntax, &source, |text| mdslw(&program, &absolute, text))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if formatted != source {
            fs::write(path, formatted)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stands in for mdslw: joins the lines of each paragraph, then breaks after every full stop.
    fn sentences(text: &str) -> Result<String> {
        Ok(text
            .split("\n\n")
            .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
            .map(|paragraph| paragraph.replace(". ", ".\n"))
            .collect::<Vec<_>>()
            .join("\n\n")
            + "\n")
    }

    fn check(path: &str, source: &str, expected: &str) {
        let syntax = syntax(Path::new(path)).unwrap();
        assert_eq!(format(syntax, source, sentences).unwrap(), expected);
    }

    #[test]
    fn rust() {
        check(
            "a.rs",
            "//! One. Two\n//! three.\n\n#[test]\nfn f() {\n    // Four. Five.\n    let s = \"// Not. A comment.\"; // Trailing. Kept.\n    /// Six.\n    /// Seven.\n}\n",
            "//! One.\n//! Two three.\n\n#[test]\nfn f() {\n    // Four.\n    // Five.\n    let s = \"// Not. A comment.\"; // Trailing. Kept.\n    /// Six.\n    /// Seven.\n}\n",
        );
    }

    #[test]
    fn prefixes_and_columns_split_runs() {
        check(
            "a.rs",
            "/// One.\n// Two.\n    // Three.\n",
            "/// One.\n// Two.\n    // Three.\n",
        );
    }

    #[test]
    fn paragraphs() {
        check(
            "a.nix",
            "# One. Two.\n#\n# Three\n# four.\n{ }\n",
            "# One.\n# Two.\n#\n# Three four.\n{ }\n",
        );
    }

    #[test]
    fn nix_strings_are_not_comments() {
        check(
            "a.nix",
            "''\n  # One. Two.\n''\n",
            "''\n  # One. Two.\n''\n",
        );
    }

    #[test]
    fn shebang() {
        check(
            "a.sh",
            "#!/bin/bash\n# One. Two.\n",
            "#!/bin/bash\n# One.\n# Two.\n",
        );
    }

    #[test]
    fn hash_lines() {
        check(
            ".gitignore",
            "# One. Two.\n/target\n",
            "# One.\n# Two.\n/target\n",
        );
    }

    #[test]
    fn toml_and_yaml() {
        check("a.toml", "# One. Two.\na = 1\n", "# One.\n# Two.\na = 1\n");
        check(
            "a.yml",
            "a: |\n  # Not. A comment.\n# One. Two.\nb: 1\n",
            "a: |\n  # Not. A comment.\n# One.\n# Two.\nb: 1\n",
        );
    }
}
