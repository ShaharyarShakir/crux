//! The effective contents of a CMake toolchain file, for fingerprints.
//!
//! The file and the files it includes by a literal path (or one built from
//! `${CMAKE_CURRENT_LIST_DIR}` or `$ENV{...}`) are hashed. As in CMake, a
//! relative include is looked up in the source directory being configured.
//! Includes built from other variables, modules found on `CMAKE_MODULE_PATH`
//! and files read by other commands are not followed.

use crate::core::paths::normalize_path;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Bounds the walk over a pathological include graph.
const MAXIMUM_FILES: usize = 128;

/// Labelled fingerprint inputs for the toolchain file `declared`, a relative
/// path being resolved against the first of `bases` that holds it. Contents are
/// hashed with the include argument as written, not the resolved location.
///
/// `source_dir` is the directory CMake configures (empty when unknown), and
/// `extra_env` what the configure step sets on top of this process.
pub(crate) fn fingerprint_fields(
    declared: &OsStr,
    bases: &[&Path],
    source_dir: &Path,
    extra_env: &BTreeMap<String, String>,
) -> Vec<(&'static str, Vec<u8>)> {
    let environment = |name: &str| {
        extra_env
            .get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
    };
    let declared_path = Path::new(declared);
    let root = if declared_path.is_absolute() {
        Some(declared_path.to_path_buf())
    } else {
        bases
            .iter()
            .map(|base| base.join(declared_path))
            .find(|path| path.is_file())
    };
    let mut fields = vec![("toolchain.file", declared.as_encoded_bytes().to_vec())];
    let Some(root) = root else {
        return fields;
    };

    let mut visited = BTreeSet::new();
    let mut pending: Vec<(Vec<u8>, PathBuf)> = vec![(Vec::new(), root)];
    while let Some((written, path)) = pending.pop() {
        if visited.len() >= MAXIMUM_FILES || !visited.insert(path.clone()) {
            continue;
        }
        let Ok(content) = fs::read(&path) else {
            fields.push(("toolchain.unreadable", written));
            continue;
        };
        let mut entry = written;
        entry.push(0);
        entry.extend_from_slice(format!("{:x}", Sha256::digest(&content)).as_bytes());
        fields.push(("toolchain.content", entry));

        let list_dir = path.parent().unwrap_or(Path::new("/"));
        // Reversed, so that files are visited in the order they are included.
        for argument in include_arguments(&String::from_utf8_lossy(&content))
            .into_iter()
            .rev()
        {
            if let Some(included) = resolve_include(&argument, list_dir, source_dir, &environment) {
                pending.push((argument.into_bytes(), included));
            }
        }
    }
    fields
}

/// The files a toolchain file consists of, as [`fingerprint_fields`] follows
/// them, and the environment variables they name.
pub(crate) fn referenced(declared: &OsStr, source_dir: &Path) -> (Vec<PathBuf>, BTreeSet<String>) {
    let mut files = Vec::new();
    let mut variables = BTreeSet::new();
    let declared = Path::new(declared);
    let mut pending = vec![source_dir.join(declared)];
    while let Some(path) = pending.pop() {
        if files.len() >= MAXIMUM_FILES || files.contains(&path) {
            continue;
        }
        let Ok(content) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&content);
        for rest in text.split("$ENV{").skip(1) {
            if let Some((name, _)) = rest.split_once('}') {
                variables.insert(name.to_string());
            }
        }
        let list_dir = path.parent().unwrap_or(Path::new("/"));
        let environment = |name: &str| std::env::var(name).ok();
        pending.extend(
            include_arguments(&text).iter().filter_map(|argument| {
                resolve_include(argument, list_dir, source_dir, &environment)
            }),
        );
        files.push(path);
    }
    (files, variables)
}

/// The first argument of every `include()` command. Comments and quoted
/// strings are skipped, and arguments may start on a later line.
fn include_arguments(text: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        if character == '#' {
            rest = skip_comment(rest);
        } else if character == '"' {
            rest = quoted_argument(&rest[1..]).1;
        } else if is_identifier(character) {
            let end = rest.find(|c| !is_identifier(c)).unwrap_or(rest.len());
            let (word, after) = rest.split_at(end);
            rest = after;
            if !word.eq_ignore_ascii_case("include") {
                continue;
            }
            let Some(inside) = after.trim_start().strip_prefix('(') else {
                continue;
            };
            let mut inside = inside.trim_start();
            while inside.starts_with('#') {
                inside = skip_comment(inside).trim_start();
            }
            let argument = match inside.strip_prefix('"') {
                Some(quoted) => quoted_argument(quoted).0,
                None => {
                    let end = inside
                        .find(|c: char| c.is_whitespace() || c == ')' || c == '#')
                        .unwrap_or(inside.len());
                    &inside[..end]
                }
            };
            if !argument.is_empty() {
                arguments.push(argument.to_string());
            }
            rest = inside;
        } else {
            rest = &rest[character.len_utf8()..];
        }
    }
    arguments
}

