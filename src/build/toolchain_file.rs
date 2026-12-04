//! The effective contents of a CMake toolchain file, for fingerprints.
//!
//! The file and the files it includes by a literal path (or one built from
//! `${CMAKE_CURRENT_LIST_DIR}` or `$ENV{...}`) are hashed. Includes built from
//! other variables, modules found on `CMAKE_MODULE_PATH` and files read by
//! other commands are not followed.

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Bounds the walk over a pathological include graph.
const MAXIMUM_FILES: usize = 128;

/// Labelled fingerprint inputs for the toolchain file `declared`, a relative
/// path being resolved against the first of `bases` that holds it. Contents are
/// hashed with the include argument as written, not the resolved location.
pub(crate) fn fingerprint_fields(
    declared: &OsStr,
    bases: &[&Path],
) -> Vec<(&'static str, Vec<u8>)> {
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
            if let Some(included) = resolve_include(&argument, list_dir) {
                pending.push((argument.into_bytes(), included));
            }
        }
    }
    fields
}

/// The first argument of every `include()` command.
fn include_arguments(text: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        let Some(command) = line.get(..7) else {
            continue;
        };
        if !command.eq_ignore_ascii_case("include") {
            continue;
        }
        let Some(rest) = line[7..].trim_start().strip_prefix('(') else {
            continue;
        };
        let rest = rest.trim_start();
        let argument = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => rest.split([' ', '\t', ')']).next(),
        };
        if let Some(argument) = argument.filter(|a| !a.is_empty()) {
            arguments.push(argument.to_string());
        }
    }
    arguments
}

/// The file an include argument names, or `None` for a module name or an
/// argument that depends on other variables.
fn resolve_include(argument: &str, list_dir: &Path) -> Option<PathBuf> {
    let mut expanded = argument.replace("${CMAKE_CURRENT_LIST_DIR}", list_dir.to_str()?);
    while let Some(start) = expanded.find("$ENV{") {
        let end = start + expanded[start..].find('}')?;
        let value = std::env::var(&expanded[start + 5..end]).unwrap_or_default();
        expanded.replace_range(start..=end, &value);
    }
    if expanded.contains("${") {
        return None;
    }
    if !expanded.contains('/') && !expanded.ends_with(".cmake") {
        return None;
    }
    Some(list_dir.join(expanded))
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
    fn modules_and_unknown_variables_are_not_followed() {
        let dir = Path::new("/t");
        assert_eq!(resolve_include("CheckCSourceCompiles", dir), None);
        assert_eq!(resolve_include("${OTHER}/a.cmake", dir), None);
        assert_eq!(
            resolve_include("${CMAKE_CURRENT_LIST_DIR}/a.cmake", dir),
            Some(PathBuf::from("/t/a.cmake"))
        );
        assert_eq!(
            resolve_include("a.cmake", dir),
            Some(PathBuf::from("/t/a.cmake"))
        );
    }
}