fn is_identifier(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// What follows the line comment or `#[=*[` bracket comment starting `text`.
fn skip_comment(text: &str) -> &str {
    let body = &text[1..];
    if let Some(open) = body.strip_prefix('[') {
        let level = open.len() - open.trim_start_matches('=').len();
        if let Some(content) = open[level..].strip_prefix('[') {
            let close = format!("]{}]", "=".repeat(level));
            return content
                .find(&close)
                .map_or("", |at| &content[at + close.len()..]);
        }
    }
    body.find('\n').map_or("", |at| &body[at + 1..])
}

/// The content of a quoted argument whose opening quote was just read, and what
/// follows its closing quote.
fn quoted_argument(text: &str) -> (&str, &str) {
    let mut escaped = false;
    for (at, character) in text.char_indices() {
        match character {
            '"' if !escaped => return (&text[..at], &text[at + 1..]),
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    (text, "")
}

/// The file an include argument names, or `None` for a module name, an argument
/// that depends on other variables, or a relative path with no source
/// directory to find it in.
fn resolve_include(
    argument: &str,
    list_dir: &Path,
    source_dir: &Path,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    // One pass over the argument: inserted values are never expanded again.
    let mut expanded = String::new();
    let mut rest = argument;
    while let Some(at) = rest.find('$') {
        expanded.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("${CMAKE_CURRENT_LIST_DIR}") {
            expanded.push_str(list_dir.to_str()?);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("$ENV{") {
            let (name, after) = after.split_once('}')?;
            if name.contains('$') {
                return None;
            }
            expanded.push_str(&environment(name).unwrap_or_default());
            rest = after;
        } else if rest.starts_with("${") {
            return None;
        } else {
            expanded.push('$');
            rest = &rest[1..];
        }
    }
    expanded.push_str(rest);

    if !expanded.contains('/') && !expanded.ends_with(".cmake") {
        return None;
    }
    let path = Path::new(&expanded);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else if source_dir.as_os_str().is_empty() {
        None
    } else {
        // CMake collapses `..` lexically.
        Some(normalize_path(&source_dir.join(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_arguments_are_found_in_commands_only() {
        let text = "# include(commented.cmake)\ninclude(a.cmake)\n  INCLUDE ( \"b c.cmake\" OPTIONAL)\n\
                    include(CheckCSourceCompiles)\ninclude_directories(x)\nset(include 1)\n";
        assert_eq!(
            include_arguments(text),
            ["a.cmake", "b c.cmake", "CheckCSourceCompiles"]
        );
    }

    #[test]
    fn include_arguments_may_span_lines_and_comments_are_skipped() {
        let text = "include(\n  \"a.cmake\"\n)\nINCLUDE\n(b.cmake)\n\
                    #[[\ninclude(commented.cmake)\n]]\ninclude( # why\n c.cmake)\n\
                    message(\"include(quoted.cmake) \\\" #\") include(d.cmake)\n";
        assert_eq!(
            include_arguments(text),
            ["a.cmake", "b.cmake", "c.cmake", "d.cmake"]
        );
    }

    fn resolve(argument: &str, source_dir: &str) -> Option<PathBuf> {
        let environment = |name: &str| (name == "SDK").then(|| "$ENV{SDK}".to_string());
        resolve_include(
            argument,
            Path::new("/t"),
            Path::new(source_dir),
            &environment,
        )
    }

    #[test]
    fn modules_and_unknown_variables_are_not_followed() {
        assert_eq!(resolve("CheckCSourceCompiles", "/s"), None);
        assert_eq!(resolve("${OTHER}/a.cmake", "/s"), None);
        assert_eq!(resolve("a.cmake", ""), None);
        assert_eq!(
            resolve("${CMAKE_CURRENT_LIST_DIR}/a.cmake", ""),
            Some(PathBuf::from("/t/a.cmake"))
        );
        assert_eq!(
            resolve("../a.cmake", "/s/pkg"),
            Some(PathBuf::from("/s/a.cmake"))
        );
    }

    #[test]
    fn environment_values_are_inserted_once() {
        assert_eq!(
            resolve("$ENV{SDK}/a.cmake", "/s"),
            Some(PathBuf::from("/s/$ENV{SDK}/a.cmake"))
        );
    }

    /// A value the configure step sets wins over the process environment.
    #[test]
    fn included_files_follow_the_configure_environment() {
        let root = std::env::temp_dir().join(format!("crux_toolchain_env_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.cmake"), "include($ENV{PATH}/flags.cmake)\n").unwrap();
        fs::write(root.join("flags.cmake"), "set(A 1)\n").unwrap();
        let extra_env = BTreeMap::from([("PATH".to_string(), root.display().to_string())]);
        let contents = |extra_env: &BTreeMap<String, String>| {
            fingerprint_fields(
                root.join("main.cmake").as_os_str(),
                &[],
                Path::new(""),
                extra_env,
            )
            .into_iter()
            .filter(|(label, _)| *label == "toolchain.content")
            .count()
        };
        assert_eq!(contents(&extra_env), 2);
        assert_eq!(contents(&BTreeMap::new()), 1);
        fs::remove_dir_all(&root).unwrap();
    }
}
